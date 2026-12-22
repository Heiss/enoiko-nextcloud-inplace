//! Pins the seam in `infrastructure/services/blob_handler.rs`: every
//! batched statement locks chunk rows in hash order.
//!
//! Caught by the importer suite: two copies of one file stored at the same
//! time locked the same rows in opposite orders, and one of them failed with
//! "Failed to register chunks: deadlock detected". Two clients uploading the
//! same files hit it just as well. Ordering the INSERTs alone was not enough:
//! CI then caught one against the UPDATE that pins chunks already stored.

use std::sync::Arc;

use bytes::Bytes;
use sqlx::postgres::PgPoolOptions;

use crate::application::ports::blob_storage_ports::BlobStorageBackend;
use crate::infrastructure::services::blob_handler::BlobHandler;
use crate::infrastructure::services::local_blob_backend::LocalBlobBackend;
use crate::integration_test_support::{ensure_clean_test_db, test_db_url};

/// `len` bytes nobody stored before, so every chunk is a new row.
fn fresh(len: usize) -> Vec<u8> {
    let mut out = vec![0; len];
    blake3::Hasher::new()
        .update(uuid::Uuid::new_v4().as_bytes())
        .finalize_xof()
        .fill(&mut out);
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_same_chunks_can_be_stored_at_the_same_time() {
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect(&test_db_url())
        .await
        .expect("connect to test DB — run tests/common/spawn-db.sh first");
    ensure_clean_test_db(&pool).await;
    let pool = Arc::new(pool);
    let dir = tempfile::tempdir().unwrap();
    let backend = Arc::new(LocalBlobBackend::new(&dir.path().join("blobs")));
    backend.initialize().await.unwrap();
    let blobs = Arc::new(BlobHandler::new(backend, pool.clone(), pool));

    for _ in 0..10 {
        let halves = [fresh(8 << 20), fresh(8 << 20)];
        let mut tasks = Vec::new();
        for i in 0..6 {
            // The same chunks, first or second half first.
            let parts = [&halves[i % 2], &halves[1 - i % 2]];
            let content: Vec<_> = parts
                .iter()
                .flat_map(|p| p.chunks(256 * 1024))
                .map(|c| Ok::<_, std::io::Error>(Bytes::copy_from_slice(c)))
                .collect();
            let blobs = blobs.clone();
            tasks.push(tokio::spawn(async move {
                blobs
                    .store_from_stream(futures::stream::iter(content), None)
                    .await
                    .map(|b| b.hash().to_owned())
            }));
        }
        let mut stored = Vec::new();
        for t in tasks {
            stored.push(t.await.unwrap().expect("stored without a deadlock"));
        }
        for hash in stored {
            blobs.release_uncommitted(&hash).await;
        }
    }
}
