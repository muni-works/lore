//! `lore-gtok`: export the corpus as a GTOK token cache (gaia's mmap'd format).
//! Was `lore export --format gtok`; split out so the main build has no private deps.

use clap::Parser;

#[derive(Parser)]
struct Args {
    /// lore.db to read (opened read-only).
    #[arg(long, default_value = "data/lore.db")]
    db: String,
    /// Output .tokens file.
    #[arg(long, short)]
    output: String,
    /// Stages to include (comma-separated: raw,compressed,dreamed,leveled). Default: all.
    #[arg(long)]
    stages: Option<String>,
    /// Minimum quality score (0.0-1.0).
    #[arg(long)]
    min_quality: Option<f32>,
    /// Trained BPE tokenizer JSON.
    #[arg(long, default_value = "~/.gaia/corpus/tokenizer.json")]
    bpe: String,
}

fn main() -> anyhow::Result<()> {
    let a = Args::parse();
    let stages = parse_stages(a.stages.as_deref())?;
    let db = lore_db::LoreDb::open_readonly(&a.db)?;
    export_gtok(&db, &a.output, &stages, a.min_quality, &a.bpe)
}

fn parse_stages(input: Option<&str>) -> anyhow::Result<Vec<lore_core::Stage>> {
    use lore_core::Stage::*;
    let Some(s) = input else { return Ok(vec![Raw, Compressed, Dreamed, Leveled]) };
    s.split(',')
        .map(|n| match n.trim() {
            "raw" => Ok(Raw),
            "compressed" => Ok(Compressed),
            "dreamed" => Ok(Dreamed),
            "leveled" => Ok(Leveled),
            other => anyhow::bail!("unknown stage: {other}"),
        })
        .collect()
}

fn export_gtok(
    db: &lore_db::LoreDb,
    output: &str,
    stages: &[lore_core::Stage],
    min_quality: Option<f32>,
    bpe_path: &str,
) -> anyhow::Result<()> {
    use std::io::{Seek, SeekFrom, Write};

    // Expand ~ in bpe_path
    let expanded = if bpe_path.starts_with("~/") {
        std::env::var("HOME")
            .map(|h| format!("{h}/{}", &bpe_path[2..]))
            .unwrap_or_else(|_| bpe_path.to_string())
    } else {
        bpe_path.to_string()
    };

    // Load trained BPE tokenizer
    let json = std::fs::read_to_string(&expanded)
        .map_err(|e| anyhow::anyhow!("failed to read BPE tokenizer at {expanded}: {e}"))?;
    let bpe: gaia_tokenizer::bpe::BpeTokenizer = serde_json::from_str(&json)
        .map_err(|e| anyhow::anyhow!("failed to parse BPE tokenizer: {e}"))?;
    let tokenizer = gaia_tokenizer::GaiaTokenizer::with_bpe(bpe);
    let bpe_vocab = tokenizer.bpe().vocab_size() as u32;

    println!(
        "loaded BPE tokenizer ({} merges) from {expanded}",
        bpe_vocab.saturating_sub(256)
    );

    use rayon::prelude::*;

    // GTOK v2 header: "GTOK" + version(u32) + bpe_vocab(u32) + token_count(u64) = 20 bytes
    let file = std::fs::File::create(output)?;
    let mut writer = std::io::BufWriter::with_capacity(8 * 1024 * 1024, file);
    writer.write_all(b"GTOK")?;
    writer.write_all(&2u32.to_le_bytes())?;
    writer.write_all(&bpe_vocab.to_le_bytes())?;
    writer.write_all(&0u64.to_le_bytes())?; // placeholder, filled at end

    let mut total_tokens: u64 = 0;
    let mut article_count: u64 = 0;
    let t0 = std::time::Instant::now();
    let batch_size = 10_000;
    let mut last_rowid: i64 = 0;

    loop {
        // Fetch batch from SQLite using fast rowid cursor
        let (bodies, new_rowid) = db.fetch_article_bodies_batch(
            stages,
            min_quality,
            last_rowid,
            batch_size,
        )?;

        if bodies.is_empty() {
            break;
        }

        last_rowid = new_rowid;

        // Parallel tokenize with rayon
        // Cap body at 500KB to avoid pathological BPE merge loops on huge articles
        let tokenized: Vec<Vec<u32>> = bodies
            .par_iter()
            .filter_map(|body| {
                let body = body.trim();
                if body.is_empty() {
                    return None;
                }
                let body = if body.len() > 500_000 {
                    &body[..body.floor_char_boundary(500_000)]
                } else {
                    body
                };
                let mut toks = Vec::with_capacity(body.len() / 3);
                toks.push(gaia_tokenizer::special::BOS);
                toks.extend(tokenizer.encode(body));
                toks.push(gaia_tokenizer::special::EOS);
                Some(toks)
            })
            .collect();

        // Write batch to disk
        for toks in &tokenized {
            let buf = unsafe {
                std::slice::from_raw_parts(toks.as_ptr() as *const u8, toks.len() * 4)
            };
            writer.write_all(buf)?;
            total_tokens += toks.len() as u64;
        }

        article_count += tokenized.len() as u64;

        let elapsed = t0.elapsed().as_secs_f64();
        let rate = article_count as f64 / elapsed;
        eprintln!(
            "  {} articles | {:.2}B tokens | {:.0} articles/s | ETA {:.0}m",
            article_count,
            total_tokens as f64 / 1e9,
            rate,
            // rough ETA based on 10M total
            (10_000_000.0 - article_count as f64) / rate / 60.0,
        );
    }

    // Flush BufWriter, get inner file back for seek
    let mut file = writer.into_inner()?;
    file.seek(SeekFrom::Start(12))?;
    file.write_all(&total_tokens.to_le_bytes())?;
    file.sync_all()?;

    let file_mb = (20 + total_tokens * 4) as f64 / (1024.0 * 1024.0);
    println!(
        "exported {} articles → {:.2}B tokens ({:.0} MB) in {:.1}s",
        article_count,
        total_tokens as f64 / 1e9,
        file_mb,
        t0.elapsed().as_secs_f64(),
    );
    Ok(())
}
