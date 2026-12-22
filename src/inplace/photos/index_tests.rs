//! The catalogue against a real database: what arrives in Files is queued,
//! looked at once, tagged, grouped and found again, by those who may.
//!
//! In a private database, because `photo_index` is one row for the whole
//! instance and the queue is everybody's.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

use super::analyzer::PhotoAnalyzer;
use super::config::{Config, Mode, TagLanguage};
use super::index::Indexer;
use super::ml::vocabulary::LABELS;
use super::ml::{Analysis, MlError, ModelIds};
use super::search::Search;
use super::{store, tags};
use crate::application::ports::blob_storage_ports::BlobStorageBackend;
use crate::application::services::people_service::PeopleService;
use crate::domain::entities::face::{BoundingBox, DetectedFace};
use crate::domain::repositories::drive_repository::DriveRepository;
use crate::infrastructure::repositories::pg::{DrivePgRepository, FacePgRepository};
use crate::infrastructure::services::blob_handler::BlobHandler;
use crate::infrastructure::services::local_blob_backend::LocalBlobBackend;
use crate::integration_test_support::{drop_private_database, private_database};

/// A photo is a text here: English label names it shows, `@n` for the face
/// of person n. Anything with `broken` in it is no photo.
#[derive(Default)]
struct Fake {
    looked: AtomicUsize,
    down: AtomicBool,
}

const DIM: usize = 256;

fn axis(i: usize) -> Vec<f32> {
    let mut v = vec![0.0; DIM];
    v[i] = 1.0;
    v
}

fn label(word: &str) -> Option<usize> {
    LABELS.iter().position(|l| l.en == word)
}

#[async_trait]
impl PhotoAnalyzer for Fake {
    async fn models(&self) -> Result<ModelIds, MlError> {
        Ok(ModelIds {
            clip: "fake-clip".into(),
            text: "fake-text".into(),
            faces: Some("fake-faces".into()),
        })
    }

    async fn analyze(&self, photo: bytes::Bytes, faces: bool) -> Result<Analysis, MlError> {
        if self.down.load(Ordering::SeqCst) {
            return Err(MlError::Unavailable("down".into()));
        }
        self.looked.fetch_add(1, Ordering::SeqCst);
        let text = String::from_utf8_lossy(&photo).into_owned();
        if text.contains("broken") {
            return Err(MlError::Unsupported("no photo".into()));
        }
        let mut embedding = vec![0.0; DIM];
        for i in text.split_whitespace().filter_map(label) {
            embedding[i] = 1.0;
        }
        crate::infrastructure::services::face_geometry::l2_normalize(&mut embedding);
        let faces = text
            .split_whitespace()
            .filter(|_| faces)
            .filter_map(|w| w.strip_prefix('@')?.parse().ok())
            .map(|n: usize| DetectedFace {
                bbox: BoundingBox::from_slice(&[0.1 * n as f32, 0.1, 0.08, 0.2]),
                det_score: 0.9,
                quality: None,
                embedding: axis(n),
            })
            .collect();
        Ok(Analysis { embedding, faces })
    }

    async fn embed_texts(&self, texts: Vec<String>) -> Result<Vec<Vec<f32>>, MlError> {
        if self.down.load(Ordering::SeqCst) {
            return Err(MlError::Unavailable("down".into()));
        }
        Ok(texts
            .iter()
            .map(|t| {
                LABELS
                    .iter()
                    .position(|l| tags::sentence(l) == *t || l.scene == t.as_str())
                    .map_or_else(|| axis(DIM - 1), axis)
            })
            .collect())
    }
}

struct World {
    url: String,
    pool: Arc<PgPool>,
    blobs: Arc<BlobHandler>,
    fake: Arc<Fake>,
    indexer: Indexer,
    search: Search,
    _dir: tempfile::TempDir,
}

struct Account {
    id: Uuid,
    drive: Uuid,
    root: Uuid,
}

