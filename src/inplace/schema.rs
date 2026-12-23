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
    (
        7,
        // Old file versions (src/inplace/versions.rs). A row holds one
        // reference on its blob, taken in the same transaction as the
        // overwrite that made it a version and released by the delete
        // trigger: the pair upstream uses for file_attached_blobs. Readers
        // of "what references a blob" learn about the table through
        // `inplace::versions::reference_registry` (seam in common/di.rs).
        r#"CREATE TABLE inplace.nc_file_versions (
            id           BIGSERIAL PRIMARY KEY,
            file_id      UUID NOT NULL REFERENCES storage.files (id) ON DELETE CASCADE,
            blob_hash    VARCHAR(64) NOT NULL,
            size         BIGINT NOT NULL,
            mime_type    TEXT NOT NULL,
            -- The content mtime of the version in Unix seconds; Nextcloud
            -- names a version by it.
            version_ts   BIGINT NOT NULL,
            -- Who wrote that content. No foreign key: deleting a user must
            -- not rewrite history (upstream's provenance convention).
            author       UUID,
            label        TEXT NOT NULL DEFAULT '',
            created_at   TIMESTAMPTZ NOT NULL DEFAULT now()
         );
         CREATE INDEX nc_file_versions_file
             ON inplace.nc_file_versions (file_id, version_ts DESC, id DESC);
         CREATE INDEX nc_file_versions_blob ON inplace.nc_file_versions (blob_hash);

         CREATE TRIGGER nc_file_versions_release_blob
             AFTER DELETE ON inplace.nc_file_versions
             FOR EACH ROW EXECUTE FUNCTION storage.decrement_blob_ref();

         -- Nextcloud's automatic expiry (files_versions "auto"), newest
         -- first: one version per 2 s in the first 10 s, per 10 s in the
         -- first minute, per minute in the first hour, per hour in the first
         -- day, per day in the first 30 days, per week after that. The
         -- newest version and labelled versions are always kept.
         CREATE FUNCTION inplace.nc_expire_versions(p_file_id UUID) RETURNS void AS $$
         DECLARE
             v_now      BIGINT := EXTRACT(EPOCH FROM now())::bigint;
             v_ends     BIGINT[] := ARRAY[10, 60, 3600, 86400, 2592000, -1];
             v_steps    BIGINT[] := ARRAY[2, 10, 60, 3600, 86400, 604800];
             v_band     INT := 1;
             v_prev     BIGINT;
             v_next     BIGINT;
             v_band_end BIGINT := v_now - 10;
             r          RECORD;
         BEGIN
             FOR r IN SELECT id, version_ts, label FROM inplace.nc_file_versions
                       WHERE file_id = p_file_id
                       ORDER BY version_ts DESC, id DESC
             LOOP
                 IF v_prev IS NULL THEN
                     v_prev := r.version_ts;
                     v_next := r.version_ts - v_steps[1];
                     CONTINUE;
                 END IF;
                 LOOP
                     IF v_ends[v_band] = -1 OR v_prev > v_band_end THEN
                         IF r.version_ts > v_next AND r.label = '' THEN
                             DELETE FROM inplace.nc_file_versions WHERE id = r.id;
                         ELSE
                             v_next := r.version_ts - v_steps[v_band];
                             v_prev := r.version_ts;
                         END IF;
                         EXIT;
                     END IF;
                     v_band := v_band + 1;
                     v_next := v_prev - v_steps[v_band];
                     IF v_ends[v_band] <> -1 THEN
                         v_band_end := v_now - v_ends[v_band];
                     END IF;
                 END LOOP;
             END LOOP;
         END;
         $$ LANGUAGE plpgsql;

         -- Upstream's `swap_blob_hash` is the only statement that changes a
         -- file's blob_hash. The old content becomes a version inside that
         -- statement's transaction, so there is no moment at which the old
         -- blob has lost its last reference. The all-zeros hash is
         -- upstream's placeholder for a write-behind file whose content has
         -- not landed yet: not a version.
         -- A version is addressed by its second, so one that would share a
         -- second with a kept (labelled) version moves to the next free one;
         -- Nextcloud would overwrite the older instead.
         CREATE FUNCTION inplace.nc_keep_version() RETURNS trigger AS $$
         DECLARE
             v_unmatched TEXT[];
             v_ts        BIGINT := EXTRACT(EPOCH FROM COALESCE(OLD.content_modified_at, OLD.updated_at))::bigint;
         BEGIN
             v_unmatched := storage.add_blob_references(ARRAY[OLD.blob_hash::text]);
             IF cardinality(v_unmatched) > 0 THEN
                 RAISE WARNING 'nc_keep_version: % names no blob, no version kept', OLD.blob_hash;
                 RETURN NULL;
             END IF;
             WHILE EXISTS (SELECT 1 FROM inplace.nc_file_versions
                            WHERE file_id = OLD.id AND version_ts = v_ts) LOOP
                 v_ts := v_ts + 1;
             END LOOP;
             INSERT INTO inplace.nc_file_versions
                 (file_id, blob_hash, size, mime_type, version_ts, author)
             VALUES (OLD.id, OLD.blob_hash, OLD.size, OLD.mime_type, v_ts,
                     COALESCE(OLD.content_modified_by, OLD.updated_by));
             PERFORM inplace.nc_expire_versions(OLD.id);
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;

         CREATE TRIGGER inplace_nc_keep_version
             AFTER UPDATE OF blob_hash ON storage.files
             FOR EACH ROW
             WHEN (OLD.blob_hash IS DISTINCT FROM NEW.blob_hash
                   AND OLD.blob_hash <> '0000000000000000000000000000000000000000000000000000000000000000')
             EXECUTE FUNCTION inplace.nc_keep_version();"#,
    ),
    (
        8,
        // Nextcloud accepts a client mtime after 1970-01-02 (src/inplace/
        // files.rs); upstream's CHECK floors content_modified_at at 2000.
        // Same constraint name, so upstream migrations that drop it still
        // do. NOT VALID: every existing row already meets the stricter old
        // bound, so no table scan or long lock at 10k-user scale; new and
        // updated rows are checked.
        "ALTER TABLE storage.files DROP CONSTRAINT IF EXISTS files_content_modified_at_floor;
         ALTER TABLE storage.files
             ADD CONSTRAINT files_content_modified_at_floor
             CHECK (content_modified_at > '1970-01-02Z') NOT VALID;",
    ),
    (
        9,
        // Nextcloud's system tags (src/inplace/dav/systemtags.rs). Names
        // are unique case-insensitively, as there. `revision` moves the
        // tag's ETag whenever an assignment changes. An assignment names a
        // file OR a folder and goes with it (`ON DELETE CASCADE`), so a
        // purged file leaves nothing behind.
        "CREATE TABLE inplace.nc_systemtags (
             id              BIGSERIAL PRIMARY KEY,
             name            TEXT NOT NULL,
             user_visible    BOOLEAN NOT NULL DEFAULT TRUE,
             user_assignable BOOLEAN NOT NULL DEFAULT TRUE,
             color           TEXT NOT NULL DEFAULT '',
             revision        BIGINT NOT NULL DEFAULT 0,
             created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
         );
         CREATE UNIQUE INDEX nc_systemtags_lower_name ON inplace.nc_systemtags (LOWER(name));

         CREATE TABLE inplace.nc_systemtag_objects (
             tag_id     BIGINT NOT NULL REFERENCES inplace.nc_systemtags (id) ON DELETE CASCADE,
             file_id    UUID REFERENCES storage.files (id) ON DELETE CASCADE,
             folder_id  UUID REFERENCES storage.folders (id) ON DELETE CASCADE,
             created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
             CHECK ((file_id IS NULL) <> (folder_id IS NULL))
         );
         CREATE UNIQUE INDEX nc_systemtag_objects_file
             ON inplace.nc_systemtag_objects (file_id, tag_id) WHERE file_id IS NOT NULL;
         CREATE UNIQUE INDEX nc_systemtag_objects_folder
             ON inplace.nc_systemtag_objects (folder_id, tag_id) WHERE folder_id IS NOT NULL;
         CREATE INDEX nc_systemtag_objects_tag ON inplace.nc_systemtag_objects (tag_id);",
    ),
    (
        10,
        // Where each incoming share sits in its recipient's Nextcloud tree
        // (src/inplace/share_mounts.rs). The importer's schema step 101
        // creates the same table, so both say IF NOT EXISTS and whichever
        // runs first wins. `target`: absolute, leading "/", no trailing
        // "/"; NULL = removed by the recipient; no row = not placed yet.
        "CREATE TABLE IF NOT EXISTS inplace.nc_share_targets (
             recipient_id  UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
             resource_type TEXT NOT NULL CHECK (resource_type IN ('file', 'folder')),
             resource_id   UUID NOT NULL,
             target        TEXT,
             updated_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
             PRIMARY KEY (recipient_id, resource_type, resource_id)
         );
         CREATE INDEX IF NOT EXISTS nc_share_targets_target
             ON inplace.nc_share_targets (recipient_id, target);",
    ),
    (
        11,
        // TOTP second factor (src/inplace/totp.rs). `secret_enc` is
        // AES-256-GCM under a key derived from ENOIKO_TOTP_KEY or the JWT
        // secret; `key_id` is that key's fingerprint. `last_step` is the
        // newest 30 s step used, so a code works once. Backup codes are
        // stored as hashes ("sha256:…"; the importer may write Nextcloud's
        // own hash format) and spent by setting `used_at`.
        "CREATE TABLE inplace.nc_totp (
             user_id    UUID PRIMARY KEY REFERENCES auth.users (id) ON DELETE CASCADE,
             secret_enc BYTEA NOT NULL,
             nonce      BYTEA NOT NULL,
             key_id     TEXT NOT NULL,
             enabled    BOOLEAN NOT NULL DEFAULT FALSE,
             last_step  BIGINT,
             created_at TIMESTAMPTZ NOT NULL DEFAULT now()
         );
         CREATE TABLE inplace.nc_totp_backup_codes (
             user_id   UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
             code_hash TEXT NOT NULL,
             used_at   TIMESTAMPTZ,
             PRIMARY KEY (user_id, code_hash)
         );",
    ),
    (
        12,
        // Nextcloud OAuth2 clients (src/inplace/oauth2.rs). `secret_hash`
        // is "sha512:<hex>" for a client made here, "nc-hmac:<hex>" for one
        // the importer took over. A grant's `hashed_code` is sha512 of its
        // code, later of its refresh token (Nextcloud's own hash);
        // `token_count` 0 = code not exchanged yet. `access_hash` is sha512
        // of the current access token, which is the plaintext of the app
        // password `app_password_id`; NULL for a grant the importer carried
        // over, whose token is found through that app password instead.
        "CREATE TABLE inplace.nc_oauth_clients (
             id                BIGSERIAL PRIMARY KEY,
             name              TEXT NOT NULL,
             redirect_uri      TEXT NOT NULL,
             client_identifier TEXT NOT NULL UNIQUE,
             secret_hash       TEXT NOT NULL,
             created_at        TIMESTAMPTZ NOT NULL DEFAULT now()
         );
         CREATE TABLE inplace.nc_oauth_grants (
             id                BIGSERIAL PRIMARY KEY,
             client_id         BIGINT NOT NULL REFERENCES inplace.nc_oauth_clients (id) ON DELETE CASCADE,
             user_id           UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
             hashed_code       TEXT NOT NULL UNIQUE,
             token_count       INT NOT NULL DEFAULT 0,
             code_created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
             app_password_id   UUID REFERENCES auth.app_passwords (id) ON DELETE SET NULL,
             access_hash       TEXT,
             access_expires_at TIMESTAMPTZ
         );
         CREATE INDEX nc_oauth_grants_access ON inplace.nc_oauth_grants (access_hash);
         CREATE INDEX nc_oauth_grants_app_password ON inplace.nc_oauth_grants (app_password_id);",
    ),
    (
        13,
        // App passwords from a Nextcloud pairing may create shares and
        // links, as on Nextcloud (decision nc-app-password-sharing.md).
        // Only rows that can also write files: a token without file
        // access must not share what it cannot read.
        // Pairings minted before carried `sharing:ro`; widen those, and
        // only those: a credential the user made by hand keeps exactly
        // the scopes they chose. One pass over a per-user table of a few
        // rows each; no triggers on it.
        "UPDATE auth.app_passwords
            SET scopes = replace(scopes, 'enoiko:sharing:ro', 'enoiko:sharing:rw')
          WHERE origin = 'nextcloud' AND scopes LIKE '%enoiko:sharing:ro%'
            AND scopes LIKE '%enoiko:files:rw%';",
    ),
    (
        14,
        // Activity (decision nc-activity.md). The triggers note what
        // happened in the same transaction as the change, so every door
        // counts and nothing is lost; the worker in `activity.rs` turns the
        // queue into one row per user who sees the item. A change counts
        // only when `updated_at` moves with it, so an upstream backfill
        // does not flood every stream. A folder trashed or restored counts
        // once: the files and folders inside it carry no
        // `original_*` pointer. Paths are taken here, as they are at the
        // time of the change. Nothing here may fail a user's write: the
        // queue takes NULLs and the worker skips what it cannot place.
        // The importer sets `inplace.no_activity`.
        "CREATE TABLE inplace.nc_activity_queue (
            id          BIGSERIAL PRIMARY KEY,
            object_kind TEXT NOT NULL CHECK (object_kind IN ('file', 'folder')),
            object_id   UUID NOT NULL,
            kind        TEXT NOT NULL,
            actor       UUID,
            drive_id    UUID NOT NULL,
            name        TEXT,
            dir         TEXT,
            old_name    TEXT,
            old_dir     TEXT,
            dest_folder UUID,
            parent      UUID,
            subject_type TEXT,
            subject_id  UUID,
            at          TIMESTAMPTZ NOT NULL DEFAULT now()
         );
         CREATE TABLE inplace.nc_activity (
            activity_id   BIGSERIAL PRIMARY KEY,
            affected_user UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
            actor         UUID REFERENCES auth.users (id) ON DELETE SET NULL,
            kind          TEXT NOT NULL,
            object_kind   TEXT NOT NULL,
            object_id     UUID NOT NULL,
            path          TEXT NOT NULL,
            old_path      TEXT,
            dest_folder   UUID,
            dest_path     TEXT,
            subject_type  TEXT,
            subject_id    UUID,
            at            TIMESTAMPTZ NOT NULL
         );
         CREATE INDEX nc_activity_stream ON inplace.nc_activity (affected_user, activity_id);
         CREATE INDEX nc_activity_at ON inplace.nc_activity (at);

         CREATE FUNCTION inplace.nc_activity_off() RETURNS boolean AS $$
             SELECT pg_trigger_depth() > 1
                 OR coalesce(current_setting('inplace.no_activity', true), '') = 'on'
         $$ LANGUAGE sql STABLE;

         -- The path of a folder below its drive's root, '' for the root.
         CREATE FUNCTION inplace.nc_folder_rel(folder UUID, root UUID) RETURNS TEXT AS $$
             SELECT CASE WHEN folder = root THEN ''
                         ELSE substr(f.path, length(r.path) + 2) END
               FROM storage.folders f, storage.folders r
              WHERE f.id = folder AND r.id = root
         $$ LANGUAGE sql STABLE;

         -- A path in the owner's tree as a recipient sees it: below the
         -- shared item `rp`, which they have mounted as `name`; NULL when
         -- the path is not below it.
         CREATE FUNCTION inplace.nc_mounted(p TEXT, rp TEXT, name TEXT) RETURNS TEXT AS $$
             SELECT CASE WHEN p = rp THEN name
                         WHEN left(p, length(rp) + 1) = rp || '/'
                              THEN name || substr(p, length(rp) + 1)
                    END
         $$ LANGUAGE sql IMMUTABLE;

         CREATE FUNCTION inplace.nc_activity_files_ins() RETURNS trigger AS $$
         BEGIN
             IF inplace.nc_activity_off() THEN RETURN NULL; END IF;
             INSERT INTO inplace.nc_activity_queue
                 (object_kind, object_id, kind, actor, drive_id, name, dir, parent)
             SELECT 'file', n.id, 'created', n.created_by, d.id, n.name,
                    inplace.nc_folder_rel(n.folder_id, d.root_folder_id), n.folder_id
               FROM new_rows n JOIN storage.drives d ON d.id = n.drive_id
              WHERE NOT n.is_trashed AND n.folder_id IS NOT NULL
                AND d.default_for_user IS NOT NULL;
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;

         CREATE FUNCTION inplace.nc_activity_files_upd() RETURNS trigger AS $$
         BEGIN
             IF inplace.nc_activity_off() THEN RETURN NULL; END IF;
             INSERT INTO inplace.nc_activity_queue
                 (object_kind, object_id, kind, actor, drive_id, name, dir,
                  old_name, old_dir, dest_folder, parent)
             SELECT 'file', c.id, c.kind,
                    CASE WHEN c.kind = 'changed' THEN c.content_modified_by ELSE c.updated_by END,
                    d.id, c.name, inplace.nc_folder_rel(c.folder_id, d.root_folder_id),
                    c.old_name, inplace.nc_folder_rel(c.old_folder, d.root_folder_id),
                    CASE WHEN c.kind = 'moved' THEN c.folder_id END, c.folder_id
               FROM (
                 SELECT n.id, n.updated_by, n.content_modified_by, n.drive_id,
                        n.name, n.folder_id, o.name AS old_name, o.folder_id AS old_folder,
                        CASE
                          WHEN NOT o.is_trashed AND n.is_trashed
                               AND n.original_folder_id IS NOT NULL THEN 'deleted'
                          WHEN o.is_trashed AND NOT n.is_trashed
                               AND o.original_folder_id IS NOT NULL THEN 'restored'
                          WHEN o.is_trashed OR n.is_trashed THEN NULL
                          WHEN o.folder_id IS DISTINCT FROM n.folder_id THEN 'moved'
                          WHEN o.name <> n.name THEN 'renamed'
                          WHEN o.content_modified_at IS DISTINCT FROM n.content_modified_at
                               AND o.blob_hash <> repeat('0', 64) THEN 'changed'
                        END AS kind
                   FROM old_rows o JOIN new_rows n USING (id)
                  WHERE o.updated_at IS DISTINCT FROM n.updated_at
                    AND n.folder_id IS NOT NULL
               ) c
               JOIN storage.drives d ON d.id = c.drive_id
              WHERE c.kind IS NOT NULL AND d.default_for_user IS NOT NULL;
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;

         CREATE FUNCTION inplace.nc_activity_folders_ins() RETURNS trigger AS $$
         BEGIN
             IF inplace.nc_activity_off() THEN RETURN NULL; END IF;
             INSERT INTO inplace.nc_activity_queue
                 (object_kind, object_id, kind, actor, drive_id, name, dir, parent)
             SELECT 'folder', n.id, 'created', n.created_by, d.id, n.name,
                    inplace.nc_folder_rel(n.parent_id, d.root_folder_id), n.parent_id
               FROM new_rows n JOIN storage.drives d ON d.id = n.drive_id
              WHERE NOT n.is_trashed AND n.parent_id IS NOT NULL
                AND d.default_for_user IS NOT NULL;
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;

         CREATE FUNCTION inplace.nc_activity_folders_upd() RETURNS trigger AS $$
         BEGIN
             IF inplace.nc_activity_off() THEN RETURN NULL; END IF;
             INSERT INTO inplace.nc_activity_queue
                 (object_kind, object_id, kind, actor, drive_id, name, dir,
                  old_name, old_dir, dest_folder, parent)
             SELECT 'folder', c.id, c.kind, c.updated_by,
                    d.id, c.name, inplace.nc_folder_rel(c.parent_id, d.root_folder_id),
                    c.old_name, inplace.nc_folder_rel(c.old_parent, d.root_folder_id),
                    CASE WHEN c.kind = 'moved' THEN c.parent_id END, c.parent_id
               FROM (
                 SELECT n.id, n.updated_by, n.drive_id, n.name, n.parent_id,
                        o.name AS old_name, o.parent_id AS old_parent,
                        CASE
                          WHEN NOT o.is_trashed AND n.is_trashed
                               AND n.original_parent_id IS NOT NULL THEN 'deleted'
                          WHEN o.is_trashed AND NOT n.is_trashed
                               AND o.original_parent_id IS NOT NULL THEN 'restored'
                          WHEN o.is_trashed OR n.is_trashed THEN NULL
                          WHEN o.parent_id IS DISTINCT FROM n.parent_id THEN 'moved'
                          WHEN o.name <> n.name THEN 'renamed'
                        END AS kind
                   FROM old_rows o JOIN new_rows n USING (id)
                  WHERE o.updated_at IS DISTINCT FROM n.updated_at
                    AND n.parent_id IS NOT NULL
               ) c
               JOIN storage.drives d ON d.id = c.drive_id
              WHERE c.kind IS NOT NULL AND d.default_for_user IS NOT NULL;
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;

         CREATE TRIGGER inplace_nc_activity_ins AFTER INSERT ON storage.files
             REFERENCING NEW TABLE AS new_rows
             FOR EACH STATEMENT EXECUTE FUNCTION inplace.nc_activity_files_ins();
         CREATE TRIGGER inplace_nc_activity_upd AFTER UPDATE ON storage.files
             REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows
             FOR EACH STATEMENT EXECUTE FUNCTION inplace.nc_activity_files_upd();
         CREATE TRIGGER inplace_nc_activity_ins AFTER INSERT ON storage.folders
             REFERENCING NEW TABLE AS new_rows
             FOR EACH STATEMENT EXECUTE FUNCTION inplace.nc_activity_folders_ins();
         CREATE TRIGGER inplace_nc_activity_upd AFTER UPDATE ON storage.folders
             REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows
             FOR EACH STATEMENT EXECUTE FUNCTION inplace.nc_activity_folders_upd();

         -- Shares: a grant made or taken back. A removal names no actor,
         -- so it is the owner's, the only one who manages shares here. The
         -- owner's own grant and cleanups from a delete (depth 2) do not
         -- count.
         CREATE FUNCTION inplace.nc_activity_grants() RETURNS trigger AS $$
         BEGIN
             IF inplace.nc_activity_off() THEN RETURN NULL; END IF;
             INSERT INTO inplace.nc_activity_queue
                 (object_kind, object_id, kind, actor, drive_id, name, dir, parent,
                  subject_type, subject_id)
             SELECT g.resource_type::text, g.resource_id,
                    CASE WHEN TG_OP = 'INSERT' THEN 'shared' ELSE 'unshared' END,
                    CASE WHEN TG_OP = 'INSERT' THEN g.granted_by ELSE d.default_for_user END,
                    d.id, coalesce(fo.name, fi.name),
                    inplace.nc_folder_rel(coalesce(fo.parent_id, fi.folder_id), d.root_folder_id),
                    coalesce(fo.parent_id, fi.folder_id), g.subject_type::text, g.subject_id
               FROM changed_rows g
               LEFT JOIN storage.folders fo ON g.resource_type::text = 'folder' AND fo.id = g.resource_id
               LEFT JOIN storage.files fi ON g.resource_type::text = 'file' AND fi.id = g.resource_id
               JOIN storage.drives d ON d.id = coalesce(fo.drive_id, fi.drive_id)
              WHERE d.default_for_user IS NOT NULL AND g.role::text <> 'owner'
                AND NOT (g.subject_type::text = 'user' AND g.subject_id = d.default_for_user);
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;
         CREATE TRIGGER inplace_nc_activity_ins AFTER INSERT ON storage.role_grants
             REFERENCING NEW TABLE AS changed_rows
             FOR EACH STATEMENT EXECUTE FUNCTION inplace.nc_activity_grants();
         CREATE TRIGGER inplace_nc_activity_del AFTER DELETE ON storage.role_grants
             REFERENCING OLD TABLE AS changed_rows
             FOR EACH STATEMENT EXECUTE FUNCTION inplace.nc_activity_grants();",
    ),
    (
        15,
        // Nextcloud user locks (files_lock, decision nc-files-lock.md):
        // one per file, gone with the file or the person.
        "CREATE TABLE inplace.nc_file_locks (
            file_id    UUID PRIMARY KEY REFERENCES storage.files (id) ON DELETE CASCADE,
            owner      UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
            token      TEXT NOT NULL UNIQUE,
            created_at TIMESTAMPTZ NOT NULL DEFAULT now()
         );",
    ),
    (
        16,
        // Shares by mail (sharebymail, decision nc-share-by-mail.md): the
        // address an upstream link was sent to. Gone with the link.
        "CREATE TABLE inplace.nc_mail_shares (
            share_id UUID PRIMARY KEY REFERENCES storage.shares (id) ON DELETE CASCADE,
            email    TEXT NOT NULL
         );",
    ),
    (
        17,
        // Comments on files and folders (src/inplace/dav/comments.rs) and
        // each reader's mark, gone with the item. A deleted author's
        // comments stay, under their Nextcloud uid, as on Nextcloud.
        "CREATE TABLE inplace.nc_comments (
            id         BIGSERIAL PRIMARY KEY,
            file_id    UUID REFERENCES storage.files (id) ON DELETE CASCADE,
            folder_id  UUID REFERENCES storage.folders (id) ON DELETE CASCADE,
            actor_uid  TEXT NOT NULL,
            actor_user UUID REFERENCES auth.users (id) ON DELETE SET NULL,
            verb       TEXT NOT NULL,
            message    TEXT NOT NULL,
            created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
            CHECK ((file_id IS NULL) <> (folder_id IS NULL))
         );
         CREATE INDEX nc_comments_file ON inplace.nc_comments (file_id, created_at)
             WHERE file_id IS NOT NULL;
         CREATE INDEX nc_comments_folder ON inplace.nc_comments (folder_id, created_at)
             WHERE folder_id IS NOT NULL;
         CREATE TABLE inplace.nc_comment_read_markers (
            user_id   UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
            file_id   UUID REFERENCES storage.files (id) ON DELETE CASCADE,
            folder_id UUID REFERENCES storage.folders (id) ON DELETE CASCADE,
            marked_at TIMESTAMPTZ NOT NULL,
            CHECK ((file_id IS NULL) <> (folder_id IS NULL))
         );
         CREATE UNIQUE INDEX nc_comment_read_markers_file
             ON inplace.nc_comment_read_markers (user_id, file_id) WHERE file_id IS NOT NULL;
         CREATE UNIQUE INDEX nc_comment_read_markers_folder
             ON inplace.nc_comment_read_markers (user_id, folder_id) WHERE folder_id IS NOT NULL;",
    ),
    (
        18,
        // Online status (user_status, src/inplace/user_status.rs): one row
        // per account, gone with it. Times are Unix seconds, as Nextcloud's.
        "CREATE TABLE inplace.nc_user_status (
            user_id         UUID PRIMARY KEY REFERENCES auth.users (id) ON DELETE CASCADE,
            status          TEXT NOT NULL,
            status_at       BIGINT NOT NULL,
            is_user_defined BOOLEAN NOT NULL DEFAULT false,
            message         TEXT,
            message_id      TEXT,
            icon            TEXT,
            clear_at        BIGINT
         );",
    ),
    (
        19,
        // Comments in the activity stream (decision nc-activity.md): a
        // posted comment is queued like a file change, so it reaches the
        // owner and every recipient who sees the item, each under their own
        // path. The text is read from the comment when the stream is shown,
        // so a deleted comment shows an empty message, as on Nextcloud.
        "ALTER TABLE inplace.nc_activity_queue ADD COLUMN comment_id BIGINT;
         ALTER TABLE inplace.nc_activity ADD COLUMN comment_id BIGINT;
         CREATE FUNCTION inplace.nc_activity_comment() RETURNS trigger AS $$
         BEGIN
             IF inplace.nc_activity_off() THEN RETURN NULL; END IF;
             IF NEW.file_id IS NOT NULL THEN
                 INSERT INTO inplace.nc_activity_queue
                     (object_kind, object_id, kind, actor, drive_id, name, dir, parent, comment_id)
                 SELECT 'file', f.id, 'commented', NEW.actor_user, d.id, f.name,
                        inplace.nc_folder_rel(f.folder_id, d.root_folder_id), f.folder_id, NEW.id
                   FROM storage.files f JOIN storage.drives d ON d.id = f.drive_id
                  WHERE f.id = NEW.file_id AND NOT f.is_trashed AND f.folder_id IS NOT NULL
                    AND d.default_for_user IS NOT NULL;
             ELSE
                 INSERT INTO inplace.nc_activity_queue
                     (object_kind, object_id, kind, actor, drive_id, name, dir, parent, comment_id)
                 SELECT 'folder', f.id, 'commented', NEW.actor_user, d.id, f.name,
                        inplace.nc_folder_rel(f.parent_id, d.root_folder_id), f.parent_id, NEW.id
                   FROM storage.folders f JOIN storage.drives d ON d.id = f.drive_id
                  WHERE f.id = NEW.folder_id AND NOT f.is_trashed AND f.parent_id IS NOT NULL
                    AND d.default_for_user IS NOT NULL;
             END IF;
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;
         CREATE TRIGGER inplace_nc_activity_comment AFTER INSERT ON inplace.nc_comments
             FOR EACH ROW EXECUTE FUNCTION inplace.nc_activity_comment();",
    ),
    (
        20,
        // Push notifications through Nextcloud's push proxy
        // (src/inplace/push.rs). One signing key per account, sealed with
        // the layer's at-rest key; one device per app password, gone with
        // it. The queue is filled in the transaction that adds or reads a
        // notification, and only for an account with a device, so it
        // stays empty on an instance without phones.
        "CREATE TABLE inplace.nc_push_keys (
            user_id     UUID PRIMARY KEY REFERENCES auth.users (id) ON DELETE CASCADE,
            public_key  TEXT NOT NULL,
            nonce       BYTEA NOT NULL,
            private_key BYTEA NOT NULL,
            key_id      TEXT NOT NULL
         );
         CREATE TABLE inplace.nc_push_devices (
            app_password_id   UUID PRIMARY KEY REFERENCES auth.app_passwords (id) ON DELETE CASCADE,
            user_id           UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
            device_identifier TEXT NOT NULL,
            device_public_key TEXT NOT NULL,
            push_token_hash   TEXT NOT NULL,
            proxy_server      TEXT NOT NULL,
            app_type          TEXT NOT NULL,
            created_at        TIMESTAMPTZ NOT NULL DEFAULT now()
         );
         CREATE INDEX nc_push_devices_user ON inplace.nc_push_devices (user_id);
         CREATE TABLE inplace.nc_push_queue (
            id              BIGSERIAL PRIMARY KEY,
            user_id         UUID NOT NULL,
            notification_id UUID NOT NULL,
            kind            TEXT NOT NULL CHECK (kind IN ('new', 'delete')),
            -- The number the phones know it by; set for a deletion, which
            -- outlives the row that holds it.
            nid             BIGINT
         );
         CREATE FUNCTION inplace.nc_push_new() RETURNS trigger AS $$
         BEGIN
             INSERT INTO inplace.nc_push_queue (user_id, notification_id, kind)
             SELECT NEW.user_id, NEW.id, 'new'
              WHERE NEW.read_at IS NULL AND EXISTS (
                    SELECT 1 FROM inplace.nc_push_devices WHERE user_id = NEW.user_id);
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;
         -- Read, or deleted while unread: gone from the phones too. Only a
         -- notification that has a number was ever pushed. BEFORE DELETE,
         -- because the number goes with the row.
         CREATE FUNCTION inplace.nc_push_gone() RETURNS trigger AS $$
         BEGIN
             IF TG_OP = 'DELETE' AND OLD.read_at IS NOT NULL THEN RETURN OLD; END IF;
             INSERT INTO inplace.nc_push_queue (user_id, notification_id, kind, nid)
             SELECT OLD.user_id, OLD.id, 'delete', i.id
               FROM inplace.nc_notification_ids i
              WHERE i.notification_id = OLD.id AND EXISTS (
                    SELECT 1 FROM inplace.nc_push_devices WHERE user_id = OLD.user_id);
             IF TG_OP = 'DELETE' THEN RETURN OLD; END IF;
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;
         CREATE TRIGGER inplace_nc_push_new AFTER INSERT ON notif.notifications
             FOR EACH ROW EXECUTE FUNCTION inplace.nc_push_new();
         CREATE TRIGGER inplace_nc_push_read AFTER UPDATE OF read_at ON notif.notifications
             FOR EACH ROW WHEN (OLD.read_at IS NULL AND NEW.read_at IS NOT NULL)
             EXECUTE FUNCTION inplace.nc_push_gone();
         CREATE TRIGGER inplace_nc_push_deleted BEFORE DELETE ON notif.notifications
             FOR EACH ROW EXECUTE FUNCTION inplace.nc_push_gone();",
    ),
    (
        21,
        // The dashboard (decision nc-dashboard.md): an account's widget
        // layout and the statuses it shows, and when a user status last
        // changed what others see (the "Recent statuses" widget sorts by
        // it, like Nextcloud's status_message_timestamp): a message, its
        // icon, or a status the person chose; not the heartbeat's
        // automatic online/away. Kept by a trigger, so every writer of the
        // status table keeps it right.
        "CREATE TABLE inplace.nc_dashboard (
            user_id  UUID PRIMARY KEY REFERENCES auth.users (id) ON DELETE CASCADE,
            layout   TEXT[],
            statuses TEXT[]
         );
         ALTER TABLE inplace.nc_user_status ADD COLUMN message_at BIGINT NOT NULL DEFAULT 0;
         CREATE FUNCTION inplace.nc_user_status_message_at() RETURNS trigger
         LANGUAGE plpgsql AS $$
         BEGIN
             IF TG_OP = 'INSERT'
                OR (NEW.is_user_defined AND NEW.status IS DISTINCT FROM OLD.status)
                OR NEW.message IS DISTINCT FROM OLD.message
                OR NEW.message_id IS DISTINCT FROM OLD.message_id
                OR NEW.icon IS DISTINCT FROM OLD.icon THEN
                 NEW.message_at := extract(epoch FROM clock_timestamp())::bigint;
             END IF;
             RETURN NEW;
         END $$;
         CREATE TRIGGER inplace_nc_user_status_message_at
             BEFORE INSERT OR UPDATE ON inplace.nc_user_status
             FOR EACH ROW EXECUTE FUNCTION inplace.nc_user_status_message_at();",
    ),
    (
        22,
        // Impersonation (decision nc-impersonate.md): the token family an
        // administrator's impersonation session belongs to, and who started
        // it, so ending it can revoke exactly that family and sign the
        // administrator back in.
        "CREATE TABLE inplace.nc_impersonations (
            family_id    UUID PRIMARY KEY,
            impersonator UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
            impersonated UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
            started_at   TIMESTAMPTZ NOT NULL DEFAULT now()
         );",
    ),
    (
        23,
        // Suspicious sign-ins (decision nc-suspicious-login.md): each new
        // token family is queued by a trigger, so a sign-in by any door is
        // judged without a hook in upstream's login paths; the history of
        // addresses, and the suspicious sign-ins with Nextcloud's
        // notification states (1 sent, 2 duplicate, 3 and 4 peaks).
        "CREATE TABLE inplace.nc_login_queue (
            session_id UUID PRIMARY KEY,
            queued_at  TIMESTAMPTZ NOT NULL DEFAULT now()
         );
         CREATE TABLE inplace.nc_login_addresses (
            user_id UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
            ip      TEXT NOT NULL,
            seen_at TIMESTAMPTZ NOT NULL DEFAULT now()
         );
         CREATE INDEX nc_login_addresses_user ON inplace.nc_login_addresses (user_id, seen_at);
         CREATE TABLE inplace.nc_suspicious_logins (
            id                 BIGSERIAL PRIMARY KEY,
            user_id            UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
            ip                 TEXT NOT NULL,
            session_id         UUID,
            created_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
            notification_state SMALLINT NOT NULL DEFAULT 0
         );
         CREATE INDEX nc_suspicious_logins_user ON inplace.nc_suspicious_logins (user_id, created_at);
         CREATE FUNCTION inplace.nc_login_queued() RETURNS trigger
         LANGUAGE plpgsql AS $$
         BEGIN
             -- A rotated refresh token joins its family; only a family's
             -- first session is a sign-in.
             IF NOT EXISTS (SELECT 1 FROM auth.sessions
                             WHERE family_id = NEW.family_id AND id <> NEW.id) THEN
                 INSERT INTO inplace.nc_login_queue (session_id) VALUES (NEW.id)
                 ON CONFLICT DO NOTHING;
             END IF;
             RETURN NULL;
         END $$;
         CREATE TRIGGER inplace_nc_login_queued
             AFTER INSERT ON auth.sessions
             FOR EACH ROW EXECUTE FUNCTION inplace.nc_login_queued();",
    ),
    (
        24,
        // Paperless-ngx per account (decision nc-paperless.md), where
        // Nextcloud keeps it in the account's preferences, token included.
        "CREATE TABLE inplace.nc_paperless (
            user_id UUID PRIMARY KEY REFERENCES auth.users (id) ON DELETE CASCADE,
            url     TEXT NOT NULL,
            token   TEXT NOT NULL
         );",
    ),
    (
        25,
        // "Recently contacted" (src/inplace/dav/contacts_interaction.rs):
        // every sharing with an account or by mail is queued, from any
        // door, by these triggers; the importer sets `inplace.importing`
        // so that moving old shares in contacts nobody. The cards are
        // ordinary contacts in a book of the owner's; this table holds who
        // each one is and when they were last contacted.
        "CREATE TABLE inplace.nc_interaction_queue (
            id        BIGSERIAL PRIMARY KEY,
            owner     UUID NOT NULL,
            recipient UUID,
            email     TEXT
         );
         CREATE TABLE inplace.nc_recent_contacts (
            contact_id   UUID PRIMARY KEY REFERENCES carddav.contacts (id) ON DELETE CASCADE,
            owner        UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
            key          TEXT NOT NULL,
            last_contact TIMESTAMPTZ NOT NULL,
            UNIQUE (owner, key)
         );
         CREATE INDEX nc_recent_contacts_last ON inplace.nc_recent_contacts (last_contact);
         CREATE FUNCTION inplace.nc_queue_grant_interaction() RETURNS trigger
         LANGUAGE plpgsql AS $$
         BEGIN
            IF current_setting('inplace.importing', true) IS DISTINCT FROM 'on' THEN
               INSERT INTO inplace.nc_interaction_queue (owner, recipient)
               VALUES (NEW.granted_by, NEW.subject_id);
            END IF;
            RETURN NULL;
         END $$;
         CREATE TRIGGER nc_queue_grant_interaction AFTER INSERT ON storage.role_grants
            FOR EACH ROW WHEN (NEW.subject_type = 'user' AND NEW.granted_by <> NEW.subject_id)
            EXECUTE FUNCTION inplace.nc_queue_grant_interaction();
         CREATE FUNCTION inplace.nc_queue_mail_interaction() RETURNS trigger
         LANGUAGE plpgsql AS $$
         BEGIN
            IF current_setting('inplace.importing', true) IS DISTINCT FROM 'on' THEN
               INSERT INTO inplace.nc_interaction_queue (owner, email)
               SELECT s.created_by, NEW.email FROM storage.shares s WHERE s.id = NEW.share_id;
            END IF;
            RETURN NULL;
         END $$;
         CREATE TRIGGER nc_queue_mail_interaction AFTER INSERT ON inplace.nc_mail_shares
            FOR EACH ROW EXECUTE FUNCTION inplace.nc_queue_mail_interaction();",
    ),
    (
        26,
        // The name a client gave a calendar object or card, where upstream
        // files it under its UID (src/inplace/dav/names.rs). `collection`
        // is the calendar or address book; a row outliving its object only
        // sends requests by that name to a missing object.
        "CREATE TABLE inplace.nc_dav_names (
            collection UUID NOT NULL,
            name       TEXT NOT NULL,
            upstream   TEXT NOT NULL,
            PRIMARY KEY (collection, name),
            UNIQUE (collection, upstream)
         );",
    ),
    (
        27,
        // The instance's federation key pair (src/inplace/federation/keys.rs):
        // one row, the private half sealed like TOTP secrets.
        "CREATE TABLE inplace.nc_federation_key (
            one         BOOLEAN PRIMARY KEY DEFAULT true CHECK (one),
            public_key  TEXT NOT NULL,
            nonce       BYTEA NOT NULL,
            private_key BYTEA NOT NULL,
            key_id      TEXT NOT NULL
         );",
    ),
    (
        28,
        // Shares other servers made with an account here
        // (src/inplace/federation/incoming.rs), Nextcloud's `share_external`.
        // `endpoint` is the sender's OCM endpoint from its discovery, where
        // accept/decline notifications go; `secret` is the shared secret, the
        // credential for the sender's public WebDAV.
        "CREATE TABLE inplace.nc_remote_shares (
            id            BIGSERIAL PRIMARY KEY,
            user_id       UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
            remote        TEXT NOT NULL,
            endpoint      TEXT NOT NULL,
            remote_id     TEXT NOT NULL,
            secret        TEXT NOT NULL,
            name          TEXT NOT NULL,
            owner         TEXT NOT NULL,
            owner_name    TEXT NOT NULL,
            sender        TEXT NOT NULL,
            sender_name   TEXT NOT NULL,
            resource_type TEXT NOT NULL,
            mountpoint    TEXT,
            accepted      BOOLEAN NOT NULL DEFAULT false,
            file_id       BIGINT,
            mimetype      TEXT,
            permissions   INTEGER,
            mtime         BIGINT,
            item_type     TEXT,
            item_size     BIGINT,
            created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
            UNIQUE (remote, remote_id, user_id)
         );
         CREATE INDEX nc_remote_shares_user ON inplace.nc_remote_shares (user_id, accepted);",
    ),
    (
        29,
        // nc_federated_shares: shares made here with an account on another
        // server (src/inplace/federation/outgoing.rs). Each is a link (its
        // token is the shared secret) plus whom it went to and where that
        // server's OCM endpoint is; gone with the link.
        "CREATE TABLE inplace.nc_federated_shares (
            share_id   UUID PRIMARY KEY REFERENCES storage.shares (id) ON DELETE CASCADE,
            share_with TEXT NOT NULL,
            endpoint   TEXT NOT NULL,
            accepted   BOOLEAN NOT NULL DEFAULT false,
            created_at TIMESTAMPTZ NOT NULL DEFAULT now()
         );",
    ),
    (
        30,
        // Resharing federated shares (src/inplace/federation/reshare.rs).
        // A share another server asked for on behalf of its user is a
        // federated share of ours whose `shared_by` is that user's cloud
        // id and whose `remote_id` is that server's number for it.
        // nc_federated_reshares: a share a user here made of a share
        // received from elsewhere; the owner's server holds the share
        // (`provider_id`, `token`), this row lets the user list and take
        // it back, and goes with the received share.
        "ALTER TABLE inplace.nc_federated_shares
             ADD COLUMN shared_by TEXT,
             ADD COLUMN remote_id TEXT;
         CREATE TABLE inplace.nc_federated_reshares (
            id              UUID PRIMARY KEY,
            user_id         UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
            remote_share_id BIGINT NOT NULL
                REFERENCES inplace.nc_remote_shares (id) ON DELETE CASCADE,
            share_with      TEXT NOT NULL,
            token           TEXT NOT NULL,
            provider_id     TEXT NOT NULL,
            permissions     INTEGER NOT NULL,
            created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
            UNIQUE (remote_share_id, share_with)
         );
         CREATE INDEX nc_federated_reshares_user ON inplace.nc_federated_reshares (user_id);",
    ),
    (
        31,
        // nc_remote_favorites: favorites inside a federated mount
        // (src/inplace/federation/mount_props.rs). They stay at the
        // recipient's server, as on Nextcloud, keyed by the path inside the
        // share; gone with the share.
        "CREATE TABLE inplace.nc_remote_favorites (
            user_id         UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
            remote_share_id BIGINT NOT NULL
                REFERENCES inplace.nc_remote_shares (id) ON DELETE CASCADE,
            path            TEXT NOT NULL,
            PRIMARY KEY (user_id, remote_share_id, path)
         );",
    ),
    (
        32,
        // nc_share_ids: the number Nextcloud's clients know a share by
        // (src/inplace/share_numbers.rs). Shares here are UUIDs of several
        // tables (links, grants, mail and federated shares); Nextcloud's
        // clients parse a share id as a number. Handed out on first sight,
        // never reused. By default, so the importer may keep a share's
        // Nextcloud number when it is free.
        "CREATE TABLE inplace.nc_share_ids (
            id       BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
            share_id UUID NOT NULL UNIQUE
         );",
    ),
    (
        33,
        // nc_appconfig: Nextcloud's app config, the settings an
        // administrator changes, by Nextcloud's own app ids and keys
        // (src/inplace/app_config.rs). Strings, as in `oc_appconfig`.
        "CREATE TABLE inplace.nc_appconfig (
            appid       TEXT NOT NULL,
            configkey   TEXT NOT NULL,
            configvalue TEXT NOT NULL,
            PRIMARY KEY (appid, configkey)
         );",
    ),
    (
        34,
        // nc_share_attributes: a share's attributes as Nextcloud keeps them
        // (`oc_share.attributes`), for user and group shares and links
        // (src/inplace/share_attributes.rs): `permissions`/`download`
        // false makes a share view-only. `hide_download`: set on a reshare
        // of something view-only, which Nextcloud marks so. A share id is
        // a grant's or a link's, so the rows go with either by trigger.
        // nc_view_only: whether `who` reaches the item (or a folder above
        // it) through a grant someone else made view-only; the same reach
        // as `nc_reshare_roles` (step 208).
        "CREATE TABLE inplace.nc_share_attributes (
             share_id      UUID PRIMARY KEY,
             attributes    JSONB NOT NULL,
             hide_download BOOLEAN NOT NULL DEFAULT false
         );
         CREATE FUNCTION inplace.nc_share_attributes_gone() RETURNS trigger AS $$
         BEGIN
             DELETE FROM inplace.nc_share_attributes WHERE share_id = OLD.id;
             RETURN OLD;
         END $$ LANGUAGE plpgsql;
         CREATE TRIGGER nc_share_attributes_gone AFTER DELETE ON storage.role_grants
             FOR EACH ROW EXECUTE FUNCTION inplace.nc_share_attributes_gone();
         CREATE TRIGGER nc_share_attributes_gone AFTER DELETE ON storage.shares
             FOR EACH ROW EXECUTE FUNCTION inplace.nc_share_attributes_gone();
         CREATE FUNCTION inplace.nc_view_only(who UUID, kind TEXT, item UUID)
         RETURNS BOOLEAN AS $$
             WITH RECURSIVE groups(id) AS (
                 SELECT group_id FROM auth.subject_group_members WHERE member_user_id = who
                 UNION
                 SELECT m.group_id FROM auth.subject_group_members m
                   JOIN groups ON m.member_group_id = groups.id
             ),
             above(id, parent_id) AS (
                 SELECT f.id, f.parent_id FROM storage.folders f
                  WHERE f.id = CASE WHEN kind = 'folder' THEN item
                                    ELSE (SELECT folder_id FROM storage.files WHERE id = item) END
                 UNION
                 SELECT f.id, f.parent_id FROM storage.folders f JOIN above ON f.id = above.parent_id
             )
             SELECT EXISTS (
                 SELECT 1 FROM storage.role_grants g
                   JOIN inplace.nc_share_attributes a ON a.share_id = g.id
                  WHERE ((g.subject_type::text = 'user' AND g.subject_id = who)
                      OR (g.subject_type::text = 'group' AND g.subject_id IN (SELECT id FROM groups)))
                    AND ((g.resource_type::text = kind AND g.resource_id = item)
                      OR (g.resource_type::text = 'folder' AND g.resource_id IN (SELECT id FROM above)))
                    AND (g.expires_at IS NULL OR g.expires_at > now())
                    AND g.granted_by <> who
                    AND a.attributes @> '[{\"scope\":\"permissions\",\"key\":\"download\",\"value\":false}]')
         $$ LANGUAGE sql STABLE;",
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
    (
        101,
        // What `enoiko nextcloud shares` has imported (src/inplace/import/
        // shares.rs), so a later run leaves it alone. A NULL group was
        // deleted in Enoiko and does not come back.
        // nc_share_targets: where a recipient has a shared item in their own
        // Nextcloud tree (`/Documents (2)`); NULL when they removed it from
        // there. No row: nothing is known, the item goes where a new share
        // would. The step that resolves these places in the tree creates the
        // same table; whichever runs first does.
        "CREATE TABLE inplace.nc_import_groups (
            gid      TEXT PRIMARY KEY,
            group_id UUID REFERENCES auth.subject_groups (id) ON DELETE SET NULL
         );
         CREATE TABLE inplace.nc_import_shared (
            kind         TEXT NOT NULL CHECK (kind IN ('member', 'share', 'dav')),
            nc_id        TEXT NOT NULL,
            owner_id     UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
            recipient_id UUID REFERENCES auth.users (id) ON DELETE CASCADE,
            PRIMARY KEY (kind, nc_id)
         );
         CREATE TABLE IF NOT EXISTS inplace.nc_share_targets (
            recipient_id  UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
            resource_type TEXT NOT NULL CHECK (resource_type IN ('file', 'folder')),
            resource_id   UUID NOT NULL,
            target        TEXT,
            updated_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
            PRIMARY KEY (recipient_id, resource_type, resource_id)
         );
         CREATE INDEX nc_import_shared_owner ON inplace.nc_import_shared (owner_id);
         CREATE INDEX nc_import_shared_recipient ON inplace.nc_import_shared (recipient_id);",
    ),
    (
        102,
        // Nextcloud's ETag of an imported file, sent as long as the one
        // Enoiko computes is still `own_etag` (src/inplace/nc_etags.rs).
        "CREATE TABLE inplace.nc_file_etags (
            file_id  UUID PRIMARY KEY REFERENCES storage.files (id) ON DELETE CASCADE,
            own_etag TEXT NOT NULL,
            nc_etag  TEXT NOT NULL
         );",
    ),
    (
        103,
        // Which tag each of Nextcloud's became (src/inplace/import/tags.rs).
        // NULL: deleted in Enoiko, and it does not come back.
        "CREATE TABLE inplace.nc_import_tags (
            nc_id  BIGINT PRIMARY KEY,
            tag_id BIGINT REFERENCES inplace.nc_systemtags (id) ON DELETE SET NULL
         );",
    ),
    (
        104,
        // nc_reminders: when an account wants to be reminded of a file
        // (src/inplace/reminders.rs). The row goes once the reminder is out.
        // nc_notification_ids: Nextcloud numbers notifications, Enoiko's
        // have UUIDs (src/inplace/notifications.rs).
        "ALTER TABLE inplace.nc_import_shared
            DROP CONSTRAINT nc_import_shared_kind_check,
            ADD CONSTRAINT nc_import_shared_kind_check
                CHECK (kind IN ('member', 'share', 'dav', 'reminder'));
         CREATE TABLE inplace.nc_reminders (
            id         BIGSERIAL PRIMARY KEY,
            user_id    UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
            nc_id      BIGINT NOT NULL,
            file_id    UUID REFERENCES storage.files (id) ON DELETE CASCADE,
            folder_id  UUID REFERENCES storage.folders (id) ON DELETE CASCADE,
            due_at     TIMESTAMPTZ NOT NULL,
            UNIQUE (user_id, nc_id),
            CHECK ((file_id IS NULL) <> (folder_id IS NULL))
         );
         CREATE INDEX nc_reminders_due ON inplace.nc_reminders (due_at);
         CREATE INDEX nc_reminders_file ON inplace.nc_reminders (file_id);
         CREATE INDEX nc_reminders_folder ON inplace.nc_reminders (folder_id);
         CREATE TABLE inplace.nc_notification_ids (
            id              BIGSERIAL PRIMARY KEY,
            notification_id UUID NOT NULL UNIQUE
                            REFERENCES notif.notifications (id) ON DELETE CASCADE
         );",
    ),
    (
        105,
        // Subscribed web calendars (src/inplace/subscriptions.rs). The events
        // are in an Enoiko calendar of their own; this is what makes it a
        // subscription. NULL strip_*: not said, which Nextcloud takes as yes.
        // nc_subscription_objects: what the last refresh stored, so the next
        // one touches only what changed.
        // nc_calendars.components: what a client created the calendar for,
        // `VEVENT,VTODO`; NULL: not said.
        "ALTER TABLE inplace.nc_calendars ADD COLUMN components TEXT;
         CREATE TABLE inplace.nc_subscriptions (
            calendar_id       UUID PRIMARY KEY
                              REFERENCES caldav.calendars (id) ON DELETE CASCADE,
            source            TEXT NOT NULL,
            refresh_rate      TEXT,
            calendar_order    INT NOT NULL DEFAULT 0,
            strip_todos       BOOLEAN,
            strip_alarms      BOOLEAN,
            strip_attachments BOOLEAN,
            modified_at       TIMESTAMPTZ NOT NULL DEFAULT now(),
            next_refresh_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
            last_error        TEXT
         );
         CREATE INDEX nc_subscriptions_next ON inplace.nc_subscriptions (next_refresh_at);
         CREATE TABLE inplace.nc_subscription_objects (
            calendar_id UUID NOT NULL
                        REFERENCES inplace.nc_subscriptions (calendar_id) ON DELETE CASCADE,
            uid         TEXT NOT NULL,
            hash        TEXT NOT NULL,
            PRIMARY KEY (calendar_id, uid)
         );",
    ),
    (
        106,
        // Which album each of Nextcloud's became (src/inplace/import/
        // albums.rs). No foreign key on album_id: the albums table is made by
        // a later step, and the id of a deleted album is never used again.
        "ALTER TABLE inplace.nc_import_shared
            DROP CONSTRAINT nc_import_shared_kind_check,
            ADD CONSTRAINT nc_import_shared_kind_check
                CHECK (kind IN ('member', 'share', 'dav', 'reminder', 'photo'));
         CREATE TABLE inplace.nc_import_albums (
            nc_album BIGINT PRIMARY KEY,
            album_id BIGINT NOT NULL,
            user_id  UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE
         );",
    ),
    (
        107,
        // Whom an album is shared with (src/inplace/import/shares.rs).
        "ALTER TABLE inplace.nc_import_shared
            DROP CONSTRAINT nc_import_shared_kind_check,
            ADD CONSTRAINT nc_import_shared_kind_check
                CHECK (kind IN ('member', 'share', 'dav', 'reminder', 'photo', 'album'));",
    ),
    (
        108,
        // Entries carried over from Nextcloud name accounts and groups that
        // are not here (yet, or any more), and mail addresses.
        "ALTER TABLE inplace.nc_activity
            ADD COLUMN actor_name TEXT,
            ADD COLUMN subject_name TEXT;",
    ),
    (
        109,
        // nc_calendar_recipients: what a recipient made of a calendar shared
        // with them: their own name and colour for it, or that they no longer
        // want it (src/inplace/dav/uris.rs).
        "CREATE TABLE inplace.nc_calendar_recipients (
            calendar_id UUID NOT NULL REFERENCES caldav.calendars (id) ON DELETE CASCADE,
            user_id     UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
            name        TEXT,
            color       TEXT,
            left_at     TIMESTAMPTZ,
            PRIMARY KEY (calendar_id, user_id)
         );
         CREATE INDEX nc_calendar_recipients_user ON inplace.nc_calendar_recipients (user_id);
         ALTER TABLE inplace.nc_import_shared
            DROP CONSTRAINT nc_import_shared_kind_check,
            ADD CONSTRAINT nc_import_shared_kind_check
                CHECK (kind IN ('member', 'share', 'dav', 'reminder', 'photo', 'album',
                                'own_name')),
            ADD COLUMN item_owner_id UUID REFERENCES auth.users (id) ON DELETE CASCADE;
         CREATE INDEX nc_import_shared_item_owner
             ON inplace.nc_import_shared (item_owner_id);",
    ),
    (
        110,
        // What a single sign-on is checked against (src/inplace/sso.rs), as
        // of the importer's last run. nc_accounts: everybody Nextcloud has;
        // local: with an entry in its own user table.
        // nc_oidc_providers: how each provider's tokens name an account.
        "CREATE TABLE inplace.nc_accounts (
            nc_uid TEXT PRIMARY KEY,
            local  BOOLEAN NOT NULL
         );
         CREATE TABLE inplace.nc_oidc_providers (
            id             BIGINT PRIMARY KEY,
            issuer         TEXT NOT NULL,
            client_id      TEXT NOT NULL,
            uid_claim      TEXT NOT NULL,
            unique_uid     BOOLEAN NOT NULL,
            local_accounts BOOLEAN NOT NULL
         );",
    ),
    (
        111,
        // Rules for tags the importer brought (by Nextcloud's id), so that it
        // does not bring one again that was changed or deleted since.
        "CREATE TABLE inplace.nc_import_flow_rules (
            nc_id   BIGINT PRIMARY KEY,
            -- Whose rule; NULL: everyone's.
            user_id UUID REFERENCES auth.users (id) ON DELETE CASCADE
         );",
    ),
    (
        112,
        // nc_calendar_settings: what an account set for itself on a calendar
        // it sees, its own or one shared with it, where that is not the
        // default (src/inplace/dav/calendar_settings.rs). NULL: not set.
        // 'lock': a file lock the shares step brought.
        "CREATE TABLE inplace.nc_calendar_settings (
            calendar_id UUID NOT NULL REFERENCES caldav.calendars (id) ON DELETE CASCADE,
            user_id     UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
            enabled     BOOLEAN NOT NULL DEFAULT TRUE,
            position    INT,
            transparent BOOLEAN,
            timezone    TEXT,
            PRIMARY KEY (calendar_id, user_id)
         );
         CREATE INDEX nc_calendar_settings_user ON inplace.nc_calendar_settings (user_id);
         ALTER TABLE inplace.nc_import_shared
            DROP CONSTRAINT nc_import_shared_kind_check,
            ADD CONSTRAINT nc_import_shared_kind_check
                CHECK (kind IN ('member', 'share', 'dav', 'reminder', 'photo', 'album',
                                'own_name', 'lock'));",
    ),
    (
        113,
        // The language chosen in Nextcloud, with the regional form
        // `auth.users.preferred_locale` cannot hold (src/inplace/language.rs).
        "CREATE TABLE inplace.nc_languages (
            user_id UUID PRIMARY KEY REFERENCES auth.users (id) ON DELETE CASCADE,
            code    TEXT NOT NULL
         );",
    ),
    (
        114,
        // The number Nextcloud gave a share with another server, which is
        // how that server names it (src/inplace/federation/outgoing.rs). One
        // made here goes by its own id.
        "ALTER TABLE inplace.nc_federated_shares ADD COLUMN provider_id TEXT UNIQUE;",
    ),
    (
        115,
        // The same for a share a user here passed on: the number by which the
        // owner's server names it (src/inplace/federation/reshare.rs).
        "ALTER TABLE inplace.nc_federated_reshares ADD COLUMN sender_id TEXT UNIQUE;",
    ),
    (
        116,
        // 'favorite': one on a file somebody shared with the account.
        "ALTER TABLE inplace.nc_import_shared
            DROP CONSTRAINT nc_import_shared_kind_check,
            ADD CONSTRAINT nc_import_shared_kind_check
                CHECK (kind IN ('member', 'share', 'dav', 'reminder', 'photo', 'album',
                                'own_name', 'lock', 'favorite'));",
    ),
    (
        117,
        // settings_taken: the administrator's sharing settings came over
        // (src/inplace/import/admin_settings.rs). A setting that is not in
        // nc_appconfig may as well have been reset in Enoiko.
        "ALTER TABLE inplace.nc_instance
            ADD COLUMN settings_taken BOOLEAN NOT NULL DEFAULT FALSE;",
    ),
    // 200-299: the photo catalogue (src/inplace/photos/).
    (
        200,
        // photo_index: one row, which models the index is for and how far
        // the existing library is queued (NULL: all of it).
        // photo_queue: files to look at. Filled by the trigger, so every way
        // a photo can arrive counts, and only while the catalogue is on.
        // photo_content: what is known per content. No embedding: it cannot
        // be analysed. Rows without a file are swept daily.
        // photo_auto_tags: which tag was set for which content, so one that
        // someone took off is not set again.
        "CREATE TABLE inplace.photo_index (
            only_row       BOOLEAN PRIMARY KEY DEFAULT true CHECK (only_row),
            enabled        BOOLEAN NOT NULL,
            clip_model     TEXT NOT NULL,
            face_model     TEXT,
            backfill_after UUID
         );
         CREATE TABLE inplace.photo_queue (
            file_id    UUID PRIMARY KEY REFERENCES storage.files (id) ON DELETE CASCADE,
            backfill   BOOLEAN NOT NULL DEFAULT false,
            attempts   INT NOT NULL DEFAULT 0,
            not_before TIMESTAMPTZ NOT NULL DEFAULT now()
         );
         CREATE INDEX photo_queue_due ON inplace.photo_queue (backfill, not_before);
         CREATE TABLE inplace.photo_content (
            blob_hash   VARCHAR(64) PRIMARY KEY,
            clip_model  TEXT NOT NULL,
            face_model  TEXT,
            embedding   BYTEA,
            face_count  INT NOT NULL DEFAULT 0,
            error       TEXT,
            analyzed_at TIMESTAMPTZ NOT NULL DEFAULT now()
         );
         CREATE TABLE inplace.photo_sentences (
            text_model TEXT NOT NULL,
            sentence   TEXT NOT NULL,
            embedding  REAL[] NOT NULL,
            PRIMARY KEY (text_model, sentence)
         );
         CREATE TABLE inplace.photo_auto_tags (
            file_id   UUID NOT NULL REFERENCES storage.files (id) ON DELETE CASCADE,
            tag_id    BIGINT NOT NULL REFERENCES inplace.nc_systemtags (id) ON DELETE CASCADE,
            blob_hash VARCHAR(64) NOT NULL,
            PRIMARY KEY (file_id, tag_id)
         );
         CREATE INDEX photo_auto_tags_tag ON inplace.photo_auto_tags (tag_id);
         CREATE TABLE inplace.photo_people_due (
            user_id UUID PRIMARY KEY REFERENCES auth.users (id) ON DELETE CASCADE
         );

         CREATE FUNCTION inplace.photo_enqueue() RETURNS trigger AS $$
         BEGIN
             IF EXISTS (SELECT 1 FROM inplace.photo_index WHERE enabled) THEN
                 INSERT INTO inplace.photo_queue (file_id) VALUES (NEW.id)
                 ON CONFLICT (file_id) DO UPDATE
                     SET backfill = false, attempts = 0, not_before = now();
             END IF;
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;

         -- The all-zeros hash is upstream's placeholder for content that
         -- has not landed yet; the update that brings it fires again.
         CREATE TRIGGER inplace_photo_enqueue
             AFTER INSERT OR UPDATE OF blob_hash ON storage.files
             FOR EACH ROW
             WHEN (NEW.mime_type LIKE 'image/%'
                   AND NEW.blob_hash <> '0000000000000000000000000000000000000000000000000000000000000000')
             EXECUTE FUNCTION inplace.photo_enqueue();",
    ),
    (
        201,
        // Nextcloud Photos albums (src/inplace/dav/photos.rs). An album
        // only points to files; what of it the owner may see is decided
        // when it is read.
        "CREATE TABLE inplace.nc_albums (
            id         BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            user_id    UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
            name       TEXT NOT NULL,
            location   TEXT NOT NULL DEFAULT '',
            created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
            UNIQUE (user_id, name)
         );
         CREATE TABLE inplace.nc_album_files (
            album_id BIGINT NOT NULL REFERENCES inplace.nc_albums (id) ON DELETE CASCADE,
            file_id  UUID NOT NULL REFERENCES storage.files (id) ON DELETE CASCADE,
            added_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
            PRIMARY KEY (album_id, file_id)
         );
         CREATE INDEX nc_album_files_file ON inplace.nc_album_files (file_id);",
    ),
    (
        202,
        // Shared albums. A collaborator is an account, a group or a public
        // link. `added_by` NULL: the album's owner added the photo.
        "CREATE TABLE inplace.nc_album_collaborators (
            id         BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            album_id   BIGINT NOT NULL REFERENCES inplace.nc_albums (id) ON DELETE CASCADE,
            user_id    UUID REFERENCES auth.users (id) ON DELETE CASCADE,
            group_id   UUID REFERENCES auth.subject_groups (id) ON DELETE CASCADE,
            link_token TEXT UNIQUE,
            CHECK (num_nonnulls(user_id, group_id, link_token) = 1),
            UNIQUE (album_id, user_id),
            UNIQUE (album_id, group_id)
         );
         CREATE INDEX nc_album_collaborators_user
             ON inplace.nc_album_collaborators (user_id) WHERE user_id IS NOT NULL;
         CREATE INDEX nc_album_collaborators_group
             ON inplace.nc_album_collaborators (group_id) WHERE group_id IS NOT NULL;
         ALTER TABLE inplace.nc_album_files
             ADD COLUMN added_by UUID REFERENCES auth.users (id) ON DELETE CASCADE;",
    ),
    (
        203,
        // Rules that tag files on their own (src/inplace/flow/, decision
        // nc-flow.md): Nextcloud's files_automatedtagging. The triggers
        // note what was written, in the same transaction; the engine
        // matches the rules a moment later. Without a rule they note
        // nothing. A folder counts when it is made, renamed or moved, and
        // when something directly inside it changes. `inplace.request` is
        // set on the connection only while a rule asks about the request.
        "CREATE TABLE inplace.nc_flow_rules (
            id      BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
            -- Whose changes it is for; NULL: everyone's.
            user_id UUID REFERENCES auth.users (id) ON DELETE CASCADE,
            name    TEXT NOT NULL DEFAULT '',
            -- [{\"class\": …, \"operator\": …, \"value\": …}], as Nextcloud.
            checks  JSONB NOT NULL,
            tags    BIGINT[] NOT NULL,
            events  JSONB NOT NULL DEFAULT '[]'
         );
         CREATE INDEX nc_flow_rules_user ON inplace.nc_flow_rules (user_id)
             WHERE user_id IS NOT NULL;
         CREATE TABLE inplace.nc_flow_queue (
            id          BIGSERIAL PRIMARY KEY,
            object_kind TEXT NOT NULL CHECK (object_kind IN ('file', 'folder')),
            object_id   UUID NOT NULL,
            actor       UUID,
            name        TEXT NOT NULL,
            mime        TEXT NOT NULL,
            size        BIGINT,
            request     TEXT,
            at          TIMESTAMPTZ NOT NULL DEFAULT now()
         );

         CREATE FUNCTION inplace.nc_flow_off() RETURNS boolean AS $$
             SELECT inplace.nc_activity_off()
                 OR NOT EXISTS (SELECT 1 FROM inplace.nc_flow_rules)
         $$ LANGUAGE sql STABLE;

         CREATE FUNCTION inplace.nc_flow_folders(ids UUID[], actors UUID[]) RETURNS void AS $$
             INSERT INTO inplace.nc_flow_queue
                 (object_kind, object_id, actor, name, mime, request)
             SELECT 'folder', f.id, i.actor, f.name, 'httpd/unix-directory',
                    current_setting('inplace.request', true)
               FROM (SELECT DISTINCT * FROM unnest(ids, actors) AS u (id, actor)) i
               JOIN storage.folders f ON f.id = i.id
              WHERE NOT f.is_trashed AND f.parent_id IS NOT NULL
         $$ LANGUAGE sql;

         CREATE FUNCTION inplace.nc_flow_files_ins() RETURNS trigger AS $$
         BEGIN
             IF inplace.nc_flow_off() THEN RETURN NULL; END IF;
             INSERT INTO inplace.nc_flow_queue
                 (object_kind, object_id, actor, name, mime, size, request)
             SELECT 'file', id, created_by, name, mime_type, size,
                    current_setting('inplace.request', true)
               FROM new_rows
              WHERE NOT is_trashed AND blob_hash <> repeat('0', 64);
             PERFORM inplace.nc_flow_folders(array_agg(folder_id), array_agg(created_by))
                FROM new_rows WHERE NOT is_trashed AND blob_hash <> repeat('0', 64);
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;

         CREATE FUNCTION inplace.nc_flow_files_upd() RETURNS trigger AS $$
         BEGIN
             IF inplace.nc_flow_off() THEN RETURN NULL; END IF;
             INSERT INTO inplace.nc_flow_queue
                 (object_kind, object_id, actor, name, mime, size, request)
             SELECT 'file', n.id,
                    CASE WHEN o.content_modified_at IS DISTINCT FROM n.content_modified_at
                         THEN n.content_modified_by ELSE n.updated_by END,
                    n.name, n.mime_type, n.size, current_setting('inplace.request', true)
               FROM old_rows o JOIN new_rows n USING (id)
              WHERE NOT o.is_trashed AND NOT n.is_trashed
                AND o.updated_at IS DISTINCT FROM n.updated_at
                AND n.blob_hash <> repeat('0', 64)
                AND (o.folder_id IS DISTINCT FROM n.folder_id OR o.name <> n.name
                     OR o.blob_hash <> n.blob_hash
                     OR o.content_modified_at IS DISTINCT FROM n.content_modified_at);
             PERFORM inplace.nc_flow_folders(array_agg(c.folder), array_agg(c.actor))
                FROM (
                  SELECT unnest(ARRAY[o.folder_id, n.folder_id]) AS folder,
                         CASE WHEN o.content_modified_at IS DISTINCT FROM n.content_modified_at
                              THEN n.content_modified_by ELSE n.updated_by END AS actor
                    FROM old_rows o JOIN new_rows n USING (id)
                   WHERE o.updated_at IS DISTINCT FROM n.updated_at
                     AND n.blob_hash <> repeat('0', 64)
                     AND (o.folder_id IS DISTINCT FROM n.folder_id OR o.name <> n.name
                          OR o.is_trashed <> n.is_trashed OR o.blob_hash <> n.blob_hash
                          OR o.content_modified_at IS DISTINCT FROM n.content_modified_at)
                ) c;
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;

         CREATE FUNCTION inplace.nc_flow_folders_ins() RETURNS trigger AS $$
         BEGIN
             IF inplace.nc_flow_off() THEN RETURN NULL; END IF;
             PERFORM inplace.nc_flow_folders(array_agg(c.folder), array_agg(c.actor))
                FROM (SELECT unnest(ARRAY[id, parent_id]) AS folder, created_by AS actor
                        FROM new_rows WHERE NOT is_trashed) c;
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;

         CREATE FUNCTION inplace.nc_flow_folders_upd() RETURNS trigger AS $$
         BEGIN
             IF inplace.nc_flow_off() THEN RETURN NULL; END IF;
             PERFORM inplace.nc_flow_folders(array_agg(c.folder), array_agg(c.actor))
                FROM (
                  SELECT unnest(CASE WHEN o.is_trashed <> n.is_trashed
                                     THEN ARRAY[o.parent_id, n.parent_id]
                                     ELSE ARRAY[n.id, o.parent_id, n.parent_id] END) AS folder,
                         n.updated_by AS actor
                    FROM old_rows o JOIN new_rows n USING (id)
                   WHERE o.updated_at IS DISTINCT FROM n.updated_at
                     AND (o.parent_id IS DISTINCT FROM n.parent_id OR o.name <> n.name
                          OR o.is_trashed <> n.is_trashed)
                ) c;
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;

         CREATE TRIGGER inplace_nc_flow_ins AFTER INSERT ON storage.files
             REFERENCING NEW TABLE AS new_rows
             FOR EACH STATEMENT EXECUTE FUNCTION inplace.nc_flow_files_ins();
         CREATE TRIGGER inplace_nc_flow_upd AFTER UPDATE ON storage.files
             REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows
             FOR EACH STATEMENT EXECUTE FUNCTION inplace.nc_flow_files_upd();
         CREATE TRIGGER inplace_nc_flow_ins AFTER INSERT ON storage.folders
             REFERENCING NEW TABLE AS new_rows
             FOR EACH STATEMENT EXECUTE FUNCTION inplace.nc_flow_folders_ins();
         CREATE TRIGGER inplace_nc_flow_upd AFTER UPDATE ON storage.folders
             REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows
             FOR EACH STATEMENT EXECUTE FUNCTION inplace.nc_flow_folders_upd();",
    ),
    (
        204,
        // Rules that run a command (src/inplace/flow/script.rs, decision
        // nc-flow-scripts.md): Nextcloud's workflow_script. The queue now
        // says what happened, and who owns the item and where it is, while
        // there is such a rule. `nc_flow_runs` holds the commands that
        // are due.
        "ALTER TABLE inplace.nc_flow_rules ADD COLUMN command TEXT;
         ALTER TABLE inplace.nc_flow_rules ALTER COLUMN tags SET DEFAULT '{}';
         ALTER TABLE inplace.nc_flow_queue
             ADD COLUMN change   TEXT NOT NULL DEFAULT 'touched',
             ADD COLUMN owner    UUID,
             ADD COLUMN path     TEXT,
             ADD COLUMN old_path TEXT;
         CREATE TABLE inplace.nc_flow_runs (
            id          BIGSERIAL PRIMARY KEY,
            rule_id     BIGINT NOT NULL,
            command     TEXT NOT NULL,
            event       TEXT NOT NULL,
            object_kind TEXT NOT NULL,
            object_id   UUID NOT NULL,
            actor       UUID,
            owner       UUID,
            path        TEXT NOT NULL,
            old_path    TEXT,
            at          TIMESTAMPTZ NOT NULL DEFAULT now()
         );

         CREATE FUNCTION inplace.nc_flow_scripts() RETURNS boolean AS $$
             SELECT EXISTS (SELECT 1 FROM inplace.nc_flow_rules WHERE command IS NOT NULL)
         $$ LANGUAGE sql STABLE;

         -- Where an item of that name in that folder is, below its drive's
         -- root.
         CREATE FUNCTION inplace.nc_flow_path(folder UUID, drive UUID, name TEXT) RETURNS TEXT AS $$
             SELECT CASE WHEN r.dir = '' THEN name ELSE r.dir || '/' || name END
               FROM (SELECT inplace.nc_folder_rel(folder, d.root_folder_id) AS dir
                       FROM storage.drives d WHERE d.id = drive) r
         $$ LANGUAGE sql STABLE;

         CREATE OR REPLACE FUNCTION inplace.nc_flow_files_ins() RETURNS trigger AS $$
         DECLARE scripts BOOLEAN;
         BEGIN
             IF inplace.nc_flow_off() THEN RETURN NULL; END IF;
             scripts := inplace.nc_flow_scripts();
             INSERT INTO inplace.nc_flow_queue
                 (object_kind, object_id, actor, name, mime, size, request, change, owner, path)
             SELECT 'file', n.id, n.created_by, n.name, n.mime_type, n.size,
                    current_setting('inplace.request', true), 'created',
                    d.default_for_user,
                    CASE WHEN scripts THEN inplace.nc_flow_path(n.folder_id, n.drive_id, n.name) END
               FROM new_rows n LEFT JOIN storage.drives d ON d.id = n.drive_id
              WHERE NOT n.is_trashed AND n.blob_hash <> repeat('0', 64);
             PERFORM inplace.nc_flow_folders(array_agg(folder_id), array_agg(created_by))
                FROM new_rows WHERE NOT is_trashed AND blob_hash <> repeat('0', 64);
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;

         CREATE OR REPLACE FUNCTION inplace.nc_flow_files_upd() RETURNS trigger AS $$
         DECLARE scripts BOOLEAN;
         BEGIN
             IF inplace.nc_flow_off() THEN RETURN NULL; END IF;
             scripts := inplace.nc_flow_scripts();
             INSERT INTO inplace.nc_flow_queue
                 (object_kind, object_id, actor, name, mime, size, request,
                  change, owner, path, old_path)
             SELECT 'file', c.id, c.actor, c.name, c.mime_type, c.size,
                    current_setting('inplace.request', true), c.change, d.default_for_user,
                    CASE WHEN scripts THEN inplace.nc_flow_path(c.folder_id, c.drive_id, c.name) END,
                    CASE WHEN scripts AND c.change = 'renamed'
                         THEN inplace.nc_flow_path(c.old_folder, c.old_drive, c.old_name) END
               FROM (
                 SELECT n.id, n.name, n.mime_type, n.size, n.folder_id, n.drive_id,
                        o.name AS old_name, o.folder_id AS old_folder, o.drive_id AS old_drive,
                        CASE WHEN o.content_modified_at IS DISTINCT FROM n.content_modified_at
                             THEN n.content_modified_by ELSE n.updated_by END AS actor,
                        CASE
                          WHEN NOT o.is_trashed AND n.is_trashed
                               AND n.original_folder_id IS NOT NULL THEN 'deleted'
                          WHEN o.is_trashed OR n.is_trashed THEN NULL
                          WHEN o.blob_hash = repeat('0', 64) THEN 'created'
                          WHEN o.folder_id IS DISTINCT FROM n.folder_id
                               OR o.name <> n.name THEN 'renamed'
                          WHEN o.blob_hash <> n.blob_hash
                               OR o.content_modified_at IS DISTINCT FROM n.content_modified_at
                               THEN 'changed'
                        END AS change
                   FROM old_rows o JOIN new_rows n USING (id)
                  WHERE o.updated_at IS DISTINCT FROM n.updated_at
                    AND n.blob_hash <> repeat('0', 64)
               ) c LEFT JOIN storage.drives d ON d.id = c.drive_id
              WHERE c.change IS NOT NULL AND (scripts OR c.change <> 'deleted');
             PERFORM inplace.nc_flow_folders(array_agg(c.folder), array_agg(c.actor))
                FROM (
                  SELECT unnest(ARRAY[o.folder_id, n.folder_id]) AS folder,
                         CASE WHEN o.content_modified_at IS DISTINCT FROM n.content_modified_at
                              THEN n.content_modified_by ELSE n.updated_by END AS actor
                    FROM old_rows o JOIN new_rows n USING (id)
                   WHERE o.updated_at IS DISTINCT FROM n.updated_at
                     AND n.blob_hash <> repeat('0', 64)
                     AND (o.folder_id IS DISTINCT FROM n.folder_id OR o.name <> n.name
                          OR o.is_trashed <> n.is_trashed OR o.blob_hash <> n.blob_hash
                          OR o.content_modified_at IS DISTINCT FROM n.content_modified_at)
                ) c;
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;

         -- A folder starts a command only when it is deleted.
         CREATE FUNCTION inplace.nc_flow_folder_gone() RETURNS trigger AS $$
         BEGIN
             IF inplace.nc_flow_off() OR NOT inplace.nc_flow_scripts() THEN RETURN NULL; END IF;
             INSERT INTO inplace.nc_flow_queue
                 (object_kind, object_id, actor, name, mime, request, change, owner, path)
             SELECT 'folder', n.id, n.updated_by, n.name, 'httpd/unix-directory',
                    current_setting('inplace.request', true), 'deleted', d.default_for_user,
                    inplace.nc_flow_path(o.parent_id, o.drive_id, o.name)
               FROM old_rows o JOIN new_rows n USING (id)
               LEFT JOIN storage.drives d ON d.id = o.drive_id
              WHERE NOT o.is_trashed AND n.is_trashed AND n.original_parent_id IS NOT NULL;
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;
         CREATE TRIGGER inplace_nc_flow_gone AFTER UPDATE ON storage.folders
             REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows
             FOR EACH STATEMENT EXECUTE FUNCTION inplace.nc_flow_folder_gone();

         -- A file got tags, by hand or by a rule: once for all it got.
         CREATE FUNCTION inplace.nc_flow_tagged() RETURNS trigger AS $$
         BEGIN
             IF inplace.nc_flow_off() OR NOT inplace.nc_flow_scripts() THEN RETURN NULL; END IF;
             INSERT INTO inplace.nc_flow_queue
                 (object_kind, object_id, actor, name, mime, size, request, change, owner, path)
             SELECT 'file', f.id,
                    nullif(current_setting('inplace.actor', true), '')::uuid,
                    f.name, f.mime_type, f.size,
                    current_setting('inplace.request', true), 'tagged', d.default_for_user,
                    inplace.nc_flow_path(f.folder_id, f.drive_id, f.name)
               FROM (SELECT DISTINCT file_id FROM new_rows WHERE file_id IS NOT NULL) t
               JOIN storage.files f ON f.id = t.file_id
               LEFT JOIN storage.drives d ON d.id = f.drive_id
              WHERE NOT f.is_trashed;
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;
         CREATE TRIGGER inplace_nc_flow_tagged AFTER INSERT ON inplace.nc_systemtag_objects
             REFERENCING NEW TABLE AS new_rows
             FOR EACH STATEMENT EXECUTE FUNCTION inplace.nc_flow_tagged();",
    ),
    (
        205,
        // How large a photo is (src/inplace/photos/facts.rs, decision
        // nc-photo-facts.md), per content. `due_at` NULL: looked at; without
        // a size then, it has none that can be told.
        // And a date upstream takes over from videos that have none: zero in
        // an MP4 is 1904, which put them at the far end of the timeline.
        "CREATE TABLE inplace.nc_photo_sizes (
            source_hash VARCHAR(64) PRIMARY KEY,
            width       INT,
            height      INT,
            tries       SMALLINT NOT NULL DEFAULT 0,
            due_at      TIMESTAMPTZ DEFAULT now()
         );
         CREATE INDEX nc_photo_sizes_due ON inplace.nc_photo_sizes (due_at)
             WHERE due_at IS NOT NULL;
         INSERT INTO inplace.nc_photo_sizes (source_hash)
             SELECT DISTINCT blob_hash FROM storage.files
              WHERE mime_type IN ('image/jpeg', 'image/jpg', 'image/png', 'image/webp')
                AND blob_hash <> '0000000000000000000000000000000000000000000000000000000000000000';

         CREATE FUNCTION inplace.nc_photo_measure() RETURNS trigger AS $$
         BEGIN
             INSERT INTO inplace.nc_photo_sizes (source_hash) VALUES (NEW.blob_hash)
             ON CONFLICT (source_hash) DO NOTHING;
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;
         CREATE TRIGGER inplace_nc_photo_measure
             AFTER INSERT OR UPDATE OF blob_hash, mime_type ON storage.files
             FOR EACH ROW
             WHEN (NEW.mime_type IN ('image/jpeg', 'image/jpg', 'image/png', 'image/webp')
                   AND NEW.blob_hash <> '0000000000000000000000000000000000000000000000000000000000000000')
             EXECUTE FUNCTION inplace.nc_photo_measure();

         CREATE FUNCTION inplace.nc_no_date() RETURNS trigger AS $$
         BEGIN
             NEW.created_at := NULL;
             RETURN NEW;
         END;
         $$ LANGUAGE plpgsql;
         CREATE TRIGGER inplace_nc_no_date
             BEFORE INSERT OR UPDATE OF created_at ON storage.content_metadata
             FOR EACH ROW WHEN (NEW.created_at = '1904-01-01 00:00:00+00')
             EXECUTE FUNCTION inplace.nc_no_date();
         UPDATE storage.content_metadata SET created_at = NULL
          WHERE created_at = '1904-01-01 00:00:00+00';",
    ),
    // What someone says about themselves (`profile`): a row for each field
    // that is not as Nextcloud starts it, NULL where only the rest changed.
    (
        206,
        "CREATE TABLE inplace.nc_profile_fields (
             user_id    UUID NOT NULL REFERENCES auth.users(id) ON DELETE CASCADE,
             field      TEXT NOT NULL,
             value      TEXT,
             scope      TEXT,
             visibility TEXT,
             PRIMARY KEY (user_id, field)
         );",
    ),
    // A share by mail can go to several addresses at once.
    (
        207,
        "ALTER TABLE inplace.nc_mail_shares
             ADD COLUMN others TEXT[] NOT NULL DEFAULT '{}';",
    ),
    // Resharing (`reshare`). A row says that the recipient of the grant may
    // pass the item on. `nc_reshare_roles` are the roles `who` holds with
    // that right on an item or a folder above it, themselves or through a
    // group; one they gave a group of their own does not count. The role
    // `owner` has the right by itself.
    //
    // Who no longer has the item loses what they made of it, whichever way
    // that came: shares with people become the owner's, links end.
    (
        208,
        "CREATE TABLE inplace.nc_resharable (
             grant_id UUID PRIMARY KEY REFERENCES storage.role_grants(id) ON DELETE CASCADE
         );
         CREATE FUNCTION inplace.nc_reshare_roles(who UUID, kind TEXT, item UUID)
         RETURNS SETOF storage.grant_role AS $$
             WITH RECURSIVE groups(id) AS (
                 SELECT group_id FROM auth.subject_group_members WHERE member_user_id = who
                 UNION
                 SELECT m.group_id FROM auth.subject_group_members m
                   JOIN groups ON m.member_group_id = groups.id
             ),
             above(id, parent_id) AS (
                 SELECT f.id, f.parent_id FROM storage.folders f
                  WHERE f.id = CASE WHEN kind = 'folder' THEN item
                                    ELSE (SELECT folder_id FROM storage.files WHERE id = item) END
                 UNION
                 SELECT f.id, f.parent_id FROM storage.folders f JOIN above ON f.id = above.parent_id
             )
             SELECT g.role FROM storage.role_grants g
              WHERE ((g.subject_type::text = 'user' AND g.subject_id = who)
                  OR (g.subject_type::text = 'group' AND g.subject_id IN (SELECT id FROM groups)))
                AND ((g.resource_type::text = kind AND g.resource_id = item)
                  OR (g.resource_type::text = 'folder' AND g.resource_id IN (SELECT id FROM above)))
                AND (g.expires_at IS NULL OR g.expires_at > now())
                AND g.granted_by <> who
                AND (g.role = 'owner'
                  OR EXISTS (SELECT 1 FROM inplace.nc_resharable r WHERE r.grant_id = g.id))
         $$ LANGUAGE sql STABLE;
         CREATE FUNCTION inplace.nc_settle_reshares(who UUID) RETURNS VOID AS $$
         DECLARE
             s RECORD;
         BEGIN
             -- Links by their own row: the grant of one that takes uploads
             -- without showing anything is not on the folder (step 209).
             FOR s IN
                 SELECT l.id
                   FROM storage.shares l
                   LEFT JOIN storage.folders fo
                          ON l.item_type = 'folder' AND fo.id = l.item_id::uuid
                   LEFT JOIN storage.files fi
                          ON l.item_type = 'file' AND fi.id = l.item_id::uuid
                   JOIN storage.drives d ON d.id = COALESCE(fo.drive_id, fi.drive_id)
                  WHERE l.created_by = who
                    AND d.kind = 'personal' AND d.default_for_user <> who
                    AND NOT EXISTS (
                        SELECT 1 FROM inplace.nc_reshare_roles(
                            who, l.item_type, COALESCE(fo.id, fi.id)))
             LOOP
                 DELETE FROM storage.shares WHERE id = s.id;
             END LOOP;
             FOR s IN
                 SELECT g.id, d.default_for_user AS owner
                   FROM storage.role_grants g
                   LEFT JOIN storage.folders fo
                          ON g.resource_type::text = 'folder' AND fo.id = g.resource_id
                   LEFT JOIN storage.files fi
                          ON g.resource_type::text = 'file' AND fi.id = g.resource_id
                   JOIN storage.drives d ON d.id = COALESCE(fo.drive_id, fi.drive_id)
                  WHERE g.granted_by = who AND g.subject_type::text <> 'token'
                    AND d.kind = 'personal' AND d.default_for_user <> who
                    AND NOT EXISTS (
                        SELECT 1 FROM inplace.nc_reshare_roles(
                            who, g.resource_type::text, g.resource_id))
             LOOP
                 UPDATE storage.role_grants SET granted_by = s.owner WHERE id = s.id;
             END LOOP;
         END;
         $$ LANGUAGE plpgsql;
         CREATE FUNCTION inplace.nc_reshares_after_grant() RETURNS TRIGGER AS $$
         BEGIN
             IF OLD.subject_type::text = 'user' THEN
                 PERFORM inplace.nc_settle_reshares(OLD.subject_id);
             ELSE
                 PERFORM inplace.nc_settle_reshares(m.who) FROM (
                     WITH RECURSIVE inside(id) AS (
                         SELECT OLD.subject_id
                         UNION
                         SELECT m.member_group_id FROM auth.subject_group_members m
                           JOIN inside ON m.group_id = inside.id
                          WHERE m.member_group_id IS NOT NULL
                     )
                     SELECT DISTINCT m.member_user_id AS who
                       FROM auth.subject_group_members m JOIN inside ON m.group_id = inside.id
                      WHERE m.member_user_id IS NOT NULL
                 ) m;
             END IF;
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;
         CREATE TRIGGER inplace_nc_reshares_after_grant
             AFTER DELETE ON storage.role_grants
             FOR EACH ROW WHEN (OLD.subject_type::text IN ('user', 'group')
                                AND OLD.resource_type::text IN ('file', 'folder'))
             EXECUTE FUNCTION inplace.nc_reshares_after_grant();
         CREATE FUNCTION inplace.nc_reshares_after_member() RETURNS TRIGGER AS $$
         BEGIN
             PERFORM inplace.nc_settle_reshares(OLD.member_user_id);
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;
         CREATE TRIGGER inplace_nc_reshares_after_member
             AFTER DELETE ON auth.subject_group_members
             FOR EACH ROW WHEN (OLD.member_user_id IS NOT NULL)
             EXECUTE FUNCTION inplace.nc_reshares_after_member();",
    ),
    (
        // What a public link allows beyond reading (src/inplace/link_rights.rs);
        // no row is Nextcloud's default, 17. The visitor's grant stays a
        // viewer's. A link that only takes uploads must show nothing on any
        // way to the files, so its grant is moved off the folder, to the
        // link's own id, where there is nothing to read. `drop_in` ends the
        // link with the folder, as its grant no longer does.
        209,
        "CREATE TABLE inplace.nc_link_rights (
             share_id UUID PRIMARY KEY REFERENCES storage.shares(id) ON DELETE CASCADE,
             bits     INTEGER NOT NULL CHECK (bits BETWEEN 1 AND 31 AND bits & 5 <> 0),
             drop_in  UUID REFERENCES storage.folders(id) ON DELETE CASCADE,
             CHECK ((bits & 1 = 0) = (drop_in IS NOT NULL))
         );
         CREATE INDEX nc_link_rights_drop_in ON inplace.nc_link_rights (drop_in)
             WHERE drop_in IS NOT NULL;
         CREATE FUNCTION inplace.nc_set_link_rights(link UUID, want INTEGER) RETURNS VOID AS $$
         DECLARE
             item UUID;
         BEGIN
             SELECT s.item_id::uuid INTO STRICT item FROM storage.shares s WHERE s.id = link;
             INSERT INTO inplace.nc_link_rights (share_id, bits, drop_in)
             VALUES (link, want, CASE WHEN want & 1 = 0 THEN item END)
             ON CONFLICT (share_id) DO UPDATE
                SET bits = EXCLUDED.bits, drop_in = EXCLUDED.drop_in;
             UPDATE storage.role_grants
                SET resource_id = CASE WHEN want & 1 = 0 THEN link ELSE item END
              WHERE subject_type::text = 'token' AND subject_id = link
                AND resource_id IN (link, item);
         END;
         $$ LANGUAGE plpgsql;
         CREATE FUNCTION inplace.nc_link_after_rights() RETURNS TRIGGER AS $$
         BEGIN
             DELETE FROM storage.shares WHERE id = OLD.share_id;
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;
         CREATE TRIGGER inplace_nc_link_after_rights
             AFTER DELETE ON inplace.nc_link_rights
             FOR EACH ROW WHEN (OLD.drop_in IS NOT NULL)
             EXECUTE FUNCTION inplace.nc_link_after_rights();",
    ),
    (
        210,
        // The session an administrator impersonates from: ending the
        // impersonation leads back only while that one lasts. NULL: none.
        "ALTER TABLE inplace.nc_impersonations ADD COLUMN origin_family UUID;",
    ),
    (
        211,
        // The instance's own name, colours and pictures (theming.rs).
        "CREATE TABLE inplace.nc_theming (
             key   TEXT PRIMARY KEY,
             value TEXT NOT NULL
         );
         CREATE TABLE inplace.nc_theming_images (
             kind TEXT PRIMARY KEY CHECK (kind IN ('logo', 'background')),
             mime TEXT NOT NULL,
             data BYTEA NOT NULL
         );
         CREATE TABLE inplace.nc_theming_revision (
             one      BOOLEAN PRIMARY KEY CHECK (one),
             revision BIGINT NOT NULL
         );",
    ),
    // What a person's photo pages show (src/inplace/photos/library.rs).
    (
        212,
        "CREATE TABLE inplace.photo_archive (
             user_id     UUID NOT NULL REFERENCES auth.users(id) ON DELETE CASCADE,
             file_id     UUID NOT NULL REFERENCES storage.files(id) ON DELETE CASCADE,
             archived_at TIMESTAMPTZ NOT NULL DEFAULT now(),
             PRIMARY KEY (user_id, file_id)
         );
         CREATE INDEX ON inplace.photo_archive (file_id);
         CREATE TABLE inplace.photo_folders (
             user_id   UUID NOT NULL REFERENCES auth.users(id) ON DELETE CASCADE,
             folder_id UUID NOT NULL REFERENCES storage.folders(id) ON DELETE CASCADE,
             PRIMARY KEY (user_id, folder_id)
         );
         CREATE INDEX ON inplace.photo_folders (folder_id);",
    ),
    // The files changed last, newest first (recommendations.rs).
    (
        213,
        "CREATE INDEX inplace_files_newest ON storage.files (drive_id, content_modified_at DESC)
             WHERE NOT is_trashed;",
    ),
    // What a client said the checksum of its upload is, for the content it
    // was said of (src/inplace/dav/checksums.rs).
    (
        214,
        "CREATE TABLE inplace.nc_checksums (
             file_id   UUID PRIMARY KEY REFERENCES storage.files(id) ON DELETE CASCADE,
             blob_hash TEXT NOT NULL,
             checksum  TEXT NOT NULL
         );",
    ),
    // What a share with a person or group allows, in Nextcloud's bits,
    // where upstream's role says it only roughly
    // (src/inplace/grant_rights.rs). The bit for sharing on is `nc_resharable`.
    // Another role is another share: the bits go.
    (
        215,
        "CREATE TABLE inplace.nc_grant_rights (
             grant_id UUID PRIMARY KEY REFERENCES storage.role_grants(id) ON DELETE CASCADE,
             bits     INT NOT NULL CHECK (bits BETWEEN 1 AND 15 AND bits & 1 = 1)
         );
         CREATE FUNCTION inplace.nc_grant_rights_role() RETURNS TRIGGER AS $$
         BEGIN
             DELETE FROM inplace.nc_grant_rights WHERE grant_id = NEW.id;
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;
         CREATE TRIGGER inplace_nc_grant_rights_role
             AFTER UPDATE OF role ON storage.role_grants
             FOR EACH ROW WHEN (OLD.role IS DISTINCT FROM NEW.role)
             EXECUTE FUNCTION inplace.nc_grant_rights_role();
         CREATE FUNCTION inplace.nc_role_bits(role storage.grant_role) RETURNS INT AS $$
             SELECT CASE $1::text WHEN 'owner' THEN 15 WHEN 'editor' THEN 7
                                    WHEN 'contributor' THEN 5 ELSE 1 END
         $$ LANGUAGE sql IMMUTABLE;
         CREATE FUNCTION inplace.nc_grants_to(who UUID, kind TEXT, item UUID)
         RETURNS SETOF storage.role_grants AS $$
             WITH RECURSIVE groups(id) AS (
                 SELECT group_id FROM auth.subject_group_members WHERE member_user_id = who
                 UNION
                 SELECT m.group_id FROM auth.subject_group_members m
                   JOIN groups ON m.member_group_id = groups.id
             ),
             above(id, parent_id) AS (
                 SELECT f.id, f.parent_id FROM storage.folders f
                  WHERE f.id = CASE WHEN kind = 'folder' THEN item
                                    ELSE (SELECT folder_id FROM storage.files WHERE id = item) END
                 UNION
                 SELECT f.id, f.parent_id FROM storage.folders f JOIN above ON f.id = above.parent_id
             )
             SELECT g.* FROM storage.role_grants g
              WHERE ((g.subject_type::text = 'user' AND g.subject_id = who)
                  OR (g.subject_type::text = 'group' AND g.subject_id IN (SELECT id FROM groups)))
                AND ((g.resource_type::text = kind AND g.resource_id = item)
                  OR (g.resource_type::text = 'folder' AND g.resource_id IN (SELECT id FROM above)))
                AND (g.expires_at IS NULL OR g.expires_at > now())
         $$ LANGUAGE sql STABLE;
         CREATE FUNCTION inplace.nc_has_rights(who UUID, kind TEXT, item UUID)
         RETURNS BOOLEAN AS $$
             SELECT EXISTS (SELECT 1 FROM inplace.nc_grants_to(who, kind, item) g
                              JOIN inplace.nc_grant_rights n ON n.grant_id = g.id)
         $$ LANGUAGE sql STABLE;
         CREATE FUNCTION inplace.nc_reshare_rights(who UUID, kind TEXT, item UUID)
         RETURNS TABLE (role storage.grant_role, bits INT) AS $$
             SELECT g.role, COALESCE(n.bits, inplace.nc_role_bits(g.role))
               FROM inplace.nc_grants_to(who, kind, item) g
               LEFT JOIN inplace.nc_grant_rights n ON n.grant_id = g.id
              WHERE g.granted_by <> who
                AND (g.role = 'owner'
                  OR EXISTS (SELECT 1 FROM inplace.nc_resharable r WHERE r.grant_id = g.id))
         $$ LANGUAGE sql STABLE;
         CREATE OR REPLACE FUNCTION inplace.nc_reshare_roles(who UUID, kind TEXT, item UUID)
         RETURNS SETOF storage.grant_role AS $$
             SELECT role FROM inplace.nc_reshare_rights(who, kind, item)
         $$ LANGUAGE sql STABLE;",
    ),
    // What recipients of a shared calendar do not see (`event_privacy`): the
    // class of an object is that of its main entry. Then the public links
    // of calendars (`dav/public_calendars`).
    (
        216,
        "CREATE TABLE inplace.nc_event_class (
             calendar_id UUID NOT NULL REFERENCES caldav.calendars(id) ON DELETE CASCADE,
             ical_uid    TEXT NOT NULL,
             class       TEXT NOT NULL CHECK (class IN ('private', 'confidential')),
             PRIMARY KEY (calendar_id, ical_uid)
         );
         CREATE FUNCTION inplace.nc_class_of(ical TEXT) RETURNS TEXT AS $$
             SELECT CASE WHEN c IS NULL OR c = 'public' THEN NULL
                         WHEN c = 'confidential' THEN c ELSE 'private' END
               FROM (SELECT lower(substring(ical from E'(?in)^CLASS(?:;[^:\\r\\n]*)?:[ \\t]*([^ \\t\\r\\n]+)')) AS c) s
         $$ LANGUAGE sql IMMUTABLE;
         CREATE FUNCTION inplace.nc_classify(cal UUID, uid TEXT) RETURNS VOID AS $$
         DECLARE found TEXT;
         BEGIN
             SELECT inplace.nc_class_of(e.ical_data) INTO found FROM (
                 SELECT ical_data, recurrence_id FROM caldav.calendar_events
                  WHERE calendar_id = cal AND ical_uid = uid
                 UNION ALL
                 SELECT ical_data, recurrence_id FROM caldav.calendar_todos
                  WHERE calendar_id = cal AND ical_uid = uid) e
              ORDER BY e.recurrence_id NULLS FIRST LIMIT 1;
             IF found IS NULL THEN
                 DELETE FROM inplace.nc_event_class WHERE calendar_id = cal AND ical_uid = uid;
             ELSE
                 INSERT INTO inplace.nc_event_class (calendar_id, ical_uid, class)
                 VALUES (cal, uid, found)
                 ON CONFLICT (calendar_id, ical_uid) DO UPDATE SET class = EXCLUDED.class;
             END IF;
         END;
         $$ LANGUAGE plpgsql;
         CREATE FUNCTION inplace.nc_event_class_kept() RETURNS TRIGGER AS $$
         BEGIN
             IF TG_OP = 'DELETE' THEN
                 -- With its calendar everything goes; nothing is to be kept then.
                 IF EXISTS (SELECT 1 FROM caldav.calendars WHERE id = OLD.calendar_id) THEN
                     PERFORM inplace.nc_classify(OLD.calendar_id, OLD.ical_uid);
                 END IF;
             ELSE
                 PERFORM inplace.nc_classify(NEW.calendar_id, NEW.ical_uid);
             END IF;
             RETURN NULL;
         END;
         $$ LANGUAGE plpgsql;
         CREATE TRIGGER inplace_nc_event_class
             AFTER INSERT OR DELETE OR UPDATE OF ical_data, ical_uid, calendar_id
             ON caldav.calendar_events
             FOR EACH ROW EXECUTE FUNCTION inplace.nc_event_class_kept();
         CREATE TRIGGER inplace_nc_event_class
             AFTER INSERT OR DELETE OR UPDATE OF ical_data, ical_uid, calendar_id
             ON caldav.calendar_todos
             FOR EACH ROW EXECUTE FUNCTION inplace.nc_event_class_kept();
         INSERT INTO inplace.nc_event_class (calendar_id, ical_uid, class)
         SELECT * FROM (
             SELECT DISTINCT ON (calendar_id, ical_uid) calendar_id, ical_uid,
                    inplace.nc_class_of(ical_data) AS class
               FROM (SELECT calendar_id, ical_uid, ical_data, recurrence_id
                       FROM caldav.calendar_events
                     UNION ALL
                     SELECT calendar_id, ical_uid, ical_data, recurrence_id
                       FROM caldav.calendar_todos) e
              ORDER BY calendar_id, ical_uid, recurrence_id NULLS FIRST) c
          WHERE class IS NOT NULL;
         CREATE TABLE inplace.nc_public_calendars (
             calendar_id UUID PRIMARY KEY REFERENCES caldav.calendars(id) ON DELETE CASCADE,
             token       TEXT NOT NULL UNIQUE,
             created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
         );",
    ),
    (
        217,
        // The links in the mails of invitations, `scheduling::links`: whom a
        // token answers for. Without `expires_at` the event has no end.
        "CREATE TABLE inplace.nc_invitations (
             token        TEXT PRIMARY KEY,
             organizer_id UUID NOT NULL REFERENCES auth.users(id) ON DELETE CASCADE,
             ical_uid     TEXT NOT NULL,
             attendee     TEXT NOT NULL,
             occurrence   TEXT,
             expires_at   TIMESTAMPTZ
         );
         CREATE INDEX nc_invitations_event
             ON inplace.nc_invitations (organizer_id, ical_uid, attendee);",
    ),
    (
        218,
        // A file request: a link for uploads that asks everybody for a name
        // (`link_rights`).
        "ALTER TABLE inplace.nc_share_meta
             ADD COLUMN file_request BOOLEAN NOT NULL DEFAULT false;",
    ),
    (
        219,
        // Tags only some groups may assign. The groups are names, as
        // Nextcloud keeps them, and need not exist (yet). The function is the
        // one answer to who may assign a tag without being an administrator.
        "CREATE TABLE inplace.nc_systemtag_groups (
             tag_id     BIGINT NOT NULL REFERENCES inplace.nc_systemtags (id) ON DELETE CASCADE,
             group_name TEXT NOT NULL,
             PRIMARY KEY (tag_id, group_name)
         );
         CREATE FUNCTION inplace.nc_may_assign_tag(tag BIGINT, account UUID)
         RETURNS BOOLEAN LANGUAGE sql STABLE AS $$
             SELECT COALESCE((
                 SELECT t.user_visible AND (t.user_assignable OR EXISTS (
                            SELECT 1 FROM inplace.nc_systemtag_groups a
                              JOIN auth.subject_groups g ON g.name::text = a.group_name
                              JOIN auth.subject_group_members m ON m.group_id = g.id
                             WHERE a.tag_id = t.id AND m.member_user_id = account))
                   FROM inplace.nc_systemtags t WHERE t.id = tag), false)
         $$;
         -- Whether the importer has brought the groups of the tag, once.
         ALTER TABLE inplace.nc_import_tags
             ADD COLUMN groups_done BOOLEAN NOT NULL DEFAULT false;",
    ),
    (
        220,
        // What the owner tells the recipients of a share (`share_notes`).
        "CREATE TABLE inplace.nc_grant_notes (
             grant_id UUID PRIMARY KEY REFERENCES storage.role_grants(id) ON DELETE CASCADE,
             note     TEXT NOT NULL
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

/// Whether this process has seen the layer's tables. Upstream's own tests
/// run without them.
pub fn is_ready() -> bool {
    READY.initialized()
}

pub(in crate::inplace) async fn apply(pool: &PgPool) -> Result<(), sqlx::Error> {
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
