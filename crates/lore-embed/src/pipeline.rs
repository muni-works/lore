use anyhow::{Context, Result};
use tracing::{info, instrument, warn};

use crate::Embedder;

/// Max chars of body to include in embedding input (title is always full).
/// Shorter = faster batches. Title + first paragraph is enough for semantic matching.
const MAX_BODY_CHARS: usize = 500;

/// Embedding input for an article: title, blank line, the first `max_chars` of
/// body with LaTeX math (`$…$`, `$$…$$`) removed. Equations carry little
/// meaning for a text embedder and would eat the char budget.
pub fn embed_text(title: &str, body: &str, max_chars: usize) -> String {
    let prose = strip_math(body);
    let end = prose.floor_char_boundary(prose.len().min(max_chars));
    format!("{title}\n\n{}", &prose[..end])
}

/// Remove `$…$` and `$$…$$` spans (an escaped `\$` is literal). Unclosed `$` is kept.
pub fn strip_math(s: &str) -> String {
    if !s.contains('$') {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let mut last = 0;
    while i < b.len() {
        if b[i] == b'\\' {
            i += 2;
            continue;
        }
        if b[i] == b'$' {
            let delim = if b.get(i + 1) == Some(&b'$') { 2 } else { 1 };
            let start = i + delim;
            let mut j = start;
            let mut close = None;
            while j < b.len() {
                if b[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if b[j] == b'\n' && delim == 1 {
                    break;
                }
                if b[j] == b'$' && (delim == 1 || b.get(j + 1) == Some(&b'$')) {
                    close = Some(j);
                    break;
                }
                j += 1;
            }
            if let Some(c) = close.filter(|&c| c > start) {
                out.push_str(&s[last..i]);
                i = c + delim;
                last = i;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&s[last.min(s.len())..]);
    // Collapse the gaps left behind.
    out.split('\n').map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join("\n")
}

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
                .map(|(_, title, body)| embed_text(title, body, MAX_BODY_CHARS))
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

#[cfg(test)]
mod math_tests {
    use super::*;

    #[test]
    fn strips_math() {
        assert_eq!(strip_math("energy $E = mc^2$, where E is"), "energy , where E is");
        assert_eq!(strip_math("is\n\n$$F = ma$$\n\nwhere"), "is\n\n\n\nwhere");
        assert_eq!(strip_math("costs $5 and more"), "costs $5 and more");
        assert_eq!(embed_text("T", "a $x$ b", 100), "T\n\na b");
    }
}
