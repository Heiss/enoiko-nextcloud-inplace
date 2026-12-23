//! Search over the caller's photos: by word (tags, people, file names) and
//! by meaning (the sentence and the photo close together in CLIP's space).
//!
//! The scope is the photo timeline's: the drives the caller can read that
//! are part of the photo index (`storage.caller_accessible_drives`). It is
//! checked by the last query, on every search, whatever the cache holds.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::TryStreamExt;
use moka::future::Cache;
use sqlx::PgPool;
use uuid::Uuid;

use super::analyzer::PhotoAnalyzer;
use super::library;

/// How long a new photo may take to be found by meaning.
const FRESH: Duration = Duration::from_secs(60);
/// Memory for the vectors of the accounts that searched last.
const CACHE_BYTES: u64 = 256 * 1024 * 1024;
/// Least similarity of sentence and photo.
const MIN_SIMILARITY: f32 = 0.24;
/// Photos this much further from the sentence than the best one are not
/// what was asked for.
const BEST_WITHIN: f32 = 0.06;
/// Candidates each of the two searches contributes.
const CANDIDATES: usize = 500;
/// Dampens the lead of the first places when the lists are merged
/// (reciprocal rank fusion's usual constant).
const RANK_OFFSET: f32 = 60.0;
const MAX_WORDS: usize = 8;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Hit {
    pub file_id: Uuid,
    pub name: String,
    pub folder_path: Option<String>,
}

/// Photo contents with their vectors.
type Vectors = Vec<(String, Vec<u8>)>;

pub struct Search {
    pool: Arc<PgPool>,
    analyzer: Arc<dyn PhotoAnalyzer>,
    vectors: Cache<Uuid, Arc<Vectors>>,
    sentences: Cache<String, Arc<Vec<f32>>>,
}

impl Search {
    pub fn new(pool: Arc<PgPool>, analyzer: Arc<dyn PhotoAnalyzer>) -> Self {
        Self {
            pool,
            analyzer,
            vectors: Cache::builder()
                .weigher(|_, v: &Arc<Vectors>| {
                    let bytes: usize = v.iter().map(|(h, e)| h.len() + e.len() + 48).sum();
                    u32::try_from(bytes).unwrap_or(u32::MAX)
                })
                .max_capacity(CACHE_BYTES)
                .time_to_live(FRESH)
                .build(),
            sentences: Cache::new(1_000),
        }
    }