impl World {
    async fn new(tag: &str) -> Self {
        let (url, pool) = private_database(tag).await;
        crate::inplace::schema::apply(&pool).await.unwrap();
        let pool = Arc::new(pool);
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(LocalBlobBackend::new(&dir.path().join("blobs")));
        backend.initialize().await.unwrap();
        let blobs = Arc::new(BlobHandler::new(backend, pool.clone(), pool.clone()));
        let fake = Arc::new(Fake::default());
        let config = Config {
            mode: Mode::Builtin,
            models_dir: Default::default(),
            worker_url: None,
            worker_token: None,
            parallel: 2,
            tags: TagLanguage::German,
            faces: true,
        };
        let people = Arc::new(PeopleService::new(Arc::new(FacePgRepository::new(
            pool.clone(),
        ))));
        Self {
            indexer: Indexer::with(
                pool.clone(),
                blobs.clone(),
                Some(people),
                fake.clone(),
                config,
            ),
            search: Search::new(pool.clone(), fake.clone()),
            url,
            pool,
            blobs,
            fake,
            _dir: dir,
        }
    }

    async fn end(self) {
        drop_private_database(&self.pool, &self.url).await;
    }

    async fn account(&self, name: &str) -> Account {
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO auth.users (username, email, password_hash, role)
             VALUES ($1, $1 || '@example.test', 'x', 'user') RETURNING id",
        )
        .bind(name)
        .fetch_one(self.pool.as_ref())
        .await
        .unwrap();
        let d = DrivePgRepository::new(self.pool.clone())
            .create_personal_drive_atomic(id, None)
            .await
            .unwrap()
            .drive;
        Account {
            id,
            drive: d.id,
            root: d.root_folder_id,
        }
    }

    async fn store(&self, content: &str) -> String {
        let chunk = Ok::<_, std::io::Error>(bytes::Bytes::copy_from_slice(content.as_bytes()));
        self.blobs
            .store_from_stream(futures::stream::iter([chunk]), None)
            .await
            .unwrap()
            .hash()
            .to_owned()
    }

    async fn photo(&self, who: &Account, name: &str, content: &str) -> Uuid {
        let hash = self.store(content).await;
        sqlx::query_scalar(
            "INSERT INTO storage.files
                 (name, folder_id, drive_id, blob_hash, size, mime_type, created_by, updated_by,
                  content_modified_by)
             VALUES ($1, $2, $3, $4, $5, 'image/jpeg', $6, $6, $6) RETURNING id",
        )
        .bind(name)
        .bind(who.root)
        .bind(who.drive)
        .bind(hash)
        .bind(content.len() as i64)
        .bind(who.id)
        .fetch_one(self.pool.as_ref())
        .await
        .unwrap()
    }

    async fn overwrite(&self, file: Uuid, content: &str) {
        let hash = self.store(content).await;
        sqlx::query("UPDATE storage.files SET blob_hash = $2 WHERE id = $1")
            .bind(file)
            .bind(hash)
            .execute(self.pool.as_ref())
            .await
            .unwrap();
    }

    async fn enable(&self) -> ModelIds {
        let models = self.fake.models().await.unwrap();
        store::enable(&self.pool, &models).await.unwrap();
        models
    }

    /// Rounds until there is nothing left to do.
    async fn settle(&self, models: &ModelIds) {
        for _ in 0..50 {
            if !self.indexer.round(models).await.unwrap() {
                return;
            }
        }
        panic!("the indexer does not come to rest");
    }

    async fn tags(&self, file: Uuid) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT t.name FROM inplace.nc_systemtags t
               JOIN inplace.nc_systemtag_objects o ON o.tag_id = t.id
              WHERE o.file_id = $1 ORDER BY t.name",
        )
        .bind(file)
        .fetch_all(self.pool.as_ref())
        .await
        .unwrap()
    }

    async fn waiting(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM inplace.photo_queue")
            .fetch_one(self.pool.as_ref())
            .await
            .unwrap()
    }

    async fn found(&self, who: &Account, query: &str) -> Vec<String> {
        // A fresh cache: `FRESH` is a promise about time, not tested here.
        Search::new(self.pool.clone(), self.fake.clone())
            .find(who.id, query, 10)
            .await
            .unwrap()
            .into_iter()
            .map(|h| h.name)
            .collect()
    }
}

