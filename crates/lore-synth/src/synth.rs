use anyhow::{Result, bail};
use chrono::Utc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use lore_core::{Article, ArticleLink, Complexity, LinkRelation, Source, Stage};
use lore_db::LoreDb;
use tracing::instrument;

use crate::constitution::load_constitution;
use crate::llm::{Fatal, LlmClient};

/// Which raw parents to rewrite, and how hard to push the server.
#[derive(Clone, Debug)]
pub struct RunOpts {
    /// Only parents from this source (`wikipedia`, `stackexchange`, ...).
    pub source: Option<String>,
    /// Only parents with `quality >= min_quality`. Also bounds the index walk: without it an
    /// exhausted source would walk the whole unscored tail of 10M rows.
    pub min_quality: f32,
    /// Max parents that get new children this run.
    pub limit: usize,
    /// Parallel requests in flight.
    pub concurrency: usize,
    /// Parent bodies are cut to this many chars before prompting.
    pub max_input_chars: usize,
    /// Stop the run after this many failures in a row (server down, model broken).
    pub max_consecutive_failures: usize,
}

impl Default for RunOpts {
    fn default() -> Self {
        Self {
            source: None,
            min_quality: 0.5,
            limit: 100,
            concurrency: 4,
            max_input_chars: 12_000,
            max_consecutive_failures: 10,
        }
    }
}

/// What a run did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RunStats {
    /// Parents picked (each had at least one missing child).
    pub parents: usize,
    /// Child rows written.
    pub generated: usize,
    /// Child generations that failed and were skipped (retried next run).
    pub failed: usize,
}

const STAGE_QUALITY_INDEX: &str = "idx_articles_stage_quality";

/// Pick raw parents, best `quality` first, that are missing at least one of `suffixes`
/// (`<parent>-<suffix>` children). Walks `idx_articles_stage_quality` with one lazy cursor
/// (slug only), checks children by primary key, stops at `limit`. Never touches
/// `parent_slug` (unindexed) and never scans the table.
pub fn select_parents(db: &LoreDb, opts: &RunOpts, suffixes: &[&str]) -> Result<Vec<String>> {
    let conn = db.conn();
    let has_index: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name=?1)",
        [STAGE_QUALITY_INDEX],
        |r| r.get(0),
    )?;
    if !has_index {
        bail!(
            "{STAGE_QUALITY_INDEX} is missing; create it first (one-off, slow on a big db): \
             CREATE INDEX {STAGE_QUALITY_INDEX} ON articles(stage, quality DESC)"
        );
    }
    let sql = format!(
        "SELECT slug FROM articles INDEXED BY {STAGE_QUALITY_INDEX}
         WHERE stage = 'raw' AND quality >= ?1 {}
         ORDER BY quality DESC",
        if opts.source.is_some() { "AND source = ?2" } else { "" }
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = match &opts.source {
        Some(src) => stmt.query(rusqlite::params![opts.min_quality, src])?,
        None => stmt.query(rusqlite::params![opts.min_quality])?,
    };
    let mut out = Vec::new();
    while out.len() < opts.limit {
        let Some(row) = rows.next()? else { break };
        let slug: String = row.get(0)?;
        let mut missing = false;
        for suf in suffixes {
            if !db.article_exists(&format!("{slug}-{suf}"))? {
                missing = true;
                break;
            }
        }
        if missing {
            out.push(slug);
        }
    }
    Ok(out)
}

/// One child to generate.
struct Job {
    parent: Arc<Article>,
    level: usize,
}

/// A child kind: slug suffix, stage, complexity, instruction.
struct Kind {
    suffix: &'static str,
    stage: Stage,
    complexity: Option<Complexity>,
    instruction: &'static str,
}

const OUTPUT_RULE: &str = "Write only the article text: no preamble, no notes about the rewrite.";

const COMPRESSED: [Kind; 1] = [Kind {
    suffix: "compressed",
    stage: Stage::Compressed,
    complexity: None,
    instruction: "Distill this document to its core knowledge. Extract the key insights, \
         principles, and facts. Write as a dense, clear textbook paragraph. Remove \
         methodology details, citations, and boilerplate. Keep equations and worked \
         examples.",
}];

const LEVELS: [Kind; 3] = [
    Kind {
        suffix: "intro",
        stage: Stage::Leveled,
        complexity: Some(Complexity::Intro),
        instruction: "Explain this to a curious high school student. Use analogies and everyday language.",
    },
    Kind {
        suffix: "intermediate",
        stage: Stage::Leveled,
        complexity: Some(Complexity::Intermediate),
        instruction: "Explain at undergraduate level. Include key equations with intuition.",
    },
    Kind {
        suffix: "expert",
        stage: Stage::Leveled,
        complexity: Some(Complexity::Expert),
        instruction: "Full rigor. Assume graduate-level domain knowledge. Include derivations.",
    },
];