    /// The caller's photos that match `query`, best first.
    pub async fn find(&self, caller: Uuid, query: &str, limit: usize) -> sqlx::Result<Vec<Hit>> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let by_word = self.by_word(caller, query).await?;
        let by_meaning = match self.sentence(query).await {
            Ok(sentence) => {
                let vectors = self.vectors(caller).await?;
                // Milliseconds per 10 000 photos: not on a request thread.
                tokio::task::spawn_blocking(move || nearest(&sentence, &vectors))
                    .await
                    .unwrap_or_default()
            }
            // Words still work without the models.
            Err(e) => {
                tracing::warn!(target: "oxicloud::photos", "search by meaning: {e}");
                Vec::new()
            }
        };
        let hashes: Vec<String> = merge(&[by_word, by_meaning])
            .into_iter()
            .take(limit)
            .collect();
        self.files(caller, &hashes).await
    }

    async fn sentence(&self, query: &str) -> Result<Arc<Vec<f32>>, String> {
        let key = query.to_lowercase();
        if let Some(v) = self.sentences.get(&key).await {
            return Ok(v);
        }
        let vector = self
            .analyzer
            .embed_texts(vec![query.to_owned()])
            .await
            .map_err(|e| e.to_string())?
            .pop()
            .map(Arc::new)
            .ok_or("no vector for the query")?;
        self.sentences.insert(key, vector.clone()).await;
        Ok(vector)
    }

    async fn vectors(&self, caller: Uuid) -> sqlx::Result<Arc<Vectors>> {
        self.vectors
            .try_get_with(caller, async {
                sqlx::query_as::<_, (String, Vec<u8>)>(&format!(
                    "SELECT c.blob_hash, c.embedding
                       FROM inplace.photo_content c, inplace.photo_index i
                      WHERE c.embedding IS NOT NULL AND c.clip_model = i.clip_model
                        AND c.blob_hash IN (
                            SELECT fi.blob_hash FROM storage.files fi
                              JOIN storage.caller_accessible_drives($1, 'include_in_photo_index') d
                                ON d.drive_id = fi.drive_id
                             WHERE NOT fi.is_trashed AND fi.mime_type LIKE 'image/%' {})",
                    library::shown()
                ))
                .bind(caller)
                .fetch(self.pool.as_ref())
                .try_collect::<Vectors>()
                .await
                .map(Arc::new)
            })
            .await
            .map_err(|e: Arc<sqlx::Error>| sqlx::Error::Protocol(e.to_string()))
    }

    /// Contents that match most of the words, those that match more first,
    /// then the newest.
    async fn by_word(&self, caller: Uuid, query: &str) -> sqlx::Result<Vec<String>> {
        let words: Vec<String> = words(query).into_iter().map(like).collect();
        sqlx::query_scalar(&format!(
            "WITH accessible AS MATERIALIZED (
                 SELECT drive_id FROM storage.caller_accessible_drives($1, 'include_in_photo_index')
             ), word AS (
                 SELECT ord, pattern FROM unnest($2::text[]) WITH ORDINALITY AS w(pattern, ord)
             ), hit AS (
                 SELECT o.file_id, w.ord
                   FROM word w
                   JOIN inplace.nc_systemtags t ON LOWER(t.name) LIKE w.pattern AND t.user_visible
                   JOIN inplace.nc_systemtag_objects o ON o.tag_id = t.id AND o.file_id IS NOT NULL
                 UNION
                 SELECT fa.file_id, w.ord
                   FROM word w
                   JOIN faces.persons p ON p.user_id = $1 AND NOT p.is_hidden
                                       AND LOWER(p.display_name) LIKE w.pattern
                   JOIN faces.faces fa ON fa.person_id = p.id AND fa.user_id = $1
                 UNION
                 SELECT f.id, w.ord
                   FROM accessible a
                   JOIN storage.files f ON f.drive_id = a.drive_id
                   JOIN word w ON LOWER(f.name) LIKE w.pattern
                  WHERE NOT f.is_trashed AND f.mime_type LIKE 'image/%'
             )
             SELECT fi.blob_hash::text
               FROM hit h
               JOIN storage.files fi ON fi.id = h.file_id
               JOIN accessible a ON a.drive_id = fi.drive_id
              WHERE NOT fi.is_trashed AND fi.mime_type LIKE 'image/%' {}
              GROUP BY fi.blob_hash
             HAVING 2 * count(DISTINCT h.ord) > cardinality($2)
              ORDER BY count(DISTINCT h.ord) DESC, max(fi.media_sort_date) DESC, fi.blob_hash
              LIMIT $3",
            library::shown()
        ))
        .bind(caller)
        .bind(&words)
        .bind(CANDIDATES as i64)
        .fetch_all(self.pool.as_ref())
        .await
    }

    /// One readable file per content, in the given order.
    async fn files(&self, caller: Uuid, hashes: &[String]) -> sqlx::Result<Vec<Hit>> {
        sqlx::query_as(&format!(
            "SELECT file_id, name, folder_path FROM (
                 SELECT DISTINCT ON (w.ord) w.ord, fi.id AS file_id, fi.name, fo.path AS folder_path
                   FROM unnest($2::text[]) WITH ORDINALITY AS w(hash, ord)
                   JOIN storage.files fi ON fi.blob_hash = w.hash
                   JOIN storage.caller_accessible_drives($1, 'include_in_photo_index') d
                     ON d.drive_id = fi.drive_id
                   LEFT JOIN storage.folders fo ON fo.id = fi.folder_id
                  WHERE NOT fi.is_trashed AND fi.mime_type LIKE 'image/%' {}
                  ORDER BY w.ord, fi.media_sort_date DESC, fi.id
             ) one ORDER BY ord",
            library::shown()
        ))
        .bind(caller)
        .bind(hashes)
        .fetch_all(self.pool.as_ref())
        .await
    }
}

/// The words of a query that say something. Without the others "a person on
/// a snowboard" would find every photo tagged "Telefon".
fn words(query: &str) -> Vec<&str> {
    const FILLERS: [&str; 48] = [
        "a", "am", "an", "and", "at", "auf", "aus", "bei", "bild", "bilder", "by", "das", "dem",
        "den", "der", "des", "die", "ein", "eine", "einem", "einen", "einer", "foto", "fotos",
        "from", "für", "im", "image", "in", "is", "ist", "mit", "neben", "of", "on", "photo",
        "photos", "picture", "pictures", "the", "to", "und", "unter", "vom", "von", "vor", "with",
        "zu",
    ];
    let all = || query.split_whitespace().take(MAX_WORDS);
    let telling: Vec<&str> = all()
        .filter(|w| w.chars().count() > 1 && !FILLERS.contains(&w.to_lowercase().as_str()))
        .collect();
    if telling.is_empty() {
        all().collect()
    } else {
        telling
    }
}