#[tokio::test]
async fn an_existing_library_and_new_photos_are_tagged_and_found() {
    let w = World::new("photo_flow").await;
    let alice = w.account("alice").await;
    let bob = w.account("bob").await;
    let old = w.photo(&alice, "old.jpg", "dog").await;
    assert_eq!(w.waiting().await, 0, "nothing is queued while it is off");

    let models = w.enable().await;
    w.settle(&models).await;
    assert_eq!(w.tags(old).await, ["Hund"]);

    let new = w.photo(&alice, "new.jpg", "beach sunset").await;
    assert_eq!(w.waiting().await, 1);
    w.settle(&models).await;
    assert_eq!(w.tags(new).await, ["Sonnenuntergang", "Strand"]);
    assert_eq!(w.waiting().await, 0);

    // By tag, by file name, by meaning.
    assert_eq!(w.found(&alice, "hund").await, ["old.jpg"]);
    assert_eq!(w.found(&alice, "NEW").await, ["new.jpg"]);
    assert_eq!(w.found(&alice, "a beach").await, ["new.jpg"]);
    // Another account's photos are not found, whichever way.
    for query in ["hund", "NEW", "a beach"] {
        assert!(w.found(&bob, query).await.is_empty(), "{query}");
    }
    // Nor is what lies in the trash.
    sqlx::query("UPDATE storage.files SET is_trashed = true, trashed_at = now() WHERE id = $1")
        .bind(new)
        .execute(w.pool.as_ref())
        .await
        .unwrap();
    assert!(w.found(&alice, "a beach").await.is_empty());
    w.end().await;
}

/// The cache of vectors outlives a revoked right for up to a minute; the
/// answer must not.
#[tokio::test]
async fn a_revoked_drive_is_out_of_the_search_at_once() {
    let w = World::new("photo_revoke").await;
    let alice = w.account("alice").await;
    w.photo(&alice, "a.jpg", "beach").await;
    let models = w.enable().await;
    w.settle(&models).await;
    let find = || w.search.find(alice.id, "a beach", 10);
    assert_eq!(find().await.unwrap().len(), 1);
    sqlx::query("DELETE FROM storage.role_grants WHERE resource_id = $1")
        .bind(alice.drive)
        .execute(w.pool.as_ref())
        .await
        .unwrap();
    assert!(find().await.unwrap().is_empty());
    w.end().await;
}

#[tokio::test]
async fn a_tag_taken_off_stays_off_until_the_photo_changes() {
    let w = World::new("photo_tags").await;
    let alice = w.account("alice").await;
    let models = w.enable().await;
    let file = w.photo(&alice, "a.jpg", "dog").await;
    w.settle(&models).await;
    // One tag by hand, the automatic one off.
    sqlx::raw_sql(
        "DELETE FROM inplace.nc_systemtag_objects;
         INSERT INTO inplace.nc_systemtags (name) VALUES ('Mein Tag');",
    )
    .execute(w.pool.as_ref())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO inplace.nc_systemtag_objects (tag_id, file_id)
         SELECT id, $1 FROM inplace.nc_systemtags WHERE name = 'Mein Tag'",
    )
    .bind(file)
    .execute(w.pool.as_ref())
    .await
    .unwrap();
    store::requeue_all(&w.pool).await.unwrap();
    w.settle(&models).await;
    assert_eq!(w.tags(file).await, ["Mein Tag"]);

    w.overwrite(file, "cat").await;
    w.settle(&models).await;
    assert_eq!(w.tags(file).await, ["Katze", "Mein Tag"]);
    // The tag of the old content goes, the one set by hand stays.
    w.overwrite(file, "beach").await;
    w.settle(&models).await;
    assert_eq!(w.tags(file).await, ["Mein Tag", "Strand"]);
    w.end().await;
}

