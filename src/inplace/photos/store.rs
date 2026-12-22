//! The catalogue's tables (layer schema step 200).

use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::ml::ModelIds;

/// How long a claimed file belongs to the process that claimed it. After a
/// crash it is taken up again then.
const CLAIM_MINUTES: i32 = 15;
/// Files looked at per step when an existing library is queued.
const BACKFILL_STEP: i64 = 5_000;

#[derive(Debug, sqlx::FromRow)]
pub struct Job {
    pub file_id: Uuid,
    pub attempts: i32,
    /// Identifies this claim: a write to the file in the meantime moves it.
    pub not_before: chrono::DateTime<chrono::Utc>,
    pub blob_hash: String,
    pub owner: Option<Uuid>,
}

/// What is known about one content.
#[derive(Debug, sqlx::FromRow)]
pub struct Content {
    pub clip_model: String,
    pub face_model: Option<String>,
    pub embedding: Option<Vec<u8>>,
    pub face_count: i32,
}

/// Note which models the index is for. On the first start, and whenever the
/// models change, the whole library is queued again.
pub async fn enable(pool: &PgPool, models: &ModelIds) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO inplace.photo_index (enabled, clip_model, face_model, backfill_after)
         VALUES (true, $1, $2, '00000000-0000-0000-0000-000000000000')
         ON CONFLICT (only_row) DO UPDATE SET
             enabled = true, clip_model = $1, face_model = $2,
             -- Files that arrived while it was off were not queued.
             backfill_after = CASE
                 WHEN photo_index.enabled
                  AND photo_index.clip_model = $1
                  AND photo_index.face_model IS NOT DISTINCT FROM $2
                 THEN photo_index.backfill_after
                 ELSE '00000000-0000-0000-0000-000000000000' END",
    )
    .bind(&models.clip)
    .bind(&models.faces)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn disable(pool: &PgPool) -> sqlx::Result<()> {
    sqlx::query("UPDATE inplace.photo_index SET enabled = false WHERE enabled")
        .execute(pool)
        .await?;
    Ok(())
}

/// Look at every photo again at the next opportunity, also those that could
/// not be analysed.
pub async fn requeue_all(pool: &PgPool) -> sqlx::Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM inplace.photo_content WHERE embedding IS NULL")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE inplace.photo_index
            SET backfill_after = '00000000-0000-0000-0000-000000000000'",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

/// Queue the next part of the existing library. False when there is none.
pub async fn backfill_step(pool: &PgPool) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    let after: Option<Uuid> =
        sqlx::query_scalar("SELECT backfill_after FROM inplace.photo_index FOR UPDATE SKIP LOCKED")
            .fetch_optional(&mut *tx)
            .await?
            .flatten();
    let Some(after) = after else {
        return Ok(false);
    };
    let ids: Vec<(Uuid, bool)> = sqlx::query_as(
        "SELECT id, mime_type LIKE 'image/%' FROM storage.files
          WHERE id > $1 ORDER BY id LIMIT $2",
    )
    .bind(after)
    .bind(BACKFILL_STEP)
    .fetch_all(&mut *tx)
    .await?;
    let photos: Vec<Uuid> = ids.iter().filter(|(_, p)| *p).map(|(id, _)| *id).collect();
    // Joined again: a file deleted since the line above has no row to
    // refer to.
    sqlx::query(
        "INSERT INTO inplace.photo_queue (file_id, backfill)
         SELECT f.id, true FROM storage.files f WHERE f.id = ANY($1)
            FOR KEY SHARE OF f
         ON CONFLICT DO NOTHING",
    )
    .bind(&photos)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE inplace.photo_index SET backfill_after = $1")
        .bind(ids.last().map(|(id, _)| *id))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(!ids.is_empty())
}

/// Take up to `n` files to work on: new uploads before the old library.
pub async fn claim(pool: &PgPool, n: i64) -> sqlx::Result<Vec<Job>> {
    sqlx::query_as(
        "WITH due AS (
             SELECT file_id FROM inplace.photo_queue
              WHERE not_before <= now()
              ORDER BY backfill, not_before LIMIT $1
                FOR UPDATE SKIP LOCKED
         ), mine AS (
             UPDATE inplace.photo_queue q
                SET not_before = now() + make_interval(mins => $2), attempts = attempts + 1
               FROM due WHERE q.file_id = due.file_id
             RETURNING q.file_id, q.attempts, q.not_before
         )
         SELECT m.file_id, m.attempts, m.not_before, f.blob_hash::text, f.created_by AS owner
           FROM mine m JOIN storage.files f ON f.id = m.file_id",
    )
    .bind(n)
    .bind(CLAIM_MINUTES)
    .fetch_all(pool)
    .await
}

