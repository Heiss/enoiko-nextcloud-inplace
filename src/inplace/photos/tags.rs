//! Automatic tags: ordinary Nextcloud system tags, set by the catalogue.
//!
//! `inplace.photo_auto_tags` remembers what was set for which content, so a
//! tag someone took off stays off, and new content starts afresh.

use std::sync::Arc;

use sqlx::{PgPool, Postgres, Transaction};
use tokio::sync::OnceCell;
use uuid::Uuid;

use super::analyzer::PhotoAnalyzer;
use super::config::TagLanguage;
use super::ml::MlError;
use super::ml::vocabulary::{LABELS, Label, matching};
use super::store;

pub struct Tagger {
    language: TagLanguage,
    analyzer: Arc<dyn PhotoAnalyzer>,
    vectors: OnceCell<Vec<Vec<f32>>>,
}

impl Tagger {
    pub fn new(language: TagLanguage, analyzer: Arc<dyn PhotoAnalyzer>) -> Self {
        Self {
            language,
            analyzer,
            vectors: OnceCell::new(),
        }
    }

    fn name(&self, label: &Label) -> Option<&'static str> {
        match self.language {
            TagLanguage::German => Some(label.de),
            TagLanguage::English => Some(label.en),
            TagLanguage::Off => None,
        }
    }

    /// The names of the tags a photo gets.
    pub async fn names(
        &self,
        pool: &PgPool,
        text_model: &str,
        photo: &[f32],
    ) -> Result<Vec<&'static str>, MlError> {
        if self.language == TagLanguage::Off {
            return Ok(Vec::new());
        }
        let vectors = self
            .vectors
            .get_or_try_init(|| self.load(pool, text_model))
            .await?;
        Ok(matching(photo, vectors)
            .into_iter()
            .filter_map(|i| self.name(&LABELS[i]))
            .collect())
    }

    /// One vector per label, from the database or, the first time, from the
    /// text encoder.
    async fn load(&self, pool: &PgPool, text_model: &str) -> Result<Vec<Vec<f32>>, MlError> {
        let db = |e: sqlx::Error| MlError::Unavailable(format!("tag sentences: {e}"));
        let texts: Vec<String> = LABELS.iter().map(sentence).collect();
        let mut known: std::collections::HashMap<String, Vec<f32>> =
            store::sentences(pool, text_model, &texts)
                .await
                .map_err(db)?
                .into_iter()
                .collect();
        let missing: Vec<String> = texts
            .iter()
            .filter(|t| !known.contains_key(*t))
            .cloned()
            .collect();
        if !missing.is_empty() {
            let vectors = self.analyzer.embed_texts(missing.clone()).await?;
            for (text, vector) in missing.into_iter().zip(vectors) {
                store::save_sentence(pool, text_model, &text, &vector)
                    .await
                    .map_err(db)?;
                known.insert(text, vector);
            }
        }
        texts
            .iter()
            .map(|t| {
                known
                    .remove(t)
                    .ok_or_else(|| MlError::Unavailable("a tag sentence has no vector".into()))
            })
            .collect()
    }
}

pub fn sentence(label: &Label) -> String {
    format!("a photo of {}", label.scene)
}

/// Bring a file's automatic tags in line with what its content shows.
pub async fn apply(pool: &PgPool, file: Uuid, hash: &str, names: &[&str]) -> sqlx::Result<()> {
    let mut tx = pool.begin().await?;
    // Tags this catalogue set for content the file no longer has.
    let stale: Vec<i64> = sqlx::query_scalar(
        "WITH old AS (
             DELETE FROM inplace.photo_auto_tags
              WHERE file_id = $1 AND blob_hash <> $2 RETURNING tag_id
         )
         DELETE FROM inplace.nc_systemtag_objects o USING old
          WHERE o.file_id = $1 AND o.tag_id = old.tag_id RETURNING o.tag_id",
    )
    .bind(file)
    .bind(hash)
    .fetch_all(&mut *tx)
    .await?;
    let mut changed = stale;
    for name in names {
        let Some(tag) = find_or_create(&mut tx, name).await? else {
            continue;
        };
        let first_time = sqlx::query(
            "INSERT INTO inplace.photo_auto_tags (file_id, tag_id, blob_hash)
             VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
        )
        .bind(file)
        .bind(tag)
        .bind(hash)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            > 0;
        if first_time {
            let set = sqlx::query(
                "INSERT INTO inplace.nc_systemtag_objects (tag_id, file_id)
                 VALUES ($1, $2) ON CONFLICT DO NOTHING",
            )
            .bind(tag)
            .bind(file)
            .execute(&mut *tx)
            .await?;
            if set.rows_affected() > 0 {
                changed.push(tag);
            }
        }
    }
    // In one order everywhere: two photos with the same tags are tagged at
    // the same time all the time.
    sqlx::query(
        "UPDATE inplace.nc_systemtags SET revision = revision + 1
          WHERE id IN (SELECT id FROM inplace.nc_systemtags
                        WHERE id = ANY($1) ORDER BY id FOR NO KEY UPDATE)",
    )
    .bind(&changed)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

/// The tag called `name`. None when an administrator has made it one that
/// users may not see or assign: then it is not the catalogue's either.
async fn find_or_create(
    tx: &mut Transaction<'_, Postgres>,
    name: &str,
) -> sqlx::Result<Option<i64>> {
    let find = "SELECT id, user_visible AND user_assignable
                  FROM inplace.nc_systemtags WHERE LOWER(name) = LOWER($1)";
    let found: Option<(i64, bool)> = sqlx::query_as(find)
        .bind(name)
        .fetch_optional(&mut **tx)
        .await?;
    if let Some((id, usable)) = found {
        return Ok(usable.then_some(id));
    }
    let created: Option<i64> = sqlx::query_scalar(
        "INSERT INTO inplace.nc_systemtags (name) VALUES ($1)
         ON CONFLICT DO NOTHING RETURNING id",
    )
    .bind(name)
    .fetch_optional(&mut **tx)
    .await?;
    if created.is_some() {
        return Ok(created);
    }
    // Another process created it in between.
    let found: Option<(i64, bool)> = sqlx::query_as(find)
        .bind(name)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(found.and_then(|(id, usable)| usable.then_some(id)))
}
