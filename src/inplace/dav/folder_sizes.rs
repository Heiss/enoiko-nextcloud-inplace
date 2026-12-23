//! The size of a folder, and the space left in it.
//!
//! Upstream says `0` for the size of every folder and gives each the space
//! its whole account uses. Nextcloud gives the bytes below the folder, which
//! the apps show beside its name, and `-3` for the space left where nothing
//! limits it.
//!
//! A sum over a whole tree is too much for every listing, so sizes are
//! remembered with the folder's `tree_modified_at`, which moves with every
//! change below it. After a change only the folders on the way to it are
//! added up again.
//!
//! Decision: `inplace/docs/decisions/nc-folder-sizes.md`.

use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use sqlx::PgPool;
use uuid::Uuid;

use super::tag_props::{file_id, insert_props};
use crate::inplace::multistatus::find_bytes;

/// The size of a folder as of a state of its tree (`tree_modified_at` in
/// microseconds). About 100 bytes each.
static KNOWN: LazyLock<moka::sync::Cache<(Uuid, i64), i64>> =
    LazyLock::new(|| moka::sync::Cache::new(200_000));

/// Folders asked about in one query.
const PART: usize = 5_000;

/// Put the real sizes into responses about folders.
pub async fn decorate(pool: &PgPool, blocks: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    let ids: Vec<Option<i64>> = blocks
        .iter()
        .map(|b| find_bytes(b, b"<d:collection/>").and_then(|_| file_id(b)))
        .collect();
    let wanted: Vec<i64> = ids.iter().flatten().copied().collect();
    if wanted.is_empty() {
        return blocks;
    }
    let sizes = match sizes(pool, &wanted).await {
        Ok(s) => s,
        Err(e) => {
            // Presentational: a listing without sizes beats a failed sync.
            tracing::warn!(target: "oxicloud::nc", "folder sizes: {e}");
            return blocks;
        }
    };
    blocks
        .into_iter()
        .zip(ids)
        .map(|(b, id)| match id.and_then(|id| sizes.get(&id)) {
            Some(size) => with_size(b, *size),
            None => b,
        })
        .collect()
}

fn with_size(mut block: Vec<u8>, size: i64) -> Vec<u8> {
    replace(&mut block, "oc:size", size);
    if replace(&mut block, "d:quota-used-bytes", size)
        && find_bytes(&block, b"<d:quota-available-bytes>").is_none()
    {
        block = insert_props(
            block,
            "<d:quota-available-bytes>-3</d:quota-available-bytes>",
        );
    }
    block
}

/// Whether the element was there.
fn replace(block: &mut Vec<u8>, name: &str, value: i64) -> bool {
    let open = format!("<{name}>");
    let Some(start) = find_bytes(block, open.as_bytes()).map(|at| at + open.len()) else {
        return false;
    };
    let Some(len) = find_bytes(&block[start..], b"<") else {
        return false;
    };
    block.splice(start..start + len, value.to_string().into_bytes());
    true
}

/// Sizes by Nextcloud file id.
async fn sizes(pool: &PgPool, nc_ids: &[i64]) -> Result<HashMap<i64, i64>, sqlx::Error> {
    let asked: Vec<(i64, Uuid, i64, i32)> = sqlx::query_as(
        "SELECT n.id, d.id, (extract(epoch FROM d.tree_modified_at) * 1000000)::bigint,
                nlevel(d.lpath)
           FROM storage.nextcloud_object_ids n
           JOIN storage.folders d ON d.id = n.object_id
          WHERE n.id = ANY($1) AND n.object_type = 'folder'",
    )
    .bind(nc_ids)
    .fetch_all(pool)
    .await?;
    // A listing asks about a folder and those in it. From below, so that
    // none is added up twice.
    let mut by_depth: BTreeMap<i32, Vec<(Uuid, i64)>> = BTreeMap::new();
    for (_, id, at, depth) in &asked {
        by_depth.entry(*depth).or_default().push((*id, *at));
    }
    let mut done = HashMap::new();
    for (_, folders) in by_depth.into_iter().rev() {
        add_up(pool, folders, &mut done).await?;
    }
    Ok(asked
        .into_iter()
        .filter_map(|(nc, id, ..)| Some((nc, *done.get(&id)?)))
        .collect())
}

/// Go down level by level through the folders that changed since they were
/// last added up, then add up from below. No folder in `folders` is inside
/// another.
async fn add_up(
    pool: &PgPool,
    folders: Vec<(Uuid, i64)>,
    done: &mut HashMap<Uuid, i64>,
) -> Result<(), sqlx::Error> {
    // (folder, state, parent), parents before children.
    let mut open: Vec<(Uuid, i64, Option<Uuid>)> = Vec::new();
    let mut level: Vec<(Uuid, i64, Option<Uuid>)> =
        folders.into_iter().map(|(id, at)| (id, at, None)).collect();
    let mut sums: HashMap<Uuid, i64> = HashMap::new();
    while !level.is_empty() {
        let mut changed: Vec<Uuid> = Vec::new();
        for (id, at, parent) in level.drain(..) {
            match done.get(&id).copied().or_else(|| KNOWN.get(&(id, at))) {
                Some(size) => {
                    done.insert(id, size);
                    if let Some(p) = parent {
                        *sums.entry(p).or_default() += size;
                    }
                }
                None => {
                    changed.push(id);
                    open.push((id, at, parent));
                }
            }
        }
        for part in changed.chunks(PART) {
            let own: Vec<(Uuid, i64)> = sqlx::query_as(
                "SELECT folder_id, sum(size)::bigint FROM storage.files
                  WHERE folder_id = ANY($1) AND NOT is_trashed GROUP BY folder_id",
            )
            .bind(part)
            .fetch_all(pool)
            .await?;
            for (id, size) in own {
                *sums.entry(id).or_default() += size;
            }
            let below: Vec<(Uuid, i64, Option<Uuid>)> = sqlx::query_as(
                "SELECT id, (extract(epoch FROM tree_modified_at) * 1000000)::bigint, parent_id
                   FROM storage.folders WHERE parent_id = ANY($1) AND NOT is_trashed",
            )
            .bind(part)
            .fetch_all(pool)
            .await?;
            level.extend(below);
        }
    }
    for (id, at, parent) in open.into_iter().rev() {
        let size = sums.get(&id).copied().unwrap_or(0);
        KNOWN.insert((id, at), size);
        done.insert(id, size);
        if let Some(p) = parent {
            *sums.entry(p).or_default() += size;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_gets_its_size_and_minus_three() {
        let block =
            b"<d:prop><oc:size>0</oc:size><d:quota-used-bytes>99</d:quota-used-bytes></d:prop>";
        assert_eq!(
            String::from_utf8(with_size(block.to_vec(), 5)).unwrap(),
            "<d:prop><oc:size>5</oc:size><d:quota-used-bytes>5</d:quota-used-bytes>\
             <d:quota-available-bytes>-3</d:quota-available-bytes></d:prop>"
        );
        let limited = b"<d:prop><d:quota-used-bytes>9</d:quota-used-bytes>\
            <d:quota-available-bytes>7</d:quota-available-bytes></d:prop>";
        assert!(
            !String::from_utf8(with_size(limited.to_vec(), 5))
                .unwrap()
                .contains("-3")
        );
    }
}
