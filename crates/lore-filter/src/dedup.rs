//! Semantic deduplication via random-projection LSH.
//!
//! Projects embeddings onto random hyperplanes to produce binary hashes,
//! then does pairwise comparison only within hash buckets. Scales to millions
//! of embeddings where brute-force O(n²) would be infeasible.

use anyhow::Result;
use lore_embed::similarity::cosine_similarity;
use rusqlite::params;
use std::collections::{HashMap, HashSet};
use tracing::{info, instrument};

/// Default similarity threshold — articles above this are considered duplicates.
const DEFAULT_THRESHOLD: f32 = 0.95;

/// Number of random hyperplanes for LSH. More planes = fewer false positives but
/// more false negatives. 16 planes = 65536 possible buckets.
const NUM_PLANES: usize = 16;

/// Number of LSH rounds with different random projections to reduce false negatives.
const NUM_ROUNDS: usize = 4;

/// Embedding dimension.
const DIMS: usize = 768;

/// Max bucket size before we skip (protects against degenerate hash collisions).
const MAX_BUCKET: usize = 5000;

/// Seed multiplier for LSH rounds (Knuth's multiplicative hash constant).
const LSH_SEED_MULT: u64 = 0x517cc1b727220a95;

/// Generate a deterministic pseudo-random hyperplane from a seed.
fn make_plane(seed: u64) -> Vec<f32> {
    // Simple xorshift64 PRNG for reproducibility (wrapping ops to avoid overflow)
    let mut state = seed | 1; // ensure non-zero
    (0..DIMS)
        .map(|_| {
            state ^= state.wrapping_shl(13);
            state ^= state.wrapping_shr(7);
            state ^= state.wrapping_shl(17);
            // Map to [-1, 1]
            ((state as f32) / (u64::MAX as f32)) * 2.0 - 1.0
        })
        .collect()
}

/// Compute LSH hash for an embedding given a set of hyperplanes.
fn lsh_hash(embedding: &[f32], planes: &[Vec<f32>]) -> u64 {
    let mut hash: u64 = 0;
    for (i, plane) in planes.iter().enumerate() {
        let dot: f32 = embedding.iter().zip(plane.iter()).map(|(a, b)| a * b).sum();
        if dot >= 0.0 {
            hash |= 1 << i;
        }
    }
    hash
}

