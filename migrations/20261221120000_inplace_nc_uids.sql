-- Nextcloud in-place layer (inplace/docs/progress/seams.md): the uid a
-- migrated Nextcloud account was created with, case preserved. Enoiko keeps
-- usernames lowercase; Nextcloud clients keep sending the uid as Nextcloud
-- spelled it and expect it back in hrefs and OCS. Written by the importer;
-- no row means the uid is the username. See src/inplace/nc_uid.rs.
CREATE SCHEMA IF NOT EXISTS inplace;

CREATE TABLE inplace.nc_uids (
    user_id    UUID PRIMARY KEY REFERENCES auth.users (id) ON DELETE CASCADE,
    nc_uid     TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Nextcloud's own login lookup is case-insensitive, so two uids that differ
-- only in case cannot both be live there either.
CREATE UNIQUE INDEX nc_uids_lower_uid ON inplace.nc_uids (LOWER(nc_uid));