fn truncate_chars(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// Generate the missing children of the selected parents. Workers call the LLM; this thread
/// is the only writer, committing each child as it lands, so a killed run loses at most the
/// in-flight requests and the next run picks up where it stopped.
fn run(db: &LoreDb, llm: &dyn LlmClient, opts: &RunOpts, kinds: &[Kind]) -> Result<RunStats> {
    let suffixes: Vec<&str> = kinds.iter().map(|k| k.suffix).collect();
    let parents = select_parents(db, opts, &suffixes)?;
    let mut stats = RunStats { parents: parents.len(), ..Default::default() };

    let mut jobs = Vec::new();
    for slug in &parents {
        let Some(a) = db.get_article(slug)? else { continue };
        let a = Arc::new(a);
        for (i, k) in kinds.iter().enumerate() {
            if !db.article_exists(&format!("{}-{}", a.slug, k.suffix))? {
                jobs.push(Job { parent: a.clone(), level: i });
            }
        }
    }
    tracing::info!(parents = parents.len(), jobs = jobs.len(), "synth run starting");

    let constitution = load_constitution();
    let queue = Mutex::new(jobs.into_iter());
    let stop = AtomicBool::new(false);
    let (tx, rx) = mpsc::channel::<(Job, Result<String>)>();
    let mut fatal: Option<anyhow::Error> = None;

    thread::scope(|s| -> Result<()> {
        for _ in 0..opts.concurrency.max(1) {
            let tx = tx.clone();
            let (queue, stop, constitution) = (&queue, &stop, &constitution);
            s.spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let Some(job) = queue.lock().unwrap_or_else(|e| e.into_inner()).next() else {
                        break;
                    };
                    let k = &kinds[job.level];
                    let prompt = format!(
                        "{}\n{OUTPUT_RULE}\n\n---\n\n{}",
                        k.instruction,
                        truncate_chars(&job.parent.body, opts.max_input_chars)
                    );
                    let out = llm.generate(constitution, &prompt);
                    if tx.send((job, out)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);

        let mut streak = 0;
        for (job, out) in rx {
            let k = &kinds[job.level];
            let p = &job.parent;
            let body = match out {
                Ok(b) => b,
                Err(e) => {
                    stats.failed += 1;
                    streak += 1;
                    tracing::warn!(slug = %p.slug, level = k.suffix, "generation failed: {e:#}");
                    if e.downcast_ref::<Fatal>().is_some() || streak >= opts.max_consecutive_failures {
                        stop.store(true, Ordering::Relaxed);
                        if fatal.is_none() {
                            fatal = Some(e.context(format!("stopping after {streak} failure(s) in a row")));
                        }
                    }
                    continue;
                }
            };
            streak = 0;
            let out_slug = format!("{}-{}", p.slug, k.suffix);
            db.upsert_article(&Article {
                slug: out_slug.clone(),
                title: format!("{} ({})", p.title, k.suffix),
                body,
                stage: k.stage,
                source: p.source.clone(),
                parent_slug: Some(p.slug.clone()),
                parent2_slug: None,
                complexity: k.complexity,
                domains: p.domains.clone(),
                quality: None,
                tokens: None,
                created_at: Utc::now(),
            })?;
            if k.stage == Stage::Compressed {
                db.insert_link(&ArticleLink {
                    src_slug: out_slug.clone(),
                    dst_slug: p.slug.clone(),
                    relation: LinkRelation::Simplifies,
                })?;
            }
            stats.generated += 1;
            tracing::info!(slug = %out_slug, generated = stats.generated, "child written");
        }
        Ok(())
    })?;

    // Levels links between whatever siblings exist now.
    if kinds.len() > 1 {
        for slug in &parents {
            let mut have = Vec::new();
            for k in kinds {
                let c = format!("{slug}-{}", k.suffix);
                if db.article_exists(&c)? {
                    have.push(c);
                }
            }
            for i in 0..have.len() {
                for j in (i + 1)..have.len() {
                    db.insert_link(&ArticleLink {
                        src_slug: have[i].clone(),
                        dst_slug: have[j].clone(),
                        relation: LinkRelation::Levels,
                    })?;
                }
            }
        }
    }

    match fatal {
        Some(e) => Err(e.context(format!("partial run: {stats:?}"))),
        None => Ok(stats),
    }
}

/// Synthesize compressed (Core) rewrites: `<parent>-compressed`, stage `compressed`.
#[instrument(skip(db, llm))]
pub fn synthesize_compressed(db: &LoreDb, llm: &dyn LlmClient, opts: &RunOpts) -> Result<RunStats> {
    run(db, llm, opts, &COMPRESSED)
}

/// Synthesize leveled rewrites: `<parent>-intro`, `-intermediate`, `-expert`, stage
/// `leveled`. Only raw parents (a compressed parent would give `foo-compressed-intro`,
/// which the reader's level switcher never finds).
#[instrument(skip(db, llm))]
pub fn synthesize_leveled(db: &LoreDb, llm: &dyn LlmClient, opts: &RunOpts) -> Result<RunStats> {
    run(db, llm, opts, &LEVELS)
}

/// Synthesize dreamed (cross-domain) articles by bridging embedding neighbors
/// from different domains.
///
/// Returns the number of articles generated.
#[instrument(skip(db, llm), fields(limit))]
pub fn synthesize_dreamed(
    db: &LoreDb,
    llm: &dyn LlmClient,
    limit: usize,
) -> Result<usize> {
    let constitution = load_constitution();
    let embeddings = db.all_embeddings()?;

    if embeddings.len() < 2 {
        tracing::warn!("need at least 2 embeddings for dreamed synthesis");
        return Ok(0);
    }

    // Build lookup: slug -> (embedding, domains)
    let mut slug_data: Vec<(String, Vec<f32>, Vec<String>)> = Vec::new();
    for (slug, emb) in &embeddings {
        if let Some(article) = db.get_article(slug)? {
            slug_data.push((slug.clone(), emb.clone(), article.domains.clone()));
        }
    }

    // Find cross-domain pairs via nearest neighbor in a different domain
    let mut pairs: Vec<(usize, usize, f32)> = Vec::new();

    for (i, (_, emb_a, domains_a)) in slug_data.iter().enumerate() {
        let mut best_j = None;
        let mut best_sim = f32::NEG_INFINITY;

        for (j, (_, emb_b, domains_b)) in slug_data.iter().enumerate() {
            if i == j {
                continue;
            }
            // Different domain check: no overlap
            let same_domain = domains_a.iter().any(|d| domains_b.contains(d));
            if same_domain && !domains_a.is_empty() && !domains_b.is_empty() {
                continue;
            }
            let sim = cosine_similarity(emb_a, emb_b);
            if sim > best_sim {
                best_sim = sim;
                best_j = Some(j);
            }
        }

        if let Some(j) = best_j {
            // Deduplicate: only keep (min, max) pairs
            let (a, b) = if i < j { (i, j) } else { (j, i) };
            pairs.push((a, b, best_sim));
        }
    }

    // Deduplicate and sort by similarity descending
    pairs.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
    pairs.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);

    let mut count = 0;

    for (idx_a, idx_b, _sim) in pairs.iter().take(limit) {
        let (slug_a, _, domains_a) = &slug_data[*idx_a];
        let (slug_b, _, domains_b) = &slug_data[*idx_b];

        let mut out_slug = format!("{}-x-{}", slug_a, slug_b);
        out_slug.truncate(80);

        if db.article_exists(&out_slug)? {
            tracing::debug!(slug = %out_slug, "already exists, skipping");
            continue;
        }

        let article_a = match db.get_article(slug_a)? {
            Some(a) => a,
            None => continue,
        };
        let article_b = match db.get_article(slug_b)? {
            Some(a) => a,
            None => continue,
        };

        let domain_a = domains_a.first().map(|s| s.as_str()).unwrap_or("general");
        let domain_b = domains_b.first().map(|s| s.as_str()).unwrap_or("general");

        let first_500_a = first_n_words(&article_a.body, 500);
        let first_500_b = first_n_words(&article_b.body, 500);

        let prompt = format!(
            "You are given two articles from different fields.\n\n\
             Article A ({domain_a}): {title_a}\n{body_a}\n\n\
             Article B ({domain_b}): {title_b}\n{body_b}\n\n\
             Explain the deep connection between these topics. How does understanding one \
             inform the other? Write a new article that bridges both fields.",
            domain_a = domain_a,
            title_a = article_a.title,
            body_a = first_500_a,
            domain_b = domain_b,
            title_b = article_b.title,
            body_b = first_500_b,
        );

        tracing::info!(slug_a = %slug_a, slug_b = %slug_b, "dreaming cross-domain article");
        let body = llm.generate(&constitution, &prompt)?;

        let dreamed = Article {
            slug: out_slug.clone(),
            title: format!("{} x {}", article_a.title, article_b.title),
            body,
            stage: Stage::Dreamed,
            source: Source::Other("dreamed".into()),
            parent_slug: Some(slug_a.clone()),
            parent2_slug: Some(slug_b.clone()),
            complexity: None,
            domains: {
                let mut d = domains_a.clone();
                d.extend(domains_b.iter().cloned());
                d.sort();
                d.dedup();
                d
            },
            quality: None,
            tokens: None,
            created_at: Utc::now(),
        };

        db.upsert_article(&dreamed)?;
        db.insert_link(&ArticleLink {
            src_slug: out_slug.clone(),
            dst_slug: slug_a.clone(),
            relation: LinkRelation::DreamsFrom,
        })?;
        db.insert_link(&ArticleLink {
            src_slug: out_slug,
            dst_slug: slug_b.clone(),
            relation: LinkRelation::DreamsFrom,
        })?;

        count += 1;
        tracing::info!(count, "dreamed article generated");
    }

    Ok(count)
}

fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
    let norm_a: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let norm_b: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm_a == 0.0 || norm_b == 0.0 {
        return 0.0;
    }
    dot / (norm_a * norm_b)
}

fn first_n_words(text: &str, n: usize) -> String {
    let words: Vec<&str> = text.split_whitespace().take(n).collect();
    words.join(" ")
}
