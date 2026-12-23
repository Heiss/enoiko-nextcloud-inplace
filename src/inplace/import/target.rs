//! The Enoiko side: the same repositories and services the server uses,
//! built without the server.
//!
//! Going through them, rather than writing tables, keeps the importer
//! correct when upstream changes what a file or a calendar event consists
//! of. SQL of our own is used only for what no upstream method can express
//! (original timestamps, Nextcloud's file ids).

use std::sync::Arc;

use sqlx::PgPool;

use crate::application::ports::blob_storage_ports::BlobStorageBackend;
use crate::application::services::calendar_service::CalendarService;
use crate::application::services::contact_service::ContactService;
use crate::application::services::storage_usage_service::StorageUsageService;
use crate::common::config::{AppConfig, StorageBackendType};
use crate::infrastructure::adapters::calendar_storage_adapter::CalendarStorageAdapter;
use crate::infrastructure::adapters::contact_storage_adapter::ContactStorageAdapter;
use crate::infrastructure::db::create_database_pools;
use crate::infrastructure::repositories::pg::{
    AddressBookPgRepository, AppPasswordPgRepository, CalendarEventPgRepository,
    CalendarPgRepository, CalendarTodoPgRepository, ContactGroupPgRepository, ContactPgRepository,
    DrivePgRepository, FileBlobReadRepository, FileBlobWriteRepository, FolderDbRepository,
    SharePgRepository, SubjectGroupPgRepository, UserPgRepository,
};
use crate::infrastructure::services::audio_metadata_service::AudioMetadataService;
use crate::infrastructure::services::blob_handler::BlobHandler;
use crate::infrastructure::services::entry_backend::{
    ActiveEntry, build_entry_backend, resolve_active_entry,
};
use crate::infrastructure::services::local_blob_backend::LocalBlobBackend;
use crate::infrastructure::services::media_metadata_service::MediaMetadataService;
use crate::infrastructure::services::pg_acl_engine::PgAclEngine;
use crate::infrastructure::services::retry_blob_backend::{RetryBlobBackend, RetryPolicy};

pub struct Target {
    pub config: AppConfig,
    pub pool: Arc<PgPool>,
    pub users: Arc<UserPgRepository>,
    pub app_passwords: AppPasswordPgRepository,
    pub drives: DrivePgRepository,
    pub folders: Arc<FolderDbRepository>,
    pub files: FileBlobWriteRepository,
    pub blobs: Arc<BlobHandler>,
    pub media: MediaMetadataService,
    pub audio: AudioMetadataService,
    pub calendars: CalendarService,
    pub contacts: ContactService,
    pub usage: StorageUsageService,
    pub authz: Arc<PgAclEngine>,
    pub groups: Arc<SubjectGroupPgRepository>,
    pub links: SharePgRepository,
}

impl Target {
    /// Connects like the server does, which also applies pending
    /// migrations: the importer works on an empty database.
    pub async fn open() -> Result<Self, String> {
        let config = AppConfig::from_env();
        // The server must be able to read the secrets stored here.
        crate::inplace::totp::set_key_material(&config.auth.jwt_secret);
        let mut quiet = config.clone();
        quiet.database.connection_string = connection_url(&config.database.connection_string)?;
        // Meant for requests. Removing a large account takes longer than that
        // (found by `run.sh bulk`: none could be imported a second time).
        quiet.database.statement_timeout_secs = 0;
        let pools = create_database_pools(&quiet)
            .await
            .map_err(|e| format!("Enoiko database: {e}"))?;
        let pool = Arc::new(pools.primary);
        let maintenance = Arc::new(pools.maintenance);

        let backend = backend(&config, &pool).await?;
        // The same references as the server counts: without the versions table
        // among them, content only a version needs would look unused.
        let blobs = Arc::new(
            BlobHandler::new(backend, pool.clone(), maintenance).with_reference_registry(
                crate::inplace::dav::versions::reference_registry(pool.clone()),
            ),
        );
        blobs
            .initialize()
            .await
            .map_err(|e| format!("blob storage: {e}"))?;

        let folders = Arc::new(FolderDbRepository::new(pool.clone()));
        let reads = Arc::new(FileBlobReadRepository::new(
            pool.clone(),
            blobs.clone(),
            folders.clone(),
        ));
        let files =
            FileBlobWriteRepository::new(pool.clone(), blobs.clone(), reads.blob_hash_cache());
        let groups = Arc::new(SubjectGroupPgRepository::new(pool.clone()));
        let authz = Arc::new(PgAclEngine::new(
            pool.clone(),
            folders.clone(),
            reads,
            groups.clone(),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        ));
        let users = Arc::new(UserPgRepository::new(pool.clone()));
        let calendar_storage = Arc::new(CalendarStorageAdapter::new(
            Arc::new(CalendarPgRepository::new(pool.clone())),
            Arc::new(CalendarEventPgRepository::new(pool.clone())),
            Arc::new(CalendarTodoPgRepository::new(pool.clone())),
        ));
        let contact_storage = Arc::new(ContactStorageAdapter::new(
            Arc::new(AddressBookPgRepository::new(pool.clone())),
            Arc::new(ContactPgRepository::new(pool.clone())),
            Arc::new(ContactGroupPgRepository::new(pool.clone())),
        ));
        let temp = std::env::temp_dir();
        Ok(Self {
            users: users.clone(),
            app_passwords: AppPasswordPgRepository::new(pool.clone()),
            drives: DrivePgRepository::new(pool.clone()),
            media: MediaMetadataService::new(pool.clone(), blobs.clone(), temp.clone()),
            audio: AudioMetadataService::new(pool.clone(), blobs.clone(), temp),
            calendars: CalendarService::new(calendar_storage, authz.clone()),
            contacts: ContactService::new(contact_storage, authz.clone()),
            usage: StorageUsageService::new(pool.clone(), users),
            links: SharePgRepository::new(pool.clone()),
            authz,
            groups,
            folders,
            files,
            blobs,
            pool,
            config,
        })
    }
}

