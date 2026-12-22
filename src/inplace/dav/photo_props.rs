//! What a photo says about itself, in listings of the files tree:
//! `nc:metadata-photos-gps`, `-size`, `-original_date_time` and `-place`.
//!
//! The mobile apps and the web gallery ask for them below `files/`, as below
//! `photos/`. A file that is no picture, or a picture that says nothing, does
//! not get them, like on the 35.0.4 reference. The reference's raw EXIF
//! (`-exif`, `-ifd0`) and `nc:metadata-blurhash` are not served.
//!
//! They are added to the listing the way system tags are
//! ([`super::tag_props`]): one query per page, only when asked for.

use std::collections::HashMap;
use std::fmt::Write as _;

use chrono::{DateTime, Utc};
use sqlx::PgPool;

use super::tag_props::{file_id, insert_props};
use super::xml::escape;
use crate::inplace::photos::cities;

/// Which of the properties a request names.
#[derive(Debug, Clone, Copy)]
pub(super) struct Asked {
    gps: bool,
    size: bool,
    taken: bool,
    place: bool,
}

#[derive(Debug, sqlx::FromRow)]
struct Facts {
    nc_id: i64,
    latitude: Option<f64>,
    longitude: Option<f64>,
    width: Option<i32>,
    height: Option<i32>,
    taken: DateTime<Utc>,
}

pub(super) fn gps(latitude: f64, longitude: f64) -> String {
    format!("<latitude>{latitude}</latitude><longitude>{longitude}</longitude>")
}

pub(super) fn size(width: i32, height: i32) -> String {
    format!("<width>{width}</width><height>{height}</height>")
}

impl Asked {
    /// `named` tells whether the request has an element of that name.
    pub(super) fn by(named: impl Fn(&str) -> bool) -> Self {
        Self {
            gps: named("metadata-photos-gps"),
            size: named("metadata-photos-size"),
            taken: named("metadata-photos-original_date_time"),
            place: named("metadata-photos-place"),
        }
    }

    pub(super) fn any(self) -> bool {
        self.gps || self.size || self.taken || self.place
    }

    fn props(self, f: &Facts) -> String {
        let mut out = String::new();
        let mut put = |name: &str, value: &str| {
            let _ = write!(
                out,
                "<nc:metadata-photos-{name}>{value}</nc:metadata-photos-{name}>"
            );
        };
        let position = f.latitude.zip(f.longitude);
        if let (true, Some((lat, lon))) = (self.gps, position) {
            put("gps", &gps(lat, lon));
        }
        if let (true, Some((w, h))) = (self.size, f.width.zip(f.height)) {
            put("size", &size(w, h));
        }
        if self.taken {
            put("original_date_time", &f.taken.timestamp().to_string());
        }
        if self.place
            && let Some(town) = position.and_then(|(lat, lon)| cities::nearest(lat, lon))
        {
            put("place", &escape(town));
        }
        out
    }
}

pub(super) async fn decorate(pool: &PgPool, asked: Asked, blocks: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    let ids: Vec<Option<i64>> = blocks.iter().map(|b| file_id(b)).collect();
    let wanted: Vec<i64> = ids.iter().flatten().copied().collect();
    if wanted.is_empty() {
        return blocks;
    }
    let facts = match facts(pool, &wanted).await {
        Ok(rows) => rows,
        Err(e) => {
            // Presentational: a listing without them beats a failed sync.
            tracing::warn!(target: "oxicloud::nc", "photo metadata lookup failed: {e}");
            return blocks;
        }
    };
    let facts: HashMap<i64, Facts> = facts.into_iter().map(|f| (f.nc_id, f)).collect();
    blocks
        .into_iter()
        .zip(ids)
        .map(|(b, id)| match id.and_then(|id| facts.get(&id)) {
            Some(f) => insert_props(b, &asked.props(f)),
            None => b,
        })
        .collect()
}

/// The ids come from a listing the caller was just given.
async fn facts(pool: &PgPool, nc_ids: &[i64]) -> sqlx::Result<Vec<Facts>> {
    sqlx::query_as(
        "SELECT n.id AS nc_id, m.latitude, m.longitude, m.width, m.height,
                COALESCE(m.created_at, f.content_modified_at) AS taken
           FROM storage.nextcloud_object_ids n
           JOIN storage.files f ON f.id = n.object_id
           LEFT JOIN storage.content_metadata m ON m.source_hash = f.blob_hash
          WHERE n.id = ANY($1) AND n.object_type = 'file'
            AND f.mime_type LIKE 'image/%'",
    )
    .bind(nc_ids)
    .fetch_all(pool)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_was_asked_for_and_is_known_is_answered() {
        let facts = Facts {
            nc_id: 1,
            latitude: Some(51.9607),
            longitude: Some(7.6261),
            width: None,
            height: None,
            taken: DateTime::from_timestamp(1_500_000_000, 0).unwrap(),
        };
        let all = Asked::by(|_| true).props(&facts);
        assert_eq!(
            all,
            "<nc:metadata-photos-gps><latitude>51.9607</latitude>\
             <longitude>7.6261</longitude></nc:metadata-photos-gps>\
             <nc:metadata-photos-original_date_time>1500000000\
             </nc:metadata-photos-original_date_time>\
             <nc:metadata-photos-place>Münster</nc:metadata-photos-place>"
        );
        let one = Asked::by(|name| name == "metadata-photos-place");
        assert!(one.props(&facts).starts_with("<nc:metadata-photos-place>"));
        assert!(!Asked::by(|_| false).any());
    }
}
