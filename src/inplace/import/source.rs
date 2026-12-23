//! Read access to a Nextcloud installation: its database, its
//! configuration and its files. Nothing here can write: the
//! database session is switched to read-only before the first query.

use std::path::{Path, PathBuf};
use std::str::FromStr;

use chrono::{DateTime, NaiveDateTime, Utc};
use futures::TryStreamExt;
use sqlx::any::{AnyConnectOptions, AnyPoolOptions, AnyRow};
use sqlx::{AnyPool, ConnectOptions, Row, ValueRef};
use tokio::io::AsyncReadExt;

use super::php_config::{self, Value};
use super::store::{S3Stores, Store};

/// Pictures of people and keys, nothing larger.
const MAX_APP_DATA: i64 = 20 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Dialect {
    MySql,
    Postgres,
    Sqlite,
}

pub struct Source {
    pool: AnyPool,
    dialect: Dialect,
    prefix: String,
    /// `None`: files are in the data directory.
    s3: Option<S3Stores>,
    pub data_dir: PathBuf,
    pub instance_id: String,
    /// `secret` of config.php: part of every stored app-password hash.
    pub secret: String,
    pub version: String,
    pub oidc: OidcOptions,
}

/// `user_oidc` of config.php.
pub struct OidcOptions {
    /// Single sign-on also opens accounts that have a password.
    pub local_accounts: bool,
    /// Somebody unknown gets an account.
    pub new_accounts: bool,
}

impl OidcOptions {
    /// What the options do was tried on the reference.
    fn read(conf: &Value) -> Self {
        let is = |key: &str, default: bool| match conf.get("user_oidc").and_then(|o| o.get(key)) {
            Some(Value::Bool(b)) => *b,
            Some(Value::Int(i)) => *i != 0,
            _ => default,
        };
        let auto = is("auto_provision", true);
        Self {
            local_accounts: !auto || is("soft_auto_provision", true),
            new_accounts: auto && !is("disable_account_creation", false),
        }
    }
}

/// Where to find things when they are not where config.php says — the
/// usual case, since the importer rarely runs inside Nextcloud's container.
pub struct Overrides {
    pub db_url: Option<String>,
    pub data_dir: Option<PathBuf>,
}