impl Target {
    /// Commit `tx`, and with it everything before it, to the disk.
    pub async fn settle(
        &self,
        mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<(), sqlx::Error> {
        // Nothing is written for a transaction without an id of its own.
        sqlx::query("SELECT pg_current_xact_id(), set_config('synchronous_commit', 'on', TRUE)")
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    }

    /// Keep the ids Enoiko hands out in `table` clear of Nextcloud's, of
    /// which `highest` is the last one, by `gap`: rows bring theirs along,
    /// and Nextcloud goes on while accounts move one after the other.
    /// `moves` shift what Enoiko already has there, and what points to it,
    /// by `$1`; they only run before the first import.
    pub async fn reserve_ids(
        &self,
        table: &str,
        column: &str,
        highest: i64,
        gap: i64,
        moves: &[&str],
    ) -> Result<(), String> {
        let db = |e: sqlx::Error| format!("Enoiko database: {e}");
        let mut tx = self.pool.begin().await.map_err(db)?;
        // A running server adds rows.
        sqlx::query(&format!("LOCK TABLE {table} IN EXCLUSIVE MODE"))
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let sequence: String = sqlx::query_scalar("SELECT pg_get_serial_sequence($1, $2)")
            .bind(table)
            .bind(column)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
        let last: i64 = sqlx::query_scalar(&format!("SELECT last_value FROM {sequence}"))
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
        if last <= highest {
            let up = highest + gap;
            for sql in moves {
                sqlx::query(sql)
                    .bind(up)
                    .execute(&mut *tx)
                    .await
                    .map_err(db)?;
            }
            sqlx::query("SELECT setval($1::regclass, $2)")
                .bind(&sequence)
                .bind(last + up)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
        }
        tx.commit().await.map_err(db)
    }
}

/// The database URL with what every connection of the importer sets, there
/// because upstream's repositories open their own transactions.
///
/// * `inplace.no_activity`: bringing a file over is nothing the account did,
///   so the activity stream must not say "you created" for each.
/// * `inplace.importing`: whoever shared something years ago has not contacted
///   anybody today ("Recently contacted" comes over as it was).
/// * `synchronous_commit`: every file takes several commits, and on a hard
///   disk waiting for each would take longer than the files themselves. Should
///   the database server crash, it loses the last moment, in order: the
///   account is then not finished yet and is imported again. What an import
///   ends with waits for the disk ([`Target::settle`]).
fn connection_url(url: &str) -> Result<String, String> {
    let mut url = url::Url::parse(url).map_err(|e| format!("Enoiko database URL: {e}"))?;
    url.query_pairs_mut()
        .append_pair("options[inplace.no_activity]", "on")
        .append_pair("options[inplace.importing]", "on")
        .append_pair("options[synchronous_commit]", "off");
    Ok(url.into())
}

/// The backend the server would boot on (`create_core_services`), without
/// the read cache.
async fn backend(config: &AppConfig, pool: &PgPool) -> Result<Arc<dyn BlobStorageBackend>, String> {
    let entries = &config.storage_entries;
    let (backend, kind): (Arc<dyn BlobStorageBackend>, _) = if entries.is_empty() {
        if config.storage.backend != StorageBackendType::Local {
            return Err("declare the storage backend in OXICLOUD_STORAGE_ENTRIES".into());
        }
        (
            Arc::new(LocalBlobBackend::new(&config.storage_path)),
            StorageBackendType::Local,
        )
    } else {
        let entry = match resolve_active_entry(pool, entries).await? {
            ActiveEntry::Explicit(e) => e,
            ActiveEntry::Unset => &entries[0],
        };
        (
            build_entry_backend(entry, &config.storage_path),
            entry.backend.clone(),
        )
    };
    let retry = &config.storage.retry;
    if !retry.enabled || kind == StorageBackendType::Local {
        return Ok(backend);
    }
    Ok(Arc::new(RetryBlobBackend::new(
        backend,
        RetryPolicy {
            max_retries: retry.max_retries,
            initial_backoff: std::time::Duration::from_millis(retry.initial_backoff_ms),
            max_backoff: std::time::Duration::from_millis(retry.max_backoff_ms),
            backoff_multiplier: retry.backoff_multiplier,
        },
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setting_is_added_and_the_url_kept() {
        for (url, options) in [
            (
                "postgres://u:p%2Fw@db:5433/x",
                "-c inplace.no_activity=on -c inplace.importing=on -c synchronous_commit=off",
            ),
            (
                "postgres://u:p%2Fw@db:5433/x?sslmode=disable&options=-c%20a.b%3D1",
                "-c a.b=1 -c inplace.no_activity=on -c inplace.importing=on -c synchronous_commit=off",
            ),
        ] {
            let got: sqlx::postgres::PgConnectOptions =
                connection_url(url).unwrap().parse().unwrap();
            assert_eq!(got.get_options(), Some(options));
            assert_eq!((got.get_host(), got.get_port()), ("db", 5433));
        }
    }
}