/// A `LIKE` pattern for a word anywhere in lower-cased text.
fn like(word: &str) -> String {
    let mut pattern = String::from("%");
    for c in word.to_lowercase().chars() {
        if matches!(c, '%' | '_' | '\\') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern.push('%');
    pattern
}

fn nearest(sentence: &[f32], vectors: &Vectors) -> Vec<String> {
    let mut near: Vec<(f32, &String)> = vectors
        .iter()
        .filter_map(|(hash, v)| Some((similarity(sentence, v)?, hash)))
        .filter(|(s, _)| *s >= MIN_SIMILARITY)
        .collect();
    near.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    let best = near.first().map_or(0.0, |(s, _)| *s);
    near.into_iter()
        .take_while(|(s, _)| best - s <= BEST_WITHIN)
        .take(CANDIDATES)
        .map(|(_, hash)| hash.clone())
        .collect()
}

/// Reciprocal rank fusion: what both searches find comes first.
fn merge(lists: &[Vec<String>]) -> Vec<String> {
    let mut score: HashMap<&String, f32> = HashMap::new();
    for list in lists {
        for (rank, hash) in list.iter().enumerate() {
            *score.entry(hash).or_default() += 1.0 / (RANK_OFFSET + rank as f32);
        }
    }
    let mut all: Vec<(&String, f32)> = score.into_iter().collect();
    all.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    all.into_iter().map(|(hash, _)| hash.clone()).collect()
}

// ─── stored vectors ──────────────────────────────────────────────────────

/// A vector in a quarter of its size: the length of one step, then one
/// signed byte per number. The error is far below the differences that
/// decide a search.
pub fn pack(v: &[f32]) -> Vec<u8> {
    let largest = v.iter().fold(0.0f32, |m, x| m.max(x.abs()));
    let step = if largest > 0.0 { largest / 127.0 } else { 1.0 };
    let mut out = step.to_le_bytes().to_vec();
    out.extend(v.iter().map(|x| (x / step).round() as i8 as u8));
    out
}

fn parts(packed: &[u8]) -> Option<(f32, &[u8])> {
    let (step, body) = packed.split_first_chunk::<4>()?;
    Some((f32::from_le_bytes(*step), body))
}

pub fn unpack(packed: &[u8]) -> Option<Vec<f32>> {
    let (step, body) = parts(packed)?;
    Some(body.iter().map(|b| f32::from(*b as i8) * step).collect())
}

fn similarity(sentence: &[f32], packed: &[u8]) -> Option<f32> {
    let (step, body) = parts(packed)?;
    (body.len() == sentence.len()).then(|| {
        let dot: f32 = sentence
            .iter()
            .zip(body)
            .map(|(a, b)| a * f32::from(*b as i8))
            .sum();
        dot * step
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(seed: u32) -> Vec<f32> {
        let mut v: Vec<f32> = (0..512u32)
            .map(|i| ((i * 7919 + seed * 104_729) % 2003) as f32 / 1001.0 - 1.0)
            .collect();
        crate::infrastructure::services::face_geometry::l2_normalize(&mut v);
        v
    }

    #[test]
    fn a_packed_vector_measures_the_same() {
        for seed in 1..20 {
            let (a, b) = (unit(seed), unit(seed + 1));
            let exact: f32 = a.iter().zip(&b).map(|(x, y)| x * y).sum();
            assert!((similarity(&a, &pack(&b)).unwrap() - exact).abs() < 2e-3);
            assert_eq!(pack(&b).len(), 516);
        }
        assert_eq!(unpack(&pack(&[0.0, 0.0])).unwrap(), [0.0, 0.0]);
        assert!(similarity(&[1.0], &pack(&[1.0, 2.0])).is_none());
        assert!(similarity(&[1.0], &[1, 2]).is_none());
    }

    #[test]
    fn only_photos_near_the_best_match_are_answers() {
        let at = |s: f32| pack(&[s, (1.0 - s * s).sqrt()]);
        let photos = vec![
            ("far".to_owned(), at(0.23)),
            ("best".to_owned(), at(0.32)),
            ("near".to_owned(), at(0.29)),
            ("other".to_owned(), at(0.1)),
        ];
        assert_eq!(nearest(&[1.0, 0.0], &photos), ["best", "near"]);
        assert!(nearest(&[1.0, 0.0], &photos[3..].to_vec()).is_empty());
    }

    #[test]
    fn what_both_searches_find_comes_first() {
        let list = |s: &str| s.chars().map(String::from).collect::<Vec<_>>();
        assert_eq!(merge(&[list("ab"), list("cb")]), ["b", "a", "c"]);
    }

    // "on" once matched the tag "Telefon", so phones answered a search for
    // a person on a snowboard.
    #[test]
    fn small_words_are_left_out_unless_there_is_nothing_else() {
        assert_eq!(words("a person on a Snowboard"), ["person", "Snowboard"]);
        assert_eq!(words("Fotos von Erika"), ["Erika"]);
        assert_eq!(words("Fotos"), ["Fotos"]);
        assert!(words("  ").is_empty());
    }

    #[test]
    fn a_word_is_matched_literally() {
        assert_eq!(like("50%_Ä\\"), "%50\\%\\_ä\\\\%");
    }
}