impl Source {
    pub async fn open(config_php: &Path, over: Overrides) -> Result<Self, String> {
        let text = std::fs::read_to_string(config_php)
            .map_err(|e| format!("cannot read {}: {e}", config_php.display()))?;
        let conf =
            php_config::parse(&text).map_err(|e| format!("{}: {e}", config_php.display()))?;
        let s3 = S3Stores::read(&conf, |k| std::env::var(k).ok())?;
        let need = |k: &str| {
            conf.str(k)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| format!("{}: no '{k}'", config_php.display()))
        };
        let version = need("version")?;
        let major: u32 = version
            .split('.')
            .next()
            .and_then(|m| m.parse().ok())
            .unwrap_or(0);
        if major < 28 {
            return Err(format!(
                "Nextcloud {version} is too old; update it to 28 or newer first (tested with 35)"
            ));
        }
        let data_dir = match over.data_dir {
            Some(d) => d,
            None => PathBuf::from(need("datadirectory")?),
        };
        if !data_dir.is_dir() && s3.is_none() {
            return Err(format!(
                "data directory {} does not exist here; name it with --data-dir",
                data_dir.display()
            ));
        }
        let url = match over.db_url {
            Some(u) => u,
            None => db_url(&conf, &data_dir)?,
        };
        let dialect = match url.split(':').next() {
            Some("mysql" | "mariadb") => Dialect::MySql,
            Some("postgres" | "postgresql") => Dialect::Postgres,
            Some("sqlite") => Dialect::Sqlite,
            _ => {
                return Err("the database URL must start with mysql:, postgres: or sqlite:".into());
            }
        };
        let prefix = conf.str("dbtableprefix").unwrap_or("oc_").to_owned();
        // The prefix is spliced into SQL.
        if !prefix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err("unsupported dbtableprefix".into());
        }

        sqlx::any::install_default_drivers();
        let opts = AnyConnectOptions::from_str(&url)
            .map_err(|_| "the Nextcloud database URL is not valid".to_string())?
            .disable_statement_logging();
        let read_only = match dialect {
            Dialect::MySql => "SET SESSION TRANSACTION READ ONLY",
            Dialect::Postgres => "SET default_transaction_read_only = on",
            Dialect::Sqlite => "PRAGMA query_only = ON",
        };
        let pool = AnyPoolOptions::new()
            .max_connections(4)
            .after_connect(move |conn, _| {
                Box::pin(async move {
                    sqlx::Executor::execute(conn, read_only).await?;
                    Ok(())
                })
            })
            .connect_with(opts)
            .await
            .map_err(|e| format!("cannot connect to the Nextcloud database: {e}"))?;
        let src = Self {
            pool,
            dialect,
            prefix,
            s3,
            data_dir,
            instance_id: need("instanceid")?,
            secret: need("secret")?,
            version,
            oidc: OidcOptions::read(&conf),
        };
        let in_s3 = "SELECT COUNT(*) AS n FROM {storages} WHERE id LIKE 'object::user:%'";
        if src.s3.is_none() && src.rows(in_s3, &[]).await?.iter().any(|r| r.int("n") > 0) {
            return Err(
                "this Nextcloud keeps its files in object storage, but config.php does not say \
                 where; set the OBJECTSTORE_S3_… variables its container has"
                    .into(),
            );
        }
        Ok(src)
    }

    /// `oc_storages.id` of an account's own files. Over 64 characters it is
    /// stored as its MD5.
    pub fn storage_key(&self, uid: &str) -> String {
        let kind = if self.s3.is_some() {
            "object::user:"
        } else {
            "home::"
        };
        let id = format!("{kind}{uid}");
        if id.len() > 64 {
            md5_hex(id.as_bytes())
        } else {
            id
        }
    }

    /// Where the content of an account's files is.
    pub async fn store(&self, uid: &str) -> Result<Store, String> {
        let Some(s3) = &self.s3 else {
            let dir = self.data_dir.join(uid);
            if !dir.is_dir() {
                return Err(format!("{} does not exist", dir.display()));
            }
            return Ok(Store::Disk(dir));
        };
        let own = self
            .preference(uid, "homeobjectstore", "objectstore")
            .await?;
        let conf = s3.get(own.as_deref())?;
        let bucket = if conf.per_account {
            // Nextcloud settles it when the account first signs in.
            let b = self.preference(uid, "homeobjectstore", "bucket").await?;
            Some(b.ok_or("Nextcloud has no bucket for this account")?)
        } else {
            None
        };
        conf.store(bucket).await
    }

    /// A small file an app keeps for the instance, below `appdata_<id>/`, or
    /// `None` when there is none.
    pub async fn app_data(&self, path: &str) -> Result<Option<Vec<u8>>, String> {
        let path = format!("appdata_{}/{path}", self.instance_id);
        let rows = self
            .rows(
                "SELECT int(f.fileid) AS fileid, int(f.size) AS size FROM {filecache} f \
                 JOIN {storages} s ON s.numeric_id = f.storage \
                 WHERE f.path = ? AND (s.id LIKE 'local::%' OR s.id LIKE 'object::store:%')",
                &[Arg::S(&path)],
            )
            .await?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        if row.int("size") > MAX_APP_DATA {
            return Err(format!("{path} is unexpectedly large"));
        }
        let store = match &self.s3 {
            None => Store::Disk(self.data_dir.clone()),
            Some(s3) => s3.root().await?,
        };
        let (content, _) = store
            .open(&path, row.int("fileid"))
            .await
            .map_err(|e| format!("{path}: {e}"))?;
        let mut out = Vec::new();
        content
            .take(MAX_APP_DATA as u64)
            .read_to_end(&mut out)
            .await
            .map_err(|e| format!("{path}: {e}"))?;
        Ok(Some(out))
    }

    /// Run a query written with these markers, so one text serves all three
    /// databases: `{x}` is table `x` with its prefix, `?` a parameter,
    /// `int(c)` / `text(c)` / `bool(c)` / `when(c)` a column as integer /
    /// string / 0-1 / `YYYY-MM-DD HH:MM:SS`,
    /// `"name"` a quoted identifier.
    pub async fn rows(&self, sql: &str, args: &[Arg<'_>]) -> Result<Vec<Rec>, String> {
        let mut out = Vec::new();
        self.each(sql, args, |r| out.push(r)).await?;
        Ok(out)
    }

    /// [`rows`](Self::rows) one by one, for queries with a row per file or
    /// the like: a `Rec` takes several times the memory of what is in it.
    pub async fn each(
        &self,
        sql: &str,
        args: &[Arg<'_>],
        mut take: impl FnMut(Rec),
    ) -> Result<(), String> {
        let sql = render(self.dialect, &self.prefix, sql);
        let mut q = sqlx::query(&sql);
        for a in args {
            q = match a {
                Arg::S(s) => q.bind((*s).to_owned()),
                Arg::I(i) => q.bind(*i),
            };
        }
        let mut rows = q.fetch(&self.pool);
        while let Some(row) = rows
            .try_next()
            .await
            .map_err(|e| format!("Nextcloud database: {e}"))?
        {
            take(Rec(row));
        }
        Ok(())
    }

    /// Whether an app's table exists (apps can be absent). Any failure of
    /// the probe other than "no such table" is an error, never "absent".
    pub async fn has_table(&self, table: &str) -> Result<bool, String> {
        let name = format!("{}{table}", self.prefix);
        let sql = match self.dialect {
            Dialect::MySql => {
                "SELECT COUNT(*) AS n FROM information_schema.tables \
                 WHERE table_schema = DATABASE() AND table_name = ?"
            }
            Dialect::Postgres => {
                "SELECT COUNT(*) AS n FROM information_schema.tables \
                 WHERE table_schema = ANY(current_schemas(false)) AND table_name = ?"
            }
            Dialect::Sqlite => {
                "SELECT COUNT(*) AS n FROM sqlite_master WHERE type = 'table' AND name = ?"
            }
        };
        Ok(self
            .rows(sql, &[Arg::S(&name)])
            .await?
            .first()
            .is_some_and(|r| r.int("n") > 0))
    }

    /// Whether a table that exists has this column (older app versions).
    pub async fn has_column(&self, table: &str, column: &str) -> Result<bool, String> {
        let name = format!("{}{table}", self.prefix);
        let sql = match self.dialect {
            Dialect::MySql => {
                "SELECT COUNT(*) AS n FROM information_schema.columns \
                 WHERE table_schema = DATABASE() AND table_name = ? AND column_name = ?"
            }
            Dialect::Postgres => {
                "SELECT COUNT(*) AS n FROM information_schema.columns \
                 WHERE table_schema = ANY(current_schemas(false)) AND table_name = ? \
                 AND column_name = ?"
            }
            Dialect::Sqlite => "SELECT COUNT(*) AS n FROM pragma_table_info(?) WHERE name = ?",
        };
        Ok(self
            .rows(sql, &[Arg::S(&name), Arg::S(column)])
            .await?
            .first()
            .is_some_and(|r| r.int("n") > 0))
    }

    /// `oc_preferences` / `oc_appconfig` style lookup for one account.
    pub async fn preference(
        &self,
        uid: &str,
        app: &str,
        key: &str,
    ) -> Result<Option<String>, String> {
        Ok(self
            .rows(
                "SELECT text(configvalue) AS v FROM {preferences} \
                 WHERE userid = ? AND appid = ? AND configkey = ?",
                &[Arg::S(uid), Arg::S(app), Arg::S(key)],
            )
            .await?
            .first()
            .and_then(|r| r.opt("v")))
    }

    pub async fn app_config(&self, app: &str, key: &str) -> Result<Option<String>, String> {
        Ok(self
            .rows(
                "SELECT text(configvalue) AS v FROM {appconfig} WHERE appid = ? AND configkey = ?",
                &[Arg::S(app), Arg::S(key)],
            )
            .await?
            .first()
            .and_then(|r| r.opt("v")))
    }
}

fn md5_hex(data: &[u8]) -> String {
    use md5::{Digest, Md5};
    hex::encode(Md5::digest(data))
}

pub enum Arg<'a> {
    S(&'a str),
    I(i64),
}

/// One row, read without caring which string or integer type the engine
/// used: MariaDB hands `longtext` out as a blob, for one.
pub struct Rec(AnyRow);

impl Rec {
    // A column that is missing or of another type is a mistake in one of the
    // constant queries of this module, never a property of the data. It
    // panics: read as 0 or "", it would import wrong data silently.

    /// NULL reads as 0.
    pub fn int(&self, col: &str) -> i64 {
        self.opt_int(col).unwrap_or(0)
    }
    pub fn opt_int(&self, col: &str) -> Option<i64> {
        self.0
            .try_get::<Option<i64>, _>(col)
            .or_else(|_| {
                self.0
                    .try_get::<Option<i32>, _>(col)
                    .map(|v| v.map(i64::from))
            })
            .unwrap_or_else(|e| panic!("importer query, integer column {col}: {e}"))
    }
    /// NULL reads as empty.
    pub fn bytes(&self, col: &str) -> Vec<u8> {
        let raw = self.0.try_get_raw(col);
        if raw.is_ok_and(|v| v.is_null()) {
            return Vec::new();
        }
        self.0
            .try_get::<Vec<u8>, _>(col)
            .or_else(|_| self.0.try_get::<String, _>(col).map(String::into_bytes))
            .unwrap_or_else(|e| panic!("importer query, column {col}: {e}"))
    }
    pub fn text(&self, col: &str) -> String {
        String::from_utf8_lossy(&self.bytes(col)).into_owned()
    }
    /// `None` for NULL and for the empty string (Oracle heritage: Nextcloud
    /// treats the two alike).
    pub fn opt(&self, col: &str) -> Option<String> {
        Some(self.text(col)).filter(|s| !s.is_empty())
    }
}

/// A `when(…)` column; Nextcloud writes them in UTC.
pub fn timestamp(s: &str) -> Result<DateTime<Utc>, String> {
    NaiveDateTime::parse_from_str(s.get(..19).unwrap_or(s), "%Y-%m-%d %H:%M:%S")
        .map(|t| t.and_utc())
        .map_err(|_| format!("unreadable date '{s}'"))
}

fn render(d: Dialect, prefix: &str, sql: &str) -> String {
    let mut out = String::with_capacity(sql.len() + 32);
    let mut rest = sql;
    let mut n = 0;
    while let Some(c) = rest.chars().next() {
        let call = ["int(", "text(", "bool(", "when("].iter().find(|f| {
            rest.starts_with(**f) && !out.ends_with(|p: char| p.is_alphanumeric() || p == '_')
        });
        if let Some(f) = call
            && let Some(end) = closing_paren(rest)
        {
            let col = &render(d, prefix, &rest[f.len()..end]);
            out.push_str(&match (*f, d) {
                ("int(", Dialect::MySql) => format!("CAST({col} AS SIGNED)"),
                ("int(", _) => format!("CAST({col} AS BIGINT)"),
                ("text(", Dialect::MySql) => col.clone(),
                ("when(", Dialect::MySql) => format!("CAST({col} AS CHAR)"),
                ("text(" | "when(", _) => format!("CAST({col} AS TEXT)"),
                _ => format!(
                    "CAST(CASE WHEN {col} THEN 1 ELSE 0 END AS {})",
                    if d == Dialect::MySql {
                        "SIGNED"
                    } else {
                        "BIGINT"
                    }
                ),
            });
            rest = &rest[end + 1..];
            continue;
        }
        match c {
            '{' => {
                let end = rest.find('}').unwrap_or(rest.len() - 1);
                out.push_str(prefix);
                out.push_str(&rest[1..end]);
                rest = &rest[end + 1..];
                continue;
            }
            '?' if d == Dialect::Postgres => {
                n += 1;
                out.push_str(&format!("${n}"));
            }
            '"' if d == Dialect::MySql => out.push('`'),
            _ => out.push(c),
        }
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// Index of the parenthesis that closes the first one opened in `s`.
fn closing_paren(s: &str) -> Option<usize> {
    let mut depth = 0;
    s.char_indices().find_map(|(i, c)| {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => return None,
        }
        (depth == 0).then_some(i)
    })
}

/// The connection URL config.php describes.
fn db_url(conf: &Value, data_dir: &Path) -> Result<String, String> {
    let enc = |s: &str| urlencoding::encode(s).into_owned();
    let name = conf.str("dbname").unwrap_or("nextcloud");
    let user = enc(conf.str("dbuser").unwrap_or_default());
    let password = enc(conf.str("dbpassword").unwrap_or_default());
    let host = conf.str("dbhost").unwrap_or("localhost");
    let scheme = match conf.str("dbtype") {
        Some("mysql") => "mysql",
        Some("pgsql") => "postgres",
        Some("sqlite" | "sqlite3") => {
            return Ok(format!("sqlite://{}/{name}.db?mode=ro", data_dir.display()));
        }
        other => return Err(format!("unsupported dbtype {other:?}")),
    };
    // `host`, `host:port`, `host:/path/to.sock` or `/path/to/dir` (PostgreSQL).
    let (host, extra) = match host.split_once(':') {
        Some((_, sock)) if sock.starts_with('/') => {
            let key = if scheme == "mysql" { "socket" } else { "host" };
            ("localhost".to_owned(), format!("?{key}={}", enc(sock)))
        }
        _ if host.starts_with('/') => ("localhost".to_owned(), format!("?host={}", enc(host))),
        _ => (host.to_owned(), String::new()),
    };
    Ok(format!(
        "{scheme}://{user}:{password}@{host}/{}{extra}",
        enc(name)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_query_text_serves_every_engine() {
        let q = "SELECT int(c.size) AS s, text(note), bool(x) AS b FROM {filecache} c \
                 WHERE \"user\" = ? AND print(a) = ?";
        assert_eq!(
            render(Dialect::MySql, "oc_", q),
            "SELECT CAST(c.size AS SIGNED) AS s, note, \
             CAST(CASE WHEN x THEN 1 ELSE 0 END AS SIGNED) AS b FROM oc_filecache c \
             WHERE `user` = ? AND print(a) = ?"
        );
        assert_eq!(
            render(Dialect::Postgres, "nc_", q),
            "SELECT CAST(c.size AS BIGINT) AS s, CAST(note AS TEXT), \
             CAST(CASE WHEN x THEN 1 ELSE 0 END AS BIGINT) AS b FROM nc_filecache c \
             WHERE \"user\" = $1 AND print(a) = $2"
        );
    }

    // Caught by the first run of the importer suite: `int(SUM(x))` was cut at
    // the inner parenthesis.
    #[test]
    fn markers_nest() {
        assert_eq!(
            render(Dialect::MySql, "oc_", "SELECT int(SUM(f.size)) AS n"),
            "SELECT CAST(SUM(f.size) AS SIGNED) AS n"
        );
    }

    #[test]
    fn config_becomes_a_url() {
        let conf = |body: &str| php_config::parse(&format!("<?php $CONFIG = [{body}];")).unwrap();
        let dir = Path::new("/data");
        assert_eq!(
            db_url(&conf("'dbtype'=>'mysql','dbname'=>'nc','dbuser'=>'u','dbpassword'=>'p@:/','dbhost'=>'db:3307'"), dir).unwrap(),
            "mysql://u:p%40%3A%2F@db:3307/nc"
        );
        assert_eq!(
            db_url(&conf("'dbtype'=>'mysql','dbname'=>'nc','dbuser'=>'u','dbpassword'=>'p','dbhost'=>'localhost:/run/m.sock'"), dir).unwrap(),
            "mysql://u:p@localhost/nc?socket=%2Frun%2Fm.sock"
        );
        assert_eq!(
            db_url(&conf("'dbtype'=>'sqlite3','dbname'=>'owncloud'"), dir).unwrap(),
            "sqlite:///data/owncloud.db?mode=ro"
        );
    }

    #[test]
    fn dates_are_read_from_every_database() {
        let t = timestamp("2099-12-31 23:59:59").unwrap();
        assert_eq!(timestamp("2099-12-31 23:59:59.000000").unwrap(), t);
        assert_eq!(t.to_rfc3339(), "2099-12-31T23:59:59+00:00");
        assert!(timestamp("soon").is_err());
    }
}
