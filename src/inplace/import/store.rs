//! Where Nextcloud keeps the content of files: below its data directory, or
//! in an S3 bucket ("primary object storage"), one object per file id.
//!
//! The rules are Nextcloud's `PrimaryObjectStoreConfig` and
//! `S3ConnectionTrait`: several named stores, one bucket per account, and
//! what a missing setting means.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::timeout::TimeoutConfig;
use aws_sdk_s3::config::{Builder, Credentials, Region};
use tokio::io::AsyncRead;

use super::php_config::Value;

/// Content on its way in, and how many bytes there are.
pub type Content = (Box<dyn AsyncRead + Send + Unpin>, u64);

/// Where one account's files are.
pub enum Store {
    /// The account's directory.
    Disk(PathBuf),
    S3 {
        client: Client,
        bucket: String,
        prefix: String,
    },
}

impl Store {
    pub async fn open(&self, path: &str, fileid: i64) -> Result<Content, String> {
        match self {
            Store::Disk(dir) => {
                let f = tokio::fs::File::open(dir.join(path))
                    .await
                    .map_err(|e| format!("cannot read its content: {e}"))?;
                let meta = f.metadata().await.map_err(|e| e.to_string())?;
                if !meta.is_file() {
                    return Err("is not a regular file on disk".into());
                }
                Ok((Box::new(f), meta.len()))
            }
            Store::S3 {
                client,
                bucket,
                prefix,
            } => {
                let key = format!("{prefix}{fileid}");
                let got = client
                    .get_object()
                    .bucket(bucket)
                    .key(&key)
                    .send()
                    .await
                    .map_err(|e| match e.as_service_error() {
                        Some(s) if s.is_no_such_key() => {
                            format!("cannot read its content: no object {key} in bucket {bucket}")
                        }
                        _ => format!("cannot read its content: {}", reasons(&e)),
                    })?;
                let len = got
                    .content_length()
                    .and_then(|n| u64::try_from(n).ok())
                    .ok_or("the object storage did not say how big it is")?;
                Ok((Box::new(got.body.into_async_read()), len))
            }
        }
    }
}

/// An error of the SDK with its causes; on its own it only says
/// "dispatch failure".
fn reasons(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut next = e.source();
    while let Some(e) = next {
        let s = e.to_string();
        if !out.contains(&s) {
            out = format!("{out}: {s}");
        }
        next = e.source();
    }
    out
}

/// One configured S3 store.
#[derive(Debug, Clone, PartialEq)]
pub struct S3Config {
    endpoint: String,
    region: String,
    path_style: bool,
    key: String,
    secret: String,
    /// With `per_account`, only the start of the bucket's name.
    bucket: String,
    pub per_account: bool,
    prefix: String,
}

impl S3Config {
    /// `bucket`: the account's own, where there is one per account.
    pub async fn store(&self, bucket: Option<String>) -> Result<Store, String> {
        let conf = Builder::new()
            .region(Region::new(self.region.clone()))
            .credentials_provider(Credentials::new(
                &self.key,
                &self.secret,
                None,
                None,
                "enoiko",
            ))
            .endpoint_url(&self.endpoint)
            .force_path_style(self.path_style)
            .timeout_config(
                TimeoutConfig::builder()
                    .connect_timeout(Duration::from_secs(10))
                    .read_timeout(Duration::from_secs(30))
                    .build(),
            )
            .behavior_version_latest()
            .build();
        let client = Client::from_conf(conf);
        let bucket = bucket.unwrap_or_else(|| self.bucket.clone());
        // One clear message instead of one per file.
        client
            .head_bucket()
            .bucket(&bucket)
            .send()
            .await
            .map_err(|e| {
                format!(
                    "cannot reach bucket {bucket} at {}: {}",
                    self.endpoint,
                    reasons(&e)
                )
            })?;
        Ok(Store::S3 {
            client,
            bucket,
            prefix: self.prefix.clone(),
        })
    }

