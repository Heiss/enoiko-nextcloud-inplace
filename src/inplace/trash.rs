//! Nextcloud's names for trash items, and their sizes.
//!
//! Nextcloud names a trashed item `<name>.d<deletion time in epoch seconds>`
//! under `/remote.php/dav/trashbin/<uid>/trash/`, and clients show and
//! address it by that segment. Upstream used the item's UUID and reported
//! size 0.
//!
//! **Uniqueness.** `<name>.d<ts>` is used only when no other item of the
//! user's trash has the same name and deletion second; colliding items keep
//! their UUID segment. A segment handed out is therefore unique when issued,
//! and stays bound to the same item: a later deletion carries a later second,
//! so it can never take over an issued `<name>.d<ts>`. That matters because a
//! stale href may arrive in a DELETE, which purges permanently — resolving
//! it to a different item would destroy the wrong data. The UUID form is
//! always accepted too, so nothing a client cached before stops working.
//!
//! **Sizes** are the stored file sizes; a trashed folder reports 0, as
//! upstream's live folders do.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use sqlx::PgPool;
use uuid::Uuid;

use crate::application::dtos::trash_dto::TrashedItemDto;
use crate::application::ports::trash_ports::TrashUseCase;
use crate::common::di::AppState;

fn nc_segment(item: &TrashedItemDto) -> String {
    format!("{}.d{}", item.name, item.trashed_at.timestamp())
}

/// Per-listing segment and size of each trash item.
#[derive(Default)]
pub struct Extras {
    segments: HashMap<String, String>,
    sizes: HashMap<String, u64>,
}

impl Extras {
    /// Segments are computed over `items`, which must be the caller's whole
    /// trash (as `get_trash_items` returns it), so listing and resolving
    /// agree.
    pub fn segments_for(items: &[TrashedItemDto]) -> HashMap<String, String> {
        let mut seen = HashSet::new();
        let mut dup = HashSet::new();
        for item in items {
            let seg = nc_segment(item);
            if !seen.insert(seg.clone()) {
                dup.insert(seg);
            }
        }
        items
            .iter()
            .map(|item| {
                let seg = nc_segment(item);
                let seg = if dup.contains(&seg) || seg.contains('/') {
                    item.id.clone()
                } else {
                    seg
                };
                (item.id.clone(), seg)
            })
            .collect()
    }

    pub async fn load(state: &Arc<AppState>, items: &[TrashedItemDto]) -> Self {
        let sizes = match state.db_pool.as_deref() {
            Some(pool) => file_sizes(pool, items).await,
            None => HashMap::new(),
        };
        Self {
            segments: Self::segments_for(items),
            sizes,
        }
    }

    /// The href segment of `item` under `trash/`.
    pub fn segment<'a>(&'a self, item: &'a TrashedItemDto) -> &'a str {
        self.segments.get(&item.id).map_or(&item.id, String::as_str)
    }

    pub fn size(&self, item: &TrashedItemDto) -> u64 {
        self.sizes.get(&item.id).copied().unwrap_or(0)
    }
}

async fn file_sizes(pool: &PgPool, items: &[TrashedItemDto]) -> HashMap<String, u64> {
    let ids: Vec<Uuid> = items
        .iter()
        .filter(|i| i.item_type != "folder")
        .filter_map(|i| Uuid::parse_str(&i.original_id).ok())
        .collect();
    if ids.is_empty() {
        return HashMap::new();
    }
    let by_original: HashMap<Uuid, u64> = match sqlx::query_as::<_, (Uuid, i64)>(
        "SELECT id, size FROM storage.files WHERE id = ANY($1)",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows
            .into_iter()
            .map(|(id, size)| (id, size.max(0) as u64))
            .collect(),
        Err(e) => {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "trash sizes unavailable");
            HashMap::new()
        }
    };
    items
        .iter()
        .filter_map(|i| {
            let size = by_original.get(&Uuid::parse_str(&i.original_id).ok()?)?;
            Some((i.id.clone(), *size))
        })
        .collect()
}

/// Map `trash/<name>.d<ts>` in `subpath` to `trash/<uuid>`; anything else
/// (the root, a UUID segment, an unknown name) is returned unchanged.
pub async fn resolve_subpath(state: &Arc<AppState>, user_id: Uuid, subpath: String) -> String {
    let trimmed = subpath.trim_matches('/');
    let Some(segment) = trimmed.strip_prefix("trash/") else {
        return subpath;
    };
    if segment.is_empty() || Uuid::parse_str(segment).is_ok() || !segment.contains(".d") {
        return subpath;
    }
    let Some(trash) = state.trash_service.as_ref() else {
        return subpath;
    };
    let Ok(items) = trash.get_trash_items(user_id).await else {
        return subpath;
    };
    let segments = Extras::segments_for(&items);
    match segments.iter().find(|(_, seg)| seg.as_str() == segment) {
        Some((id, _)) => format!("trash/{id}"),
        None => subpath,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    fn item(id: &str, name: &str, secs: i64) -> TrashedItemDto {
        TrashedItemDto {
            id: id.into(),
            original_id: id.into(),
            item_type: "file".into(),
            name: name.into(),
            original_path: format!("/{name}"),
            trashed_at: Utc.timestamp_opt(secs, 0).unwrap(),
            days_until_deletion: 30,
            category: crate::application::dtos::display_helpers::ResourceCategory::Text,
        }
    }

    #[test]
    fn unique_items_get_nextclouds_name_collisions_keep_their_uuid() {
        let items = [
            item("a", "gone.txt", 100),
            item("b", "gone.txt", 101),
            item("c", "same.txt", 200),
            item("d", "same.txt", 200),
        ];
        let s = Extras::segments_for(&items);
        assert_eq!(s["a"], "gone.txt.d100");
        assert_eq!(s["b"], "gone.txt.d101");
        // Same name, same second: ambiguous, so neither gets the name form.
        assert_eq!(s["c"], "c");
        assert_eq!(s["d"], "d");
    }
}
