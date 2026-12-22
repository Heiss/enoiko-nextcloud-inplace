//! `enoiko photos …`: what an operator does for the photo catalogue.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::Subcommand;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use super::analyzer::InProcess;
use super::config::Config;
use super::ml::catalog::{CLIP_SETS, FACE_SETS, ModelFile, clip_set, face_set};
use super::ml::vocabulary::{LABELS, matching};
use super::ml::{ModelIds, Models};
use super::{store, tags, worker};
use crate::common::config::AppConfig;
use crate::infrastructure::db::create_database_pools;

#[derive(Subcommand)]
pub enum Action {
    /// Download the models. The server uses them from its next start.
    ///
    /// Models: search and tags `clip-…`; faces `yunet-sface` (free for any
    /// use) or `insightface-buffalo-s` (weights for NON-COMMERCIAL use
    /// only).
    FetchModels {
        /// Where to; the server's own place if not given.
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
        #[arg(long, default_value = CLIP_SETS[0].id, value_parser = CLIP_SETS.iter().map(|s| s.id).collect::<Vec<_>>())]
        clip: String,
        #[arg(long, default_value = FACE_SETS[0].id, value_parser = FACE_SETS.iter().map(|s| s.id).collect::<Vec<_>>())]
        faces: String,
    },
    /// Show how far the catalogue is.
    Status,
    /// Look at every photo again, also those that could not be read.
    Reindex,
    /// Show what the models make of image files. Stores nothing.
    Try {
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Serve the models to an Enoiko that runs with ENOIKO_PHOTO_ML=worker.
    /// Needs no database; the shared secret comes from
    /// ENOIKO_PHOTO_ML_WORKER_TOKEN.
    Worker {
        #[arg(long, default_value = "0.0.0.0:8090")]
        listen: std::net::SocketAddr,
    },
}

/// Exit codes: 0 done, 1 failed.
pub async fn run(action: Action) -> u8 {
    let app = AppConfig::from_env();
    let config = Config::from_env(&app);
    let done = match action {
        Action::FetchModels { dir, clip, faces } => {
            fetch(&dir.unwrap_or(config.models_dir), &clip, &faces).await
        }
        Action::Status => status(&app).await,
        Action::Reindex => reindex(&app).await,
        Action::Try { files } => attempt(&config, &files),
        Action::Worker { listen } => serve(config, listen).await,
    };
    match done {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

fn open_models(config: &Config) -> Result<Models, String> {
    Models::open(&config.models_dir)?.ok_or_else(|| {
        format!(
            "no models in {}: run `enoiko photos fetch-models`",
            config.models_dir.display()
        )
    })
}

// ─── models ──────────────────────────────────────────────────────────────

async fn fetch(dir: &Path, clip: &str, faces: &str) -> Result<(), String> {
    let clip = clip_set(clip).ok_or("unknown clip models")?;
    let faces = face_set(faces).ok_or("unknown face models")?;
    println!("{}: {} ({})", clip.id, clip.about, clip.licence);
    println!("{}: {} ({})", faces.id, faces.about, faces.licence);
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let http = reqwest::Client::builder()
        .user_agent(concat!("Enoiko/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(30))
        .read_timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())?;
    let mut files = clip.files();
    files.extend([faces.detector, faces.embedder]);
    for file in &files {
        fetch_file(&http, dir, file)
            .await
            .map_err(|e| format!("{}: {e}", file.name))?;
    }
    // Last, so an interrupted download leaves the previous sets in use.
    let ids = ModelIds {
        clip: clip.space.to_owned(),
        text: clip.id.to_owned(),
        faces: Some(faces.id.to_owned()),
    };
    Models::write_manifest(dir, &ids).map_err(|e| format!("{}: {e}", dir.display()))?;
    println!("models are in {}", dir.display());
    Ok(())
}

async fn fetch_file(http: &reqwest::Client, dir: &Path, file: &ModelFile) -> Result<(), String> {
    let target = dir.join(file.name);
    if target.is_file() && digest(&target)? == file.sha256 {
        println!("  {} is there", file.name);
        return Ok(());
    }
    println!("  {} ({} MB)", file.name, file.bytes.div_ceil(1_000_000));
    // In the same directory: the last step is a rename.
    let download = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    // An archive holds more than the one file; nothing here is near 1 GB.
    let most = if file.member.is_some() {
        1_000_000_000
    } else {
        file.bytes
    };
    save(http, file.url, download.path(), most).await?;
    let ready = match file.member {
        Some(member) => unzip(download.path(), member, file.bytes, dir)?,
        None => download,
    };
    let found = digest(ready.path())?;
    if found != file.sha256 {
        return Err(format!(
            "the download is not the expected file (SHA-256 {found}, expected {})",
            file.sha256
        ));
    }
    readable(ready.path())?;
    ready.persist(&target).map_err(|e| e.to_string())?;
    Ok(())
}

/// Temporary files are private to their owner; the server may run as
/// another user than the one who fetches.
fn readable(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

async fn save(http: &reqwest::Client, url: &str, to: &Path, most: u64) -> Result<(), String> {
    let mut response = http
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| e.to_string())?;
    let mut out = tokio::fs::File::create(to)
        .await
        .map_err(|e| e.to_string())?;
    let mut size = 0;
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        size += chunk.len() as u64;
        if size > most {
            return Err("the download is larger than expected".into());
        }
        out.write_all(&chunk).await.map_err(|e| e.to_string())?;
    }
    out.flush().await.map_err(|e| e.to_string())
}

fn unzip(
    archive: &Path,
    member: &str,
    most: u64,
    dir: &Path,
) -> Result<tempfile::NamedTempFile, String> {
    use std::io::Read;
    let file = std::fs::File::open(archive).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    let entry = zip.by_name(member).map_err(|e| e.to_string())?;
    let mut out = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    std::io::copy(&mut entry.take(most), &mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

fn digest(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    loop {
        let n = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(hex::encode(hash.finalize()));
        }
        hash.update(&buffer[..n]);
    }
}

fn attempt(config: &Config, files: &[PathBuf]) -> Result<(), String> {
    let models = open_models(config)?;
    let sentences: Vec<String> = LABELS.iter().map(tags::sentence).collect();
    let labels = models.embed_texts(&sentences).map_err(|e| e.to_string())?;
    for path in files {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        match models.analyze(&bytes, true) {
            Err(e) => println!("{}: {e}", path.display()),
            Ok(found) => {
                let names: Vec<String> = matching(&found.embedding, &labels)
                    .into_iter()
                    .map(|i| format!("{}/{}", LABELS[i].en, LABELS[i].de))
                    .collect();
                println!(
                    "{}: {} face(s); {}",
                    path.display(),
                    found.faces.len(),
                    names.join(", ")
                );
            }
        }
    }
    Ok(())
}

// ─── the index ───────────────────────────────────────────────────────────

async fn status(app: &AppConfig) -> Result<(), String> {
    let pools = create_database_pools(app)
        .await
        .map_err(|e| e.to_string())?;
    let Some(p) = store::progress(&pools.primary)
        .await
        .map_err(|e| e.to_string())?
    else {
        println!("The catalogue has not run yet.");
        return Ok(());
    };
    println!("state:    {}", if p.enabled { "on" } else { "off" });
    println!("models:   {}", p.clip_model);
    println!("faces:    {}", p.face_model.as_deref().unwrap_or("off"));
    println!("known:    {} photos", p.analyzed);
    println!("refused:  {} (format or damage)", p.refused);
    println!(
        "waiting:  {}{}",
        p.waiting,
        if p.scanning { " and counting" } else { "" }
    );
    Ok(())
}

async fn reindex(app: &AppConfig) -> Result<(), String> {
    let pools = create_database_pools(app)
        .await
        .map_err(|e| e.to_string())?;
    store::requeue_all(&pools.primary)
        .await
        .map_err(|e| e.to_string())?;
    println!("The running server looks at the library again.");
    Ok(())
}

// ─── the worker ──────────────────────────────────────────────────────────

async fn serve(config: Config, listen: std::net::SocketAddr) -> Result<(), String> {
    let token = config
        .worker_token
        .clone()
        .filter(|t| t.len() >= 16)
        .ok_or("set ENOIKO_PHOTO_ML_WORKER_TOKEN to a secret of at least 16 characters")?;
    let models = open_models(&config)?;
    println!("photo worker with {:?} on {listen}", models.ids());
    let analyzer = Arc::new(InProcess::new(models));
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .map_err(|e| format!("{listen}: {e}"))?;
    axum::serve(listener, worker::router(analyzer, token, config.parallel))
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_member_is_unpacked_no_further_than_expected() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.zip");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        zip.start_file("m.onnx", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"0123456789").unwrap();
        zip.finish().unwrap();
        let out = unzip(&path, "m.onnx", 4, dir.path()).unwrap();
        assert_eq!(std::fs::read(out.path()).unwrap(), b"0123");
        assert!(unzip(&path, "other", 4, dir.path()).is_err());
    }

    #[test]
    fn a_digest_is_lower_case_hex() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, b"abc").unwrap();
        assert_eq!(
            digest(&path).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