/// Run semantic dedup across all embedded articles using LSH.
///
/// For each duplicate pair, keeps the article with higher quality (or longer body)
/// and sets the other's quality to 0.0. Returns the number of articles marked as dupes.
#[instrument(skip(db))]
pub fn dedup_all(db: &lore_db::LoreDb, threshold: Option<f32>) -> Result<usize> {
    let threshold = threshold.unwrap_or(DEFAULT_THRESHOLD);
    let conn = db.conn();

    let total: i64 = conn.query_row(
        "SELECT COUNT(*) FROM article_embeddings",
        [],
        |r| r.get(0),
    )?;

    info!("dedup: {total} embeddings, threshold {threshold}, {NUM_ROUNDS} LSH rounds × {NUM_PLANES} planes");

    if total == 0 {
        return Ok(0);
    }

    // Load all embeddings — at 768 × 4 bytes × 1.1M = ~3.4 GB, fits in RAM
    info!("loading embeddings...");
    let embeddings = db.all_embeddings()?;
    let n = embeddings.len();
    info!("loaded {n} embeddings ({:.1} GB)", n as f64 * DIMS as f64 * 4.0 / 1e9);

    // Build quality/length lookup
    info!("loading quality metadata...");
    let mut quality_map: HashMap<String, (f32, usize)> = HashMap::with_capacity(n);
    {
        let mut stmt = conn.prepare(
            "SELECT slug, COALESCE(quality, 0.5), LENGTH(body) FROM articles
             WHERE slug IN (SELECT slug FROM article_embeddings)",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let slug: String = row.get(0)?;
            let quality: f64 = row.get(1)?;
            let body_len: i64 = row.get(2)?;
            quality_map.insert(slug, (quality as f32, body_len as usize));
        }
    }
    info!("loaded quality for {} articles", quality_map.len());

    // Collect candidate pairs across multiple LSH rounds
    let mut candidate_pairs: HashSet<(usize, usize)> = HashSet::new();
    let t0 = std::time::Instant::now();

    for round in 0..NUM_ROUNDS {
        let base_seed = (round as u64 + 1).wrapping_mul(LSH_SEED_MULT);
        let planes: Vec<Vec<f32>> = (0..NUM_PLANES)
            .map(|i| make_plane(base_seed.wrapping_add(i as u64)))
            .collect();

        // Hash all embeddings into buckets
        let mut buckets: HashMap<u64, Vec<usize>> = HashMap::new();
        for (idx, (_slug, emb)) in embeddings.iter().enumerate() {
            let h = lsh_hash(emb, &planes);
            buckets.entry(h).or_default().push(idx);
        }

        let non_trivial = buckets.values().filter(|b| b.len() > 1).count();
        let max_bucket_size = buckets.values().map(|b| b.len()).max().unwrap_or(0);
        info!(
            "LSH round {}: {} buckets with >1 entry, max bucket size {}, {} candidates so far",
            round, non_trivial, max_bucket_size, candidate_pairs.len()
        );

        // Generate pairs from buckets
        for bucket in buckets.values() {
            if bucket.len() < 2 || bucket.len() > MAX_BUCKET {
                continue;
            }
            for i in 0..bucket.len() {
                for j in (i + 1)..bucket.len() {
                    let a = bucket[i].min(bucket[j]);
                    let b = bucket[i].max(bucket[j]);
                    candidate_pairs.insert((a, b));
                }
            }
        }
    }

    info!(
        "LSH produced {} candidate pairs in {:.1}s",
        candidate_pairs.len(),
        t0.elapsed().as_secs_f64()
    );

    // Now do exact cosine similarity on candidate pairs
    let mut marked = 0usize;
    let mut pairs_found = 0usize;
    let mut already_marked: HashSet<usize> = HashSet::new();
    let mut checked = 0usize;

    conn.execute_batch("BEGIN")?;

    for &(i, j) in &candidate_pairs {
        if already_marked.contains(&i) || already_marked.contains(&j) {
            continue;
        }

        let sim = cosine_similarity(&embeddings[i].1, &embeddings[j].1);
        checked += 1;

        if sim >= threshold {
            pairs_found += 1;

            let (q_i, len_i) = quality_map.get(&embeddings[i].0).copied().unwrap_or((0.5, 0));
            let (q_j, len_j) = quality_map.get(&embeddings[j].0).copied().unwrap_or((0.5, 0));

            let (mark_idx, mark_slug) = if q_i > q_j {
                (j, &embeddings[j].0)
            } else if q_j > q_i {
                (i, &embeddings[i].0)
            } else if len_i >= len_j {
                (j, &embeddings[j].0)
            } else {
                (i, &embeddings[i].0)
            };

            conn.execute(
                "UPDATE articles SET quality = 0.0 WHERE slug = ?1 AND (quality IS NULL OR quality > 0.0)",
                params![mark_slug],
            )?;
            already_marked.insert(mark_idx);
            marked += 1;
        }

        if checked % 100_000 == 0 && checked > 0 {
            info!("dedup: checked {checked}/{} pairs, {pairs_found} dupes, {marked} marked", candidate_pairs.len());
        }
    }

    conn.execute_batch("COMMIT")?;

    let elapsed = t0.elapsed().as_secs_f64();
    info!(
        "dedup done in {elapsed:.1}s: checked {} pairs, found {pairs_found} duplicates, marked {marked} articles (quality → 0.0)",
        candidate_pairs.len()
    );
    Ok(marked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lsh_hash_deterministic() {
        let planes: Vec<Vec<f32>> = (0..NUM_PLANES).map(|i| make_plane(i as u64 + 1)).collect();
        let emb: Vec<f32> = (0..768).map(|i| (i as f32 * 0.01).sin()).collect();
        let h1 = lsh_hash(&emb, &planes);
        let h2 = lsh_hash(&emb, &planes);
        assert_eq!(h1, h2);
    }

    #[test]
    fn similar_vectors_same_hash() {
        let planes: Vec<Vec<f32>> = (0..8).map(|i| make_plane(i as u64 + 1)).collect();
        let emb_a: Vec<f32> = (0..768).map(|i| (i as f32 * 0.01).sin()).collect();
        let mut emb_b = emb_a.clone();
        emb_b[0] += 0.001;
        // Very similar vectors should usually hash the same
        let h_a = lsh_hash(&emb_a, &planes);
        let h_b = lsh_hash(&emb_b, &planes);
        assert_eq!(h_a, h_b);
    }

    #[test]
    fn dedup_marks_lower_quality() {
        let db = lore_db::LoreDb::open_memory().unwrap();
        let now = chrono::Utc::now();

        for (slug, quality) in [("art-a", 0.9), ("art-b", 0.3)] {
            db.upsert_article(&lore_core::Article {
                slug: slug.into(),
                title: slug.into(),
                body: "x".repeat(200),
                stage: lore_core::Stage::Raw,
                source: lore_core::Source::Arxiv,
                parent_slug: None,
                parent2_slug: None,
                complexity: None,
                domains: vec![],
                quality: Some(quality),
                tokens: None,
                created_at: now,
            })
            .unwrap();
        }

        // Nearly identical embeddings
        let emb_a: Vec<f32> = (0..768).map(|i| (i as f32 * 0.01).sin()).collect();
        let mut emb_b = emb_a.clone();
        emb_b[0] += 0.001;

        db.upsert_embedding("art-a", &emb_a).unwrap();
        db.upsert_embedding("art-b", &emb_b).unwrap();

        let marked = dedup_all(&db, Some(0.99)).unwrap();
        assert_eq!(marked, 1);

        let b = db.get_article("art-b").unwrap().unwrap();
        assert_eq!(b.quality, Some(0.0));

        let a = db.get_article("art-a").unwrap().unwrap();
        assert!((a.quality.unwrap() - 0.9).abs() < 0.01);
    }
}