#[tokio::test]
async fn faces_become_people_and_a_copy_costs_no_second_look() {
    let w = World::new("photo_people").await;
    let alice = w.account("alice").await;
    let bob = w.account("bob").await;
    let models = w.enable().await;
    for i in 0..3 {
        w.photo(&alice, &format!("p{i}.jpg"), &format!("dog @1 {i}"))
            .await;
    }
    w.settle(&models).await;
    let person: Uuid = sqlx::query_scalar("SELECT id FROM faces.persons WHERE user_id = $1")
        .bind(alice.id)
        .fetch_one(w.pool.as_ref())
        .await
        .expect("three photos of one face are one person");
    sqlx::query("UPDATE faces.persons SET display_name = 'Erika Muster' WHERE id = $1")
        .bind(person)
        .execute(w.pool.as_ref())
        .await
        .unwrap();
    assert_eq!(w.found(&alice, "erika").await.len(), 3);
    // One word of two is no match.
    assert!(w.found(&alice, "erika nowhere").await.is_empty());

    let looked = w.fake.looked.load(Ordering::SeqCst);
    let copy = w.photo(&alice, "copy.jpg", "dog @1 0").await;
    let foreign = w.photo(&bob, "bob.jpg", "dog @1 0").await;
    w.settle(&models).await;
    assert_eq!(w.fake.looked.load(Ordering::SeqCst), looked);
    let face = |file: Uuid| {
        sqlx::query_as::<_, (Uuid, Option<Uuid>)>(
            "SELECT user_id, person_id FROM faces.faces WHERE file_id = $1",
        )
        .bind(file)
        .fetch_one(w.pool.as_ref())
    };
    assert_eq!(face(copy).await.unwrap(), (alice.id, Some(person)));
    // Bob has the same photo, but not Alice's name for the face.
    assert_eq!(face(foreign).await.unwrap(), (bob.id, None));
    assert!(w.found(&bob, "erika").await.is_empty());

    // Other models: every photo is looked at again, the name stays.
    let models = ModelIds {
        faces: Some("newer".into()),
        ..models
    };
    store::enable(&w.pool, &models).await.unwrap();
    w.settle(&models).await;
    assert!(w.fake.looked.load(Ordering::SeqCst) > looked);
    assert_eq!(face(copy).await.unwrap(), (alice.id, Some(person)));
    w.end().await;
}

#[tokio::test]
async fn an_outage_costs_no_attempt_and_a_broken_photo_is_not_retried() {
    let w = World::new("photo_outage").await;
    let alice = w.account("alice").await;
    let models = w.enable().await;
    let file = w.photo(&alice, "a.jpg", "dog").await;
    w.photo(&alice, "b.jpg", "broken").await;
    w.fake.down.store(true, Ordering::SeqCst);
    assert!(w.indexer.round(&models).await.is_err());
    let attempts: Vec<i32> = sqlx::query_scalar("SELECT attempts FROM inplace.photo_queue")
        .fetch_all(w.pool.as_ref())
        .await
        .unwrap();
    assert_eq!(attempts, [0, 0]);

    w.fake.down.store(false, Ordering::SeqCst);
    sqlx::query("UPDATE inplace.photo_queue SET not_before = now()")
        .execute(w.pool.as_ref())
        .await
        .unwrap();
    w.settle(&models).await;
    assert_eq!(w.tags(file).await, ["Hund"]);
    let p = store::progress(&w.pool).await.unwrap().unwrap();
    assert_eq!((p.waiting, p.analyzed, p.refused), (0, 1, 1));

    // Contents without a file are forgotten.
    sqlx::query("DELETE FROM storage.files")
        .execute(w.pool.as_ref())
        .await
        .unwrap();
    assert_eq!(store::sweep(&w.pool).await.unwrap(), 2);
    w.end().await;
}

/// Caught in review of the queue's design: finishing a job by its file id
/// alone would lose a photo that was replaced while it was looked at.
#[tokio::test]
async fn a_photo_replaced_while_looked_at_stays_queued() {
    let w = World::new("photo_race").await;
    let alice = w.account("alice").await;
    w.enable().await;
    let file = w.photo(&alice, "a.jpg", "dog").await;
    let job = store::claim(&w.pool, 1).await.unwrap().pop().unwrap();
    assert!(store::claim(&w.pool, 1).await.unwrap().is_empty());
    w.overwrite(file, "cat").await;
    store::finish(&w.pool, &job).await.unwrap();
    assert_eq!(w.waiting().await, 1);
    w.end().await;
}
