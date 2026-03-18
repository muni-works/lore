use anyhow::{Context, Result};
use tracing::{info, instrument, warn};

use crate::Embedder;

/// Max chars of body to include in embedding input (title is always full).
/// Shorter = faster batches. Title + first paragraph is enough for semantic matching.
const MAX_BODY_CHARS: usize = 500;

/// Number of articles per embedding batch (sent to embedder in one request).
const EMBED_BATCH: usize = 256;

/// Number of articles fetched from DB per cursor page.
const DB_BATCH: usize = 1000;

/// Embed all articles that don't yet have an embedding stored.
///
/// Uses rowid-based cursor pagination and batch embedding for scale.
/// Returns the number of newly embedded articles.
#[instrument(skip(db, embedder))]
pub fn embed_missing(db: &lore_db::LoreDb, embedder: &dyn Embedder) -> Result<usize> {
    embed_missing_filtered(db, embedder, None)
}

/// Like `embed_missing` but with optional minimum quality filter.
#[instrument(skip(db, embedder), fields(min_quality))]
pub fn embed_missing_filtered(
    db: &lore_db::LoreDb,
    embedder: &dyn Embedder,
    min_quality: Option<f32>,
) -> Result<usize> {
    let mut count = 0usize;
    let mut last_rowid: i64 = 0;
    let t0 = std::time::Instant::now();

    if let Some(q) = min_quality {
        info!("starting batch embedding pipeline (min quality: {q})");
    } else {
        info!("starting batch embedding pipeline (all articles)");
    }

    db.conn().execute_batch("BEGIN")?;

    loop {
        let (batch, new_rowid) = db
            .fetch_unembedded_batch_filtered(last_rowid, DB_BATCH, min_quality)
            .context("failed to fetch unembedded articles")?;

        if batch.is_empty() {
            break;
        }
        last_rowid = new_rowid;

        // Process in embedding-sized chunks
        for chunk in batch.chunks(EMBED_BATCH) {
            let texts: Vec<String> = chunk
                .iter()
                .map(|(_, title, body)| {
                    let end = body.len().min(MAX_BODY_CHARS);
                    let end = body.floor_char_boundary(end);
                    format!("{title}\n\n{}", &body[..end])
                })
                .collect();

            let embeddings = match embedder.embed_batch(&texts) {
                Ok(e) => e,
                Err(e) => {
                    warn!("batch embed failed, falling back to one-at-a-time: {e}");
                    let mut fallback = Vec::with_capacity(texts.len());
                    for text in &texts {
                        match embedder.embed(text) {
                            Ok(emb) => fallback.push(emb),
                            Err(e2) => {
                                warn!("embed failed: {e2}");
                                fallback.push(vec![]);
                            }
                        }
                    }
                    fallback
                }
            };

            for (i, (slug, _, _)) in chunk.iter().enumerate() {
                if embeddings[i].is_empty() {
                    continue;
                }
                db.upsert_embedding(slug, &embeddings[i])
                    .with_context(|| format!("failed to store embedding for {slug}"))?;
                count += 1;
            }
        }

        // Commit every DB_BATCH articles
        db.conn().execute_batch("COMMIT")?;
        db.conn().execute_batch("BEGIN")?;

        let elapsed = t0.elapsed().as_secs_f64();
        let rate = count as f64 / elapsed;
        info!("embedded {count} articles ({rate:.1}/s, rowid cursor: {last_rowid})");
    }

    db.conn().execute_batch("COMMIT")?;

    let elapsed = t0.elapsed().as_secs_f64();
    info!(
        "embedding done: {count} articles in {elapsed:.0}s ({:.1}/s)",
        count as f64 / elapsed.max(0.001)
    );
    Ok(count)
}