    fn from(store: &Value, multibucket: bool) -> Result<Self, String> {
        let class = store.str("class").unwrap_or_default();
        if class.trim_start_matches('\\') != "OC\\Files\\ObjectStore\\S3" {
            return Err(format!(
                "Nextcloud keeps its files in an object storage the importer cannot read ({class}); \
                 it knows S3"
            ));
        }
        let none = Value::Array(BTreeMap::new());
        let args = store.get("arguments").unwrap_or(&none);
        let text = |k: &str| match args.get(k) {
            Some(Value::Str(s)) => s.clone(),
            Some(Value::Int(i)) => i.to_string(),
            _ => String::new(),
        };
        let or = |k: &str, default: &str| {
            let v = text(k);
            if v.is_empty() { default.to_owned() } else { v }
        };
        let flag = |k: &str, default: bool| match args.get(k) {
            Some(Value::Bool(b)) => *b,
            Some(Value::Int(i)) => *i != 0,
            Some(Value::Str(s)) => !s.is_empty() && s != "0",
            _ => default,
        };
        if !text("sse_c_key").is_empty() {
            return Err(
                "the bucket is encrypted with a key of the client's (sse_c_key), which the \
                 importer cannot read yet"
                    .into(),
            );
        }
        let (key, secret) = (text("key"), text("secret"));
        if key.is_empty() || secret.is_empty() {
            return Err(
                "the object storage has no key and secret in Nextcloud's configuration; \
                 the importer needs them"
                    .into(),
            );
        }
        let region = or("region", "eu-west-1");
        let tls = flag("use_ssl", true);
        let host = or("hostname", &format!("s3.{region}.amazonaws.com"));
        let port = or("port", if tls { "443" } else { "80" });
        Ok(Self {
            endpoint: format!("{}://{host}:{port}", if tls { "https" } else { "http" }),
            region,
            path_style: flag("use_path_style", false),
            key,
            secret,
            bucket: text("bucket"),
            per_account: multibucket || flag("multibucket", false),
            prefix: or("objectPrefix", "urn:oid:"),
        })
    }
}

/// The configured stores by name.
#[derive(Debug, PartialEq)]
pub struct S3Stores {
    stores: BTreeMap<String, S3Config>,
    aliases: BTreeMap<String, String>,
}

impl S3Stores {
    /// `None`: files are on disk.
    pub fn read(
        conf: &Value,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, String> {
        let single = |store: &Value, multibucket| {
            Ok(Some(Self {
                stores: [("default".to_owned(), S3Config::from(store, multibucket)?)].into(),
                aliases: BTreeMap::new(),
            }))
        };
        // First, like the database's URL: from here the storage may have
        // another address than from Nextcloud's container.
        if let Some(store) = from_env(env) {
            let multibucket = conf.get("objectstore_multibucket").is_some();
            return single(&store, multibucket);
        }
        if let Some(store @ Value::Array(_)) = conf.get("objectstore_multibucket") {
            return single(store, true);
        }
        match conf.get("objectstore") {
            Some(Value::Array(named)) if named.contains_key("default") => {
                let mut out = Self {
                    stores: BTreeMap::new(),
                    aliases: BTreeMap::new(),
                };
                for (name, v) in named {
                    if let Value::Str(to) = v {
                        out.aliases.insert(name.clone(), to.clone());
                    } else {
                        out.stores.insert(name.clone(), S3Config::from(v, false)?);
                    }
                }
                Ok(Some(out))
            }
            Some(store @ Value::Array(m)) if !m.is_empty() => single(store, false),
            _ => Ok(None),
        }
    }

    /// `name`: the account's `homeobjectstore/objectstore` preference.
    /// Where the instance keeps what belongs to no account.
    pub async fn root(&self) -> Result<Store, String> {
        let named = self.stores.contains_key("root") || self.aliases.contains_key("root");
        let conf = self.get(named.then_some("root"))?;
        // Of numbered buckets it is the first.
        conf.store(conf.per_account.then(|| format!("{}0", conf.bucket)))
            .await
    }

    pub fn get(&self, name: Option<&str>) -> Result<&S3Config, String> {
        let mut name = name.unwrap_or("default");
        // Aliases may point to aliases; a circle ends the search.
        for _ in 0..=self.aliases.len() {
            match self.aliases.get(name) {
                Some(to) => name = to,
                None => break,
            }
        }
        self.stores
            .get(name)
            .ok_or_else(|| format!("Nextcloud's configuration has no object storage '{name}'"))
    }
}

/// Nextcloud's container image takes these settings from variables. The same
/// variables work here.
fn from_env(env: impl Fn(&str) -> Option<String>) -> Option<Value> {
    let get = |k: &str| env(&format!("OBJECTSTORE_S3_{k}")).filter(|v| !v.is_empty());
    let on = |k: &str, default: bool| {
        Value::Bool(get(k).map_or(default, |v| !v.eq_ignore_ascii_case("false")))
    };
    let mut args = BTreeMap::from([
        ("bucket".to_owned(), Value::Str(get("BUCKET")?)),
        ("use_ssl".to_owned(), on("SSL", true)),
        ("use_path_style".to_owned(), on("USEPATH_STYLE", false)),
    ]);
    for (arg, var) in [
        ("hostname", "HOST"),
        ("port", "PORT"),
        ("region", "REGION"),
        ("key", "KEY"),
        ("secret", "SECRET"),
        ("objectPrefix", "OBJECT_PREFIX"),
        ("sse_c_key", "SSE_C_KEY"),
    ] {
        if let Some(v) = get(var) {
            args.insert(arg.to_owned(), Value::Str(v));
        }
    }
    Some(Value::Array(BTreeMap::from([
        (
            "class".to_owned(),
            Value::Str("\\OC\\Files\\ObjectStore\\S3".to_owned()),
        ),
        ("arguments".to_owned(), Value::Array(args)),
    ])))
}

#[cfg(test)]
mod tests {
    use super::super::php_config::parse;
    use super::*;

