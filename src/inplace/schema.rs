//! The layer's own tables, in schema `inplace`, applied by the layer.
//!
//! Not in upstream's `migrations/`: upstream pins its newest migration
//! version in tests (`restore_service`'s bundle head) and in backup bundle
//! metadata, so every layer migration there would conflict with every
//! upstream migration that follows. The layer therefore keeps its own
//! ordered list here and its own ledger table, `inplace.migrations`.
//!
//! Applied at startup right after upstream's migrations (one seam in
//! `infrastructure/db.rs::run_migrations`), under a transaction-scoped
//! advisory lock so several instances starting at once
//! apply each step exactly once. Backups need nothing extra: `pg_dump`
//! takes the whole database, `inplace` included.
//!
//! Rules: never edit a step that has shipped; append a new one.

use sqlx::PgPool;
use tokio::sync::OnceCell;

/// `(version, sql)`, applied in order. Versions are plain integers.
const STEPS: &[(i32, &str)] = &[
    (
        1,
        // The uid a migrated Nextcloud account was created with, case
        // preserved (src/inplace/nc_uid.rs). Written by the importer; no
        // row means the uid is the username.
        "CREATE TABLE inplace.nc_uids (
        user_id    UUID PRIMARY KEY REFERENCES auth.users (id) ON DELETE CASCADE,
        nc_uid     TEXT NOT NULL,
        created_at TIMESTAMPTZ NOT NULL DEFAULT now()
     );
     -- Nextcloud's login lookup is case-insensitive, so two uids differing
     -- only in case cannot both be live there either.
     CREATE UNIQUE INDEX nc_uids_lower_uid ON inplace.nc_uids (LOWER(nc_uid));",
    ),
    (
        2,
        // The URI segment Nextcloud addressed a calendar / address book by
        // (`personal`, `contacts`, or a client's choice at MKCALENDAR).
        // No row: the collection is addressed by its UUID (src/inplace/dav/).
        "CREATE TABLE inplace.nc_calendars (
            calendar_id UUID PRIMARY KEY REFERENCES caldav.calendars (id) ON DELETE CASCADE,
            owner_id    UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
            uri         TEXT NOT NULL,
            UNIQUE (owner_id, uri)
         );
         CREATE TABLE inplace.nc_address_books (
            address_book_id UUID PRIMARY KEY REFERENCES carddav.address_books (id) ON DELETE CASCADE,
            owner_id        UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
            uri             TEXT NOT NULL,
            UNIQUE (owner_id, uri)
         );",
    ),
    (
        3,
        // The display name a migrated Nextcloud account had
        // (src/inplace/nc_profile.rs). Enoiko has no display names; no row
        // means the uid is shown, as Nextcloud does for an account without
        // one.
        "CREATE TABLE inplace.nc_profiles (
            user_id      UUID PRIMARY KEY REFERENCES auth.users (id) ON DELETE CASCADE,
            display_name TEXT NOT NULL,
            updated_at   TIMESTAMPTZ NOT NULL DEFAULT now()
         );",
    ),
    (
        4,
        // The Notes app's per-user settings (src/inplace/notes.rs). No row:
        // the app's defaults. One small row per user who changed one.
        "CREATE TABLE inplace.nc_notes_settings (
            user_id    UUID PRIMARY KEY REFERENCES auth.users (id) ON DELETE CASCADE,
            settings   JSONB NOT NULL,
            updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
         );",
    ),
    (
        5,
        // What Nextcloud keeps about a public link and upstream does not
        // (src/inplace/shares.rs). No row: empty label and note, downloads
        // allowed. Goes with the link.
        "CREATE TABLE inplace.nc_share_meta (
            share_id      UUID PRIMARY KEY REFERENCES storage.shares (id) ON DELETE CASCADE,
            label         TEXT NOT NULL DEFAULT '',
            note          TEXT NOT NULL DEFAULT '',
            hide_download BOOLEAN NOT NULL DEFAULT false
         );",
    ),
    (
        6,
        // The VCALENDAR header lines a client sent with a calendar object
        // (src/inplace/dav/vcal_header.rs). No row: upstream's header.
        "CREATE TABLE inplace.nc_calendar_object_headers (
            calendar_id UUID NOT NULL REFERENCES caldav.calendars (id) ON DELETE CASCADE,
            name        TEXT NOT NULL,
            header      TEXT NOT NULL,
            PRIMARY KEY (calendar_id, name)
         );",
    ),
    // 100-199: the Nextcloud importer (src/inplace/import/).
    (
        100,
        // nc_instance: the one Nextcloud this database was filled from. Its
        // `secret` is what the app passwords of migrated clients are hashed
        // with (src/inplace/nc_tokens.rs).
        // nc_imports: one row per imported account. No foreign key: the row
        // of an account that is being replaced outlives it.
        // nc_import_content: Nextcloud fileid + etag → content already
        // stored, so a repeated import does not read the bytes again.
        "CREATE TABLE inplace.nc_instance (
            only_row    BOOLEAN PRIMARY KEY DEFAULT true CHECK (only_row),
            instance_id TEXT NOT NULL,
            secret      TEXT NOT NULL,
            created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
         );
         CREATE TABLE inplace.nc_imports (
            nc_uid      TEXT PRIMARY KEY,
            user_id     UUID NOT NULL,
            state       TEXT NOT NULL CHECK (state IN ('running', 'done')),
            started_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
            finished_at TIMESTAMPTZ,
            report      JSONB
         );
         CREATE TABLE inplace.nc_import_content (
            nc_fileid BIGINT PRIMARY KEY,
            etag      TEXT NOT NULL,
            size      BIGINT NOT NULL,
            blob_hash TEXT NOT NULL
         );
         CREATE TABLE inplace.nc_login_names (
            login_name TEXT PRIMARY KEY,
            user_id    UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE
         );",
    ),
];

/// Arbitrary, fixed: the advisory-lock key of the layer's migrator.
const LOCK_KEY: i64 = 0x696e_706c_6163_6531; // "inplace1"

static READY: OnceCell<()> = OnceCell::const_new();

/// Make sure every step is applied. Cheap after the first success; a
/// failure is not remembered, so the next call retries.
pub async fn ensure(pool: &PgPool) -> Result<(), sqlx::Error> {
    READY.get_or_try_init(|| apply(pool)).await.map(|_| ())
}

async fn apply(pool: &PgPool) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(LOCK_KEY)
        .execute(&mut *tx)
        .await?;
    sqlx::query("CREATE SCHEMA IF NOT EXISTS inplace")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS inplace.migrations (
            version    INT PRIMARY KEY,
            applied_at TIMESTAMPTZ NOT NULL DEFAULT now()
         )",
    )
    .execute(&mut *tx)
    .await?;
    let done: Vec<i32> = sqlx::query_scalar("SELECT version FROM inplace.migrations")
        .fetch_all(&mut *tx)
        .await?;
    for (version, sql) in STEPS {
        if done.contains(version) {
            continue;
        }
        sqlx::raw_sql(sql).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO inplace.migrations (version) VALUES ($1)")
            .bind(version)
            .execute(&mut *tx)
            .await?;
        tracing::info!(target: "oxicloud::inplace", version, "applied layer schema step");
    }
    tx.commit().await
}

#[cfg(test)]
mod tests {
    use super::STEPS;

    #[test]
    fn steps_are_strictly_increasing() {
        assert!(STEPS.windows(2).all(|w| w[0].0 < w[1].0));
    }
}
