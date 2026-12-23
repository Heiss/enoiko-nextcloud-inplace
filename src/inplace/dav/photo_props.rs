//! What a photo says about itself, in listings of the files tree:
//! `nc:metadata-photos-gps`, `-size`, `-original_date_time` and `-place`.
//!
//! The mobile apps and the web gallery ask for them below `files/`, as below
//! `photos/`. A file that is no picture, or a picture that says nothing, does
//! not get them, like on the 35.0.4 reference. A video has the time only,
//! and `nc:has-preview` `true` when there is a still of it. The reference's raw EXIF
//! (`-exif`, `-ifd0`) and `nc:metadata-blurhash` are not served.
//!
//! They are added to the listing the way system tags are
//! ([`super::tag_props`]): one query per page, only when asked for.

use std::collections::HashMap;
use std::fmt::Write as _;

use chrono::{DateTime, Utc};
use sqlx::PgPool;

use super::live_photos;
use super::tag_props::{file_id, insert_props};
use super::xml::{NC, escape};
use crate::inplace::multistatus::find_bytes;
use crate::inplace::photos::cities;
use crate::inplace::photos::facts::{COLUMNS, JOINS, is_dated};

/// Which of the properties a request names.
#[derive(Debug, Clone, Copy)]
pub(super) struct Asked {
    gps: bool,
    size: bool,
    taken: bool,
    place: bool,
    preview: bool,
    live: bool,
    hidden: bool,
}

#[derive(Debug, sqlx::FromRow)]
struct Facts {
    nc_id: i64,
    mime_type: String,
    preview: bool,
    /// The other half of a live photo.
    live: Option<String>,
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
            preview: named("has-preview"),
            live: named(live_photos::PROPERTY),
            hidden: named("hidden"),
        }
    }

    pub(super) fn any(self) -> bool {
        self.describes() || self.preview || self.hidden
    }

    fn describes(self) -> bool {
        self.gps || self.size || self.taken || self.place || self.live
    }

    /// Whether this response is about a file there is something to add to.
    /// Upstream writes the content type of every file.
    fn concerns(self, block: &[u8]) -> bool {
        let is = |kind: &[u8]| find_bytes(block, kind).is_some();
        is(b"<d:getcontenttype>video/") || (self.describes() && is(b"<d:getcontenttype>image/"))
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
        if self.taken && is_dated(&f.mime_type) {
            put("original_date_time", &f.taken.timestamp().to_string());
        }
        if self.place
            && let Some(town) = position.and_then(|(lat, lon)| cities::nearest(lat, lon))
        {
            put("place", &escape(town));
        }
        if let (true, Some(other)) = (self.live, &f.live) {
            let name = live_photos::PROPERTY;
            let _ = write!(out, "<nc:{name}>{}</nc:{name}>", escape(other));
        }
        out
    }
}

pub(super) async fn decorate(pool: &PgPool, asked: Asked, blocks: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    let ids: Vec<Option<i64>> = blocks
        .iter()
        .map(|b| asked.concerns(b).then(|| file_id(b)).flatten())
        .collect();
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
            Some(f) => {
                // Upstream says of every video that it has no preview.
                let b = if f.preview {
                    replaced(b, b"<nc:has-preview>false<", b"<nc:has-preview>true<")
                } else {
                    b
                };
                // The video of a live photo.
                let b = if f.live.is_some() && f.mime_type.starts_with("video/") {
                    replaced(b, b"<nc:hidden>false<", b"<nc:hidden>true<")
                } else {
                    b
                };
                insert_props(b, &asked.props(f))
            }
            None => b,
        })
        .collect()
}

fn replaced(mut block: Vec<u8>, old: &[u8], new: &[u8]) -> Vec<u8> {
    if let Some(at) = find_bytes(&block, old) {
        block.splice(at..at + old.len(), new.iter().copied());
    }
    block
}

/// The ids come from a listing the caller was just given.
async fn facts(pool: &PgPool, nc_ids: &[i64]) -> sqlx::Result<Vec<Facts>> {
    sqlx::query_as(&format!(
        "SELECT p.*, COALESCE(p.created_at, p.content_modified_at) AS taken FROM (
             SELECT n.id AS nc_id, f.mime_type, f.content_modified_at,
                    m.latitude, m.longitude, l.value AS live, {COLUMNS}
               FROM storage.nextcloud_object_ids n
               JOIN storage.files f ON f.id = n.object_id
               {JOINS}
               LEFT JOIN storage.webdav_dead_properties l ON l.file_id = f.id
                    AND l.namespace = $2 AND l.local_name = $3 AND l.value <> ''
              WHERE n.id = ANY($1) AND n.object_type = 'file'
                AND (f.mime_type LIKE 'image/%' OR f.mime_type LIKE 'video/%')) p"
    ))
    .bind(nc_ids)
    .bind(NC)
    .bind(live_photos::PROPERTY)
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
            mime_type: "image/jpeg".into(),
            preview: false,
            live: None,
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
