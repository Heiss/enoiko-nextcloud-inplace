//! Photos by the town they were taken in:
//! `/remote.php/dav/photos/<uid>/places/<town>/<fileid>-<name>`.
//!
//! The towns come from the positions in the photos themselves
//! ([`crate::inplace::photos::cities`]) at the time of asking, so there is
//! nothing to keep up to date. The photos are those of the caller's photo
//! timeline. A place only shows them: nothing is added, removed or renamed.
//!
//! Decision: `inplace/docs/decisions/nc-photo-albums.md`.

use std::collections::HashMap;
use std::sync::Arc;

use axum::{extract::Request, response::Response};

use super::album_upload;
use super::albums::{Albums, Facts, Photo};
use super::photos::{
    answer, collection, collection_href, content, href, is_collection, patch_photo, photo_answer,
    text,
};
use super::xml::{self, DAV, NC, Value};
use crate::application::adapters::webdav_adapter::PropFindType;
use crate::common::di::AppState;
use crate::inplace::photos::cities;
use crate::interfaces::errors::AppError;
use crate::interfaces::nextcloud::session::SharedNcSession;

pub(super) struct Place {
    name: &'static str,
    /// Oldest upload first.
    spots: Vec<Spot>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct Spot {
    latitude: f64,
    longitude: f64,
    #[sqlx(flatten)]
    facts: Facts,
}

/// The caller's places, in the order they first uploaded a photo from there.
pub(super) async fn list(albums: &Albums<'_>) -> Result<Vec<Place>, AppError> {
    let failed = |e: &dyn std::fmt::Display| AppError::internal_error(format!("places: {e}"));
    // The scope is the photo timeline's (`list_geo_clusters`).
    let spots: Vec<Spot> = sqlx::query_as(
        "SELECT f.id AS file_id, m.created_at, m.width, m.height, m.latitude, m.longitude
           FROM storage.content_metadata m
           JOIN storage.files f ON f.blob_hash = m.source_hash
          WHERE f.drive_id IN (SELECT drive_id
                  FROM storage.caller_accessible_drives($1, 'include_in_photo_index'))
            AND NOT f.is_trashed
            AND m.latitude IS NOT NULL AND m.longitude IS NOT NULL
          ORDER BY f.created_at, f.id",
    )
    .bind(albums.caller)
    .fetch_all(albums.pool)
    .await
    .map_err(|e| failed(&e))?;
    // Some microseconds a photo, and the first call unpacks the table.
    tokio::task::spawn_blocking(move || {
        let mut places: Vec<Place> = Vec::new();
        let mut known: HashMap<&str, usize> = HashMap::new();
        for spot in spots {
            let Some(name) = cities::nearest(spot.latitude, spot.longitude) else {
                continue;
            };
            let i = *known.entry(name).or_insert_with(|| {
                places.push(Place {
                    name,
                    spots: Vec::new(),
                });
                places.len() - 1
            });
            places[i].spots.push(spot);
        }
        places
    })
    .await
    .map_err(|e| failed(&e))
}

/// A request to `places/` and below; `below` is a place and a photo in it.
pub(super) async fn handle(
    state: &Arc<AppState>,
    session: &SharedNcSession,
    albums: &Albums<'_>,
    below: &[String],
    req: Request,
) -> Result<Response, AppError> {
    let uid = super::uid(session);
    let method = req.method().as_str().to_owned();
    match (method.as_str(), below) {
        ("PROPFIND", _) => propfind(albums, uid, below, req).await,
        ("GET" | "HEAD" | "PUT" | "PROPPATCH", [name, item]) => {
            let place = find(albums, name).await?;
            let (_, photo) = photo(albums, &place, item).await?;
            match method.as_str() {
                "PUT" => album_upload::replace(state, session, &photo, req).await,
                "PROPPATCH" => {
                    let href = href(uid, &["places", name, item]);
                    patch_photo(albums, &photo, href, req).await
                }
                _ => content(state, req, session.user.clone(), &photo).await,
            }
        }
        _ => Err(AppError::forbidden("a place only shows its photos")),
    }
}

async fn find(albums: &Albums<'_>, name: &str) -> Result<Place, AppError> {
    let places = list(albums).await?;
    let place = places.into_iter().find(|p| p.name == name);
    place.ok_or_else(|| AppError::not_found("no photos from there"))
}

/// The photos of a place the caller can read, with their positions.
async fn photos(albums: &Albums<'_>, place: &Place) -> Result<Vec<(Spot, Photo)>, AppError> {
    let facts: Vec<Facts> = place.spots.iter().map(|s| s.facts.clone()).collect();
    let mut spots: HashMap<String, &Spot> = place
        .spots
        .iter()
        .map(|s| (s.facts.file_id.to_string(), s))
        .collect();
    let photos = albums.own_photos(&facts).await?;
    Ok(photos
        .into_iter()
        .filter_map(|p| Some((spots.remove(&p.file.id)?.clone(), p)))
        .collect())
}

async fn photo(albums: &Albums<'_>, place: &Place, item: &str) -> Result<(Spot, Photo), AppError> {
    let all = photos(albums, place).await?;
    let found = all.into_iter().find(|(_, p)| p.segment() == item);
    found.ok_or_else(|| AppError::not_found("photo not found"))
}

async fn propfind(
    albums: &Albums<'_>,
    uid: &str,
    below: &[String],
    req: Request,
) -> Result<Response, AppError> {
    let children = super::depth(&req) > 0;
    let props = super::read_propfind(req)
        .await
        .map_err(|_| AppError::bad_request("invalid PROPFIND body"))?;
    let mut out = Vec::new();
    match below {
        [] => {
            let places = list(albums).await?;
            let href = collection_href(uid, &["places"]);
            out.push(collection(href, places.len(), &props));
            if children {
                let covers: Vec<Facts> = places
                    .iter()
                    .filter_map(|p| Some(p.spots.first()?.facts.clone()))
                    .collect();
                let covers = albums.own_photos(&covers).await?;
                let covers: HashMap<&str, &Photo> =
                    covers.iter().map(|p| (p.file.id.as_str(), p)).collect();
                for place in &places {
                    let first = place.spots.first().map(|s| s.facts.file_id.to_string());
                    let cover = first.and_then(|id| covers.get(id.as_str()).copied());
                    out.push(place_response(uid, place, cover, &props));
                }
            }
        }
        [name, rest @ ..] => {
            let place = find(albums, name).await?;
            if let [item] = rest {
                let (spot, p) = photo(albums, &place, item).await?;
                out.push(photo_response(uid, &place, &spot, &p, &props));
            } else {
                let photos = photos(albums, &place).await?;
                out.push(place_response(
                    uid,
                    &place,
                    photos.first().map(|(_, p)| p),
                    &props,
                ));
                if children {
                    out.extend(
                        photos
                            .iter()
                            .map(|(spot, p)| photo_response(uid, &place, spot, p, &props)),
                    );
                }
            }
        }
    }
    Ok(super::multistatus_response(xml::multistatus(&out)))
}

fn place_response(
    uid: &str,
    place: &Place,
    first: Option<&Photo>,
    props: &PropFindType,
) -> xml::Response {
    let href = collection_href(uid, &["places", place.name]);
    answer(href, props, &[(DAV, "resourcetype")], |ns, name| {
        match (ns, name) {
            (DAV, "resourcetype") => Some(is_collection()),
            (NC, "nbItems") => text(place.spots.len()),
            // The cover: the first photo here, the last in an album.
            (NC, "last-photo") => text(first.map_or(-1, |p| p.nc_id)),
            _ => None,
        }
    })
}

fn photo_response(
    uid: &str,
    place: &Place,
    spot: &Spot,
    p: &Photo,
    props: &PropFindType,
) -> xml::Response {
    let href = href(uid, &["places", place.name, &p.segment()]);
    photo_answer(href, p, "GDNVW", props, |ns, name| match (ns, name) {
        (NC, "metadata-photos-place") => text(place.name),
        (NC, "metadata-photos-gps") => Some(Value::Xml(format!(
            "<latitude>{}</latitude><longitude>{}</longitude>",
            spot.latitude, spot.longitude
        ))),
        _ => None,
    })
}