    const S3: &str = r"'class' => '\\OC\\Files\\ObjectStore\\S3', 'arguments' => array (
        'bucket' => 'nc', 'key' => 'k', 'secret' => 's'";

    fn read(objectstore: &str) -> Result<Option<S3Stores>, String> {
        let conf = parse(&format!("<?php $CONFIG = array ({objectstore});")).unwrap();
        S3Stores::read(&conf, |_| None)
    }

    #[test]
    fn missing_settings_mean_what_they_mean_in_nextcloud() {
        let s = read(&format!("'objectstore' => array ({S3}))"))
            .unwrap()
            .unwrap();
        let c = s.get(None).unwrap();
        assert_eq!(c.endpoint, "https://s3.eu-west-1.amazonaws.com:443");
        assert_eq!((c.bucket.as_str(), c.prefix.as_str()), ("nc", "urn:oid:"));
        assert!(!c.path_style && !c.per_account);
        assert_eq!(read("'dbtype' => 'mysql'").unwrap(), None);
    }

    #[test]
    fn an_account_finds_its_store_through_aliases() {
        let s = read(&format!(
            "'objectstore' => array ('default' => 'new', 'new' => 'b',
                'b' => array ({S3}, 'hostname' => 'b.example', 'port' => 9000, 'use_ssl' => false)),
                'a' => array ({S3}, 'multibucket' => true)))"
        ))
        .unwrap()
        .unwrap();
        assert_eq!(s.get(None).unwrap().endpoint, "http://b.example:9000");
        assert!(s.get(Some("a")).unwrap().per_account);
        assert!(s.get(Some("gone")).is_err());
        assert!(
            read(&format!("'objectstore_multibucket' => array ({S3}))"))
                .unwrap()
                .unwrap()
                .get(None)
                .unwrap()
                .per_account
        );
    }

    #[test]
    fn what_cannot_be_read_is_refused() {
        let swift = r"'objectstore' => array ('class' => 'OC\\Files\\ObjectStore\\Swift')";
        assert!(read(swift).unwrap_err().contains("Swift"));
        assert!(
            read(&format!(
                "'objectstore' => array ({S3}, 'sse_c_key' => 'x'))"
            ))
            .is_err()
        );
    }

    #[test]
    fn the_container_images_variables_count() {
        let env = |k: &str| {
            Some(
                match k {
                    "OBJECTSTORE_S3_BUCKET" => "nc",
                    "OBJECTSTORE_S3_KEY" | "OBJECTSTORE_S3_SECRET" => "x",
                    "OBJECTSTORE_S3_HOST" => "s3.example",
                    "OBJECTSTORE_S3_SSL" => "false",
                    "OBJECTSTORE_S3_USEPATH_STYLE" => "true",
                    _ => return None,
                }
                .to_owned(),
            )
        };
        // Before what the container wrote to config.php from them.
        let conf = parse(&format!(
            "<?php $CONFIG = array ('objectstore' => array ({S3})));"
        ));
        let s = S3Stores::read(&conf.unwrap(), env).unwrap().unwrap();
        let c = s.get(None).unwrap();
        assert_eq!(c.endpoint, "http://s3.example:80");
        assert!(c.path_style);
    }
}