/// Done with it, unless the file was written again since the claim.
pub async fn finish(pool: &PgPool, job: &Job) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM inplace.photo_queue WHERE file_id = $1 AND not_before = $2")
        .bind(job.file_id)
        .bind(job.not_before)
        .execute(pool)
        .await?;
    Ok(())
}

/// Try again in `secs`. `counts`: whether this was a try at all, or the
/// models were out of reach.
pub async fn postpone(pool: &PgPool, job: &Job, secs: i32, counts: bool) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE inplace.photo_queue
            SET not_before = now() + make_interval(secs => $3), attempts = attempts - $4
          WHERE file_id = $1 AND not_before = $2",
    )
    .bind(job.file_id)
    .bind(job.not_before)
    .bind(f64::from(secs))
    .bind(i32::from(!counts))
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn content(pool: &PgPool, hash: &str) -> sqlx::Result<Option<Content>> {
    sqlx::query_as(
        "SELECT clip_model, face_model, embedding, face_count
           FROM inplace.photo_content WHERE blob_hash = $1",
    )
    .bind(hash)
    .fetch_optional(pool)
    .await
}

/// Keep what an analysis found. `embedding` none: it cannot be analysed,
/// for the reason in `error`.
pub async fn save_content(
    pool: &PgPool,
    hash: &str,
    content: &Content,
    error: Option<&str>,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO inplace.photo_content
             (blob_hash, clip_model, face_model, embedding, face_count, error)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (blob_hash) DO UPDATE SET
             clip_model = $2, face_model = $3, embedding = $4, face_count = $5,
             error = $6, analyzed_at = now()",
    )
    .bind(hash)
    .bind(&content.clip_model)
    .bind(&content.face_model)
    .bind(&content.embedding)
    .bind(content.face_count)
    .bind(error)
    .execute(pool)
    .await?;
    Ok(())
}

/// Forget contents no file has any more.
pub async fn sweep(pool: &PgPool) -> sqlx::Result<u64> {
    let r = sqlx::query(
        "DELETE FROM inplace.photo_content c
          WHERE NOT EXISTS (SELECT 1 FROM storage.files f WHERE f.blob_hash = c.blob_hash)",
    )
    .execute(pool)
    .await?;
    Ok(r.rows_affected())
}

/// Vectors of the tag sentences, kept so a start needs no text encoder.
pub async fn sentences(
    pool: &PgPool,
    model: &str,
    texts: &[String],
) -> sqlx::Result<Vec<(String, Vec<f32>)>> {
    sqlx::query_as(
        "SELECT sentence, embedding FROM inplace.photo_sentences
          WHERE text_model = $1 AND sentence = ANY($2)",
    )
    .bind(model)
    .bind(texts)
    .fetch_all(pool)
    .await
}

pub async fn save_sentence(
    pool: &PgPool,
    model: &str,
    text: &str,
    vector: &[f32],
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO inplace.photo_sentences (text_model, sentence, embedding)
         VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
    )
    .bind(model)
    .bind(text)
    .bind(vector)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn want_people(pool: &PgPool, user: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO inplace.photo_people_due (user_id) VALUES ($1) ON CONFLICT DO NOTHING",
    )
    .bind(user)
    .execute(pool)
    .await?;
    Ok(())
}

/// One account whose faces are to be grouped again. The row goes when the
/// transaction commits, and is another process's no more meanwhile.
pub async fn take_people(tx: &mut Transaction<'_, Postgres>) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "DELETE FROM inplace.photo_people_due WHERE user_id = (
             SELECT user_id FROM inplace.photo_people_due LIMIT 1 FOR UPDATE SKIP LOCKED)
         RETURNING user_id",
    )
    .fetch_optional(&mut **tx)
    .await
}

#[derive(Debug, sqlx::FromRow)]
pub struct Progress {
    pub enabled: bool,
    pub clip_model: String,
    pub face_model: Option<String>,
    pub scanning: bool,
    pub waiting: i64,
    pub analyzed: i64,
    pub refused: i64,
}

pub async fn progress(pool: &PgPool) -> sqlx::Result<Option<Progress>> {
    sqlx::query_as(
        "SELECT enabled, clip_model, face_model, backfill_after IS NOT NULL AS scanning,
                (SELECT count(*) FROM inplace.photo_queue) AS waiting,
                (SELECT count(*) FROM inplace.photo_content WHERE embedding IS NOT NULL) AS analyzed,
                (SELECT count(*) FROM inplace.photo_content WHERE embedding IS NULL) AS refused
           FROM inplace.photo_index",
    )
    .fetch_optional(pool)
    .await
}
