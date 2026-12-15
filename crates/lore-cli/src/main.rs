mod export;
mod job;
mod telemetry;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "lore", about = "An open corpus of engineering and science knowledge.")]
struct Cli {
    /// Path to the lore database.
    #[arg(long, default_value = "data/lore.db")]
    db: String,

    /// Run in foreground (don't daemonize).
    #[arg(long)]
    foreground: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Collect raw documents from a source.
    Collect {
        /// Source name: arxiv, gaia
        source: String,
        /// Maximum articles to collect.
        #[arg(long)]
        limit: Option<usize>,
        /// Path to gaia corpus directory (for gaia source).
        #[arg(long)]
        corpus_dir: Option<String>,
    },
    /// Build the flat semantic-search vector store from an OpenAI-compatible
    /// embeddings server (tang). Resumable: continues after the last rowid.
    VecBuild {
        /// Embeddings server base URL.
        #[arg(long, default_value = "http://localhost:8093")]
        url: String,
        /// Model name sent to the server.
        #[arg(long, default_value = "Qwen/Qwen3-Embedding-0.6B")]
        model: String,
        /// Output dimensions (MRL truncation), multiple of 64.
        #[arg(long, default_value = "512")]
        dims: usize,
        /// Store directory.
        #[arg(long, default_value = "data/vec")]
        out: String,
        /// Articles per request.
        #[arg(long, default_value = "64")]
        batch: usize,
        /// Requests in flight.
        #[arg(long, default_value = "2")]
        concurrency: usize,
        /// Characters of title + lead to embed.
        #[arg(long, default_value = "600")]
        chars: usize,
        /// Stop after this many new vectors.
        #[arg(long)]
        limit: Option<u64>,
    },
    /// Embed all articles without embeddings.
    Embed {
        /// Minimum quality score to embed (skip low-quality articles).
        #[arg(long)]
        min_quality: Option<f32>,
        /// Backend: "ollama" (default) or "tei" (HuggingFace TEI on :8090).
        #[arg(long, default_value = "ollama")]
        backend: String,
    },
    /// Score and classify articles.
    Filter {
        #[command(subcommand)]
        action: FilterAction,
    },
    /// Compute article-to-article links via embedding similarity.
    Link {
        /// Similarity threshold (0.0 - 1.0).
        #[arg(long, default_value = "0.8")]
        threshold: f32,
        /// Max neighbors per article.
        #[arg(long, default_value = "5")]
        k: usize,
    },
    /// Synthesize new articles from raw sources.
    Synth {
        #[command(subcommand)]
        action: SynthAction,
    },
    /// Export corpus for training (see README "Export").
    Export {
        /// Output format: gtok, corpus, jsonl, txt
        #[arg(long, default_value = "gtok")]
        format: String,
        /// Output path.
        #[arg(long, short)]
        output: String,
        /// Minimum quality score (0.0-1.0). Articles below this are excluded.
        #[arg(long)]
        min_quality: Option<f32>,
        /// Stages to include (comma-separated). Default: all.
        #[arg(long)]
        stages: Option<String>,
        /// Path to trained BPE tokenizer JSON (for gtok format).
        #[arg(long, default_value = "~/.gaia/corpus/tokenizer.json")]
        bpe: String,
        /// Sources to include (comma-separated). Default: all. (jsonl/txt/pairs)
        #[arg(long)]
        sources: Option<String>,
        /// License allow list (comma-separated identifiers). Default: all. (jsonl/txt/pairs)
        #[arg(long)]
        licenses: Option<String>,
        /// Fraction of article families assigned to the val split (by slug hash).
        #[arg(long, default_value = "0.01")]
        val_frac: f64,
        /// Write `<out>.train.jsonl` and `<out>.val.jsonl` instead of one file.
        #[arg(long)]
        split_files: bool,
        /// Emit (original, rewritten, level) pairs for compressed/leveled rewrites (jsonl).
        #[arg(long)]
        pairs: bool,
        /// Stop after this many records. (jsonl/txt/pairs)
        #[arg(long)]
        limit: Option<u64>,
    },
    /// MCP server on stdin/stdout, for local agents (Claude Code, Claude
    /// Desktop…). `lore serve` also serves MCP over HTTP at /mcp.
    Mcp,
    /// Start local development server.
    Serve {
        #[arg(long, default_value = "3000")]
        port: u16,
    },
    /// Publish static site.
    Publish {
        /// Output directory.
        #[arg(long, short)]
        output: String,
    },
    /// Show corpus statistics.
    Stats,
    /// Precompute a popularity prior for search: distinct in-links per article
    /// from links.db, written to a separate rank.db (`indeg(dst, n)`).
    /// Reads links.db read-only; builds `<out>.tmp` and renames when done.
    LinksRank {
        #[arg(long, default_value = "data/links.db")]
        links: String,
        #[arg(long, default_value = "data/rank.db")]
        out: String,
    },
    /// Build spell.db for "did you mean" corrections: slug words weighted by
    /// in-degree, from rank.db (read-only; seconds). Builds `<out>.tmp` and
    /// renames when done. Served when found at `LORE_SPELL_DB` or next to lore.db.
    SpellBuild {
        #[arg(long, default_value = "data/rank.db")]
        rank: String,
        #[arg(long, default_value = "data/spell.db")]
        out: String,
    },
    /// Recover wikilinks from the Wikipedia dump into a separate links.db.
    /// Reads lore.db read-only; never touches article bodies. Restartable from
    /// scratch: builds `<out>.tmp` and renames it only after a complete pass.
    /// Wikidata JSON dump (latest-all.json[.bz2]) into a separate wikidata.db:
    /// English labels/descriptions/aliases, P31/P279 and whitelisted typed
    /// claims, enwiki sitelinks. Streaming, bounded channels, batched commits.
    /// Builds `<out>.tmp`, renames when complete. Never touches lore.db.
    WikidataBuild {
        #[arg(long, default_value = "~/lore-sources/wikidata/latest-all.json.bz2")]
        dump: String,
        #[arg(long, default_value = "wikidata.db")]
        out: String,
        /// lbzip2 decompression threads.
        #[arg(long, default_value = "6")]
        threads: usize,
        /// JSON parse workers.
        #[arg(long, default_value = "6")]
        workers: usize,
        /// Stop after this many dump lines (dry run; output left as <out>.tmp).
        #[arg(long)]
        limit_lines: Option<u64>,
    },
    /// Map lore's Wikipedia articles to QIDs via enwiki sitelinks: writes
    /// `article_qid(slug, qid)` into wikidata.db. Reads lore.db read-only.
    WikidataJoin {
        #[arg(long, default_value = "wikidata.db")]
        wikidata: String,
    },
    LinksBuild {
        /// MediaWiki XML dump (.xml or .xml.bz2; bz2 is piped through lbzip2).
        #[arg(long, default_value = "~/.gaia/corpus/enwiki-latest-pages-articles.xml.bz2")]
        dump: String,
        /// Output SQLite file.
        #[arg(long, default_value = "data/links.db")]
        out: String,
        /// lbzip2 decompression threads.
        #[arg(long, default_value = "12")]
        threads: usize,
        /// Stop after this many pages (dry run; output is left as <out>.tmp).
        #[arg(long)]
        limit_pages: Option<u64>,
    },
    /// Extract article images (file links, galleries, infobox images) from the
    /// Wikipedia dump into images.db (`images(slug, ord, file, caption, section,
    /// para, kind)`). Reads lore.db read-only. Builds `<out>.tmp`, renames when complete.
    ImagesBuild {
        /// MediaWiki XML dump (.xml or .xml.bz2; bz2 is piped through lbzip2).
        #[arg(long, default_value = "~/.gaia/corpus/enwiki-latest-pages-articles.xml.bz2")]
        dump: String,
        /// Output SQLite file.
        #[arg(long, default_value = "data/images.db")]
        out: String,
        /// lbzip2 decompression threads.
        #[arg(long, default_value = "12")]
        threads: usize,
        /// Stop after this many pages (dry run; output is left as <out>.tmp).
        #[arg(long)]
        limit_pages: Option<u64>,
    },
    /// Extract Wikipedia redirects from the dump into aliases.db
    /// (`aliases(alias_slug, slug)`), resolved to lore slugs. Redirects only:
    /// much cheaper than links-build. Builds `<out>.tmp`, renames when complete.
    AliasesBuild {
        /// MediaWiki XML dump (.xml or .xml.bz2; bz2 is piped through lbzip2).
        #[arg(long, default_value = "~/.gaia/corpus/enwiki-latest-pages-articles.xml.bz2")]
        dump: String,
        /// Output SQLite file.
        #[arg(long, default_value = "data/aliases.db")]
        out: String,
        /// lbzip2 decompression threads.
        #[arg(long, default_value = "12")]
        threads: usize,
        /// Stop after this many pages (dry run; output is left as <out>.tmp).
        #[arg(long)]
        limit_pages: Option<u64>,
    },
    /// Re-strip Wikipedia bodies from the dump with the current wikitext
    /// stripper, IN PLACE on `--db`. Run it on a copy of lore.db, never the live
    /// file: it rewrites body/tokens and resets domains on wikipedia rows, then
    /// rebuilds articles_fts. With --sample-out it writes JSONL and changes nothing.
    RebodyWikipedia {
        /// MediaWiki XML dump (.xml or .xml.bz2; bz2 is piped through lbzip2).
        #[arg(long, default_value = "~/.gaia/corpus/enwiki-latest-pages-articles.xml.bz2")]
        dump: String,
        /// lbzip2 decompression threads.
        #[arg(long, default_value = "12")]
        threads: usize,
        /// Stop after this many dump pages.
        #[arg(long)]
        limit_pages: Option<u64>,
        /// Write {slug, body} JSONL here instead of updating the db.
        #[arg(long)]
        sample_out: Option<String>,
        /// Skip the articles_fts rebuild at the end.
        #[arg(long)]
        skip_fts: bool,
    },
    /// Build a textbook db (OpenStax CNXML repos, Wikibooks dump) into
    /// `--db`: one article per section plus a `textbook_sections` side table.
    /// Use a NEW db file; it never touches other sources.
    TextbooksBuild {
        /// Directory holding `osbooks-*` git checkouts.
        #[arg(long)]
        openstax: Option<String>,
        /// Uncompressed enwikibooks pages-articles XML dump.
        #[arg(long)]
        wikibooks: Option<String>,
        /// Skip Wikibooks pages shorter than this (raw wikitext chars).
        #[arg(long, default_value = "1500")]
        min_chars: usize,
        /// Skip Wikibooks books with fewer qualifying pages than this.
        #[arg(long, default_value = "3")]
        min_pages: usize,
    },
    /// Manage background jobs.
    Jobs {
        #[command(subcommand)]
        action: Option<JobsAction>,
    },
}

#[derive(Subcommand)]
enum FilterAction {
    /// Score article quality (0.0 - 1.0).
    Quality,
    /// Classify articles into STEM domains.
    Domains,
    /// Extract entities and build knowledge graph.
    Entities,
    /// Mark semantic duplicates (requires embeddings).
    Dedup {
        /// Cosine similarity threshold (default: 0.95).
        #[arg(long)]
        threshold: Option<f32>,
    },
    /// Run quality, domains, and entity extraction.
    All,
}

#[derive(Subcommand)]
enum SynthAction {
    /// Generate compressed (Core) rewrites: `<parent>-compressed`.
    Compressed {
        #[command(flatten)]
        run: SynthRunArgs,
        #[command(flatten)]
        llm: SynthLlmArgs,
    },
    /// Generate cross-domain dreamed articles.
    Dreamed {
        #[arg(long, default_value = "100")]
        limit: usize,
        #[command(flatten)]
        llm: SynthLlmArgs,
    },
    /// Generate intro/intermediate/expert rewrites: `<parent>-intro` etc.
    Leveled {
        #[command(flatten)]
        run: SynthRunArgs,
        #[command(flatten)]
        llm: SynthLlmArgs,
    },
}

/// Which parents to rewrite: raw articles, best `quality` first.
#[derive(clap::Args)]
struct SynthRunArgs {
    /// Only parents from this source (wikipedia, stackexchange, ...).
    #[arg(long)]
    source: Option<String>,
    /// Only parents with quality >= this.
    #[arg(long, default_value = "0.5")]
    min_quality: f32,
    /// Max parents to give new children this run.
    #[arg(long, default_value = "100")]
    limit: usize,
    /// Parallel requests in flight.
    #[arg(long, default_value = "4")]
    concurrency: usize,
    /// Cut parent bodies to this many chars before prompting.
    #[arg(long, default_value = "12000")]
    max_input_chars: usize,
}

/// Generation backend. The bearer key is read from LORE_SYNTH_KEY, never a flag.
#[derive(clap::Args)]
struct SynthLlmArgs {
    /// "openai" (any /v1/chat/completions server, e.g. tang-llm serve) or "claude".
    #[arg(long, default_value = "openai")]
    backend: String,
    /// Chat server base URL [env: LORE_SYNTH_URL, default http://127.0.0.1:8911].
    #[arg(long)]
    url: Option<String>,
    /// Model name sent in the request [env: LORE_SYNTH_MODEL]; empty = server default.
    #[arg(long)]
    model: Option<String>,
    /// max_tokens per child; a completion that hits it is discarded, not written.
    #[arg(long, default_value = "2048")]
    max_tokens: u32,
    #[arg(long, default_value = "0.7")]
    temperature: f32,
    /// Per-request timeout in seconds (requests queue behind other work on a shared GPU).
    #[arg(long, default_value = "900")]
    timeout: u64,
}

impl SynthLlmArgs {
    fn client(&self) -> anyhow::Result<Box<dyn lore_synth::llm::LlmClient>> {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        match self.backend.as_str() {
            "openai" => {
                let url = self.url.clone().or_else(|| env("LORE_SYNTH_URL"))
                    .unwrap_or_else(|| "http://127.0.0.1:8911".into());
                let model = self.model.clone().or_else(|| env("LORE_SYNTH_MODEL")).unwrap_or_default();
                let mut c = lore_synth::llm::OpenAiClient::new(
                    &url,
                    &model,
                    env("LORE_SYNTH_KEY"),
                    std::time::Duration::from_secs(self.timeout),
                )?;
                c.max_tokens = self.max_tokens;
                c.temperature = self.temperature;
                Ok(Box::new(c))
            }
            "claude" => Ok(Box::new(lore_synth::llm::ClaudeClient::new(
                String::new(),
                self.model.clone().unwrap_or_default(),
            )?)),
            other => anyhow::bail!("unknown synth backend {other:?} (openai | claude)"),
        }
    }
}

impl SynthRunArgs {
    fn opts(&self) -> lore_synth::synth::RunOpts {
        lore_synth::synth::RunOpts {
            source: self.source.clone(),
            min_quality: self.min_quality,
            limit: self.limit,
            concurrency: self.concurrency,
            max_input_chars: self.max_input_chars,
            ..Default::default()
        }
    }
}

#[derive(Subcommand)]
enum JobsAction {
    /// Show log output for a job.
    Log {
        /// Job ID.
        id: String,
        /// Number of lines to show (0 = all).
        #[arg(long, default_value = "50")]
        tail: usize,
    },
    /// Cancel a running job.
    Cancel {
        /// Job ID.
        id: String,
    },
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    // stdout belongs to the protocol: no stdout logging, no telemetry, no side effects
    if matches!(cli.command, Command::Mcp) {
        return cmd_mcp(&cli.db);
    }
    // Daemonized commands start telemetry after the fork (in `run_daemon`): exporter threads
    // started here wouldn't survive into the child.
    let daemon = matches!(
        cli.command,
        Command::Collect { .. }
            | Command::VecBuild { .. }
            | Command::Embed { .. }
            | Command::Link { .. }
            | Command::Serve { .. }
            | Command::Synth { .. }
    );
    let _otel_guard = if daemon && !cli.foreground { None } else { telemetry::init() };

    // Ensure data directory exists for default path.
    if cli.db.starts_with("data/") {
        std::fs::create_dir_all("data").ok();
    }

    match cli.command {
        // Fast commands — always foreground
        Command::Mcp => unreachable!("handled above"),
        Command::Stats => cmd_stats(&cli.db),
        Command::LinksRank { links, out } => cmd_links_rank(&links, &out),
        Command::SpellBuild { rank, out } => lore_query::spell::build(&rank, &out),
        Command::WikidataBuild { dump, out, threads, workers, limit_lines } => {
            cmd_wikidata_build(&dump, &out, threads, workers, limit_lines)
        }
        Command::WikidataJoin { wikidata } => {
            let t0 = std::time::Instant::now();
            let st = lore_collect::wikidata::join(&cli.db, std::path::Path::new(&wikidata))?;
            let pct = |n: u64| 100.0 * n as f64 / st.wiki_articles.max(1) as f64;
            eprintln!(
                "joined in {:.0}s: {} wikipedia articles, {} enwiki sitelinks; matched {} ({:.1}%), {} by slug fallback, {} slug collisions",
                t0.elapsed().as_secs_f64(), st.wiki_articles, st.sitelinks, st.matched, pct(st.matched), st.matched_by_slug, st.ambiguous
            );
            Ok(())
        }
        Command::LinksBuild { dump, out, threads, limit_pages } => {
            cmd_links_build(&cli.db, &dump, &out, threads, limit_pages)
        }
        Command::ImagesBuild { dump, out, threads, limit_pages } => {
            cmd_images_build(&cli.db, &dump, &out, threads, limit_pages)
        }
        Command::RebodyWikipedia { dump, threads, limit_pages, sample_out, skip_fts } => {
            cmd_rebody(&cli.db, &dump, threads, limit_pages, sample_out.as_deref(), skip_fts)
        }
        Command::TextbooksBuild { openstax, wikibooks, min_chars, min_pages } => {
            cmd_textbooks_build(&cli.db, openstax.as_deref(), wikibooks.as_deref(), min_chars, min_pages)
        }
        Command::AliasesBuild { dump, out, threads, limit_pages } => {
            cmd_aliases_build(&cli.db, &dump, &out, threads, limit_pages)
        }
        Command::Filter { action } => cmd_filter(&cli.db, action),
        Command::Export { format, output, min_quality, stages, bpe, sources, licenses, val_frac, split_files, pairs, limit } => {
            let opts = export::ExportOpts {
                filter: lore_db::ExportFilter {
                    stages: parse_stages(stages.as_deref())?,
                    sources: export::split_list(sources.as_deref()),
                    min_quality,
                },
                licenses: export::split_list(licenses.as_deref()),
                val_frac,
                limit,
            };
            cmd_export(&cli.db, &format, &output, opts, split_files, pairs, &bpe)
        }
        Command::Publish { output } => cmd_publish(&cli.db, &output),
        Command::Jobs { action } => cmd_jobs(action),

        // Long-running commands — daemonize by default
        Command::Collect { source, limit, corpus_dir } => {
            let cmd_name = format!("collect-{source}");
            run_daemon(&cmd_name, cli.foreground, |handle| {
                cmd_collect(&cli.db, &source, limit, corpus_dir, handle)
            })
        }
        Command::VecBuild { url, model, dims, out, batch, concurrency, chars, limit } => {
            run_daemon("vec-build", cli.foreground, |handle| {
                cmd_vec_build(&cli.db, &url, &model, dims, &out, batch, concurrency, chars, limit, handle)
            })
        }
        Command::Embed { min_quality, backend } => {
            run_daemon("embed", cli.foreground, |handle| {
                cmd_embed(&cli.db, min_quality, &backend, handle)
            })
        }
        Command::Synth { action } => {
            let cmd_name = match &action {
                SynthAction::Compressed { .. } => "synth-compressed",
                SynthAction::Dreamed { .. } => "synth-dreamed",
                SynthAction::Leveled { .. } => "synth-leveled",
            };
            run_daemon(cmd_name, cli.foreground, |handle| {
                cmd_synth(&cli.db, action, handle)
            })
        }
        Command::Link { threshold, k } => {
            run_daemon("link", cli.foreground, |handle| {
                cmd_link(&cli.db, threshold, k, handle)
            })
        }
        Command::Serve { port } => {
            run_daemon("serve", cli.foreground, |handle| {
                cmd_serve(&cli.db, port, handle)
            })
        }
    }
}

/// Daemonize (unless foreground), then run the work function.
fn run_daemon<F>(cmd_name: &str, foreground: bool, work: F) -> anyhow::Result<()>
where
    F: FnOnce(&mut job::JobHandle) -> anyhow::Result<()>,
{
    match job::daemonize(cmd_name, foreground)? {
        None => {
            // Parent after fork — just exit.
            Ok(())
        }
        Some(mut handle) => {
            // Child (or foreground) — do the work. A daemon's telemetry starts here.
            let _otel_guard = if foreground { None } else { telemetry::init() };
            match work(&mut handle) {
                Ok(()) => {
                    // If status is still Running, mark completed.
                    // (The work fn may have already called handle.complete())
                    handle.complete(handle.job.progress.clone());
                    Ok(())
                }
                Err(e) => {
                    handle.fail(&format!("{e:#}"));
                    Err(e)
                }
            }
        }
    }
}

// ──────────────────────────────────────────────────────────────────────
// Jobs
// ──────────────────────────────────────────────────────────────────────

fn cmd_jobs(action: Option<JobsAction>) -> anyhow::Result<()> {
    match action {
        None => {
            let jobs = job::list_jobs()?;
            if jobs.is_empty() {
                println!("no jobs");
                return Ok(());
            }
            println!(
                "{:<36} {:<20} {:<10} {:<24} {}",
                "ID", "COMMAND", "STATUS", "STARTED", "PROGRESS"
            );
            for j in &jobs {
                let status = match j.status {
                    job::JobStatus::Running => "running",
                    job::JobStatus::Completed => "done",
                    job::JobStatus::Failed => "failed",
                };
                let progress = if j.progress.is_null() {
                    String::new()
                } else {
                    j.progress.to_string()
                };
                // Truncate progress for display.
                let progress = if progress.len() > 60 {
                    format!("{}...", &progress[..57])
                } else {
                    progress
                };
                println!(
                    "{:<36} {:<20} {:<10} {:<24} {}",
                    j.id,
                    j.command,
                    status,
                    job::format_age(j.started_at),
                    progress,
                );
            }
            Ok(())
        }
        Some(JobsAction::Log { id, tail }) => {
            let log = job::job_log(&id, tail)?;
            println!("{log}");
            Ok(())
        }
        Some(JobsAction::Cancel { id }) => job::cancel_job(&id),
    }
}

// ──────────────────────────────────────────────────────────────────────
// Stats
// ──────────────────────────────────────────────────────────────────────

fn cmd_stats(db_path: &str) -> anyhow::Result<()> {
    let db = lore_db::LoreDb::open(db_path)?;
    let total = db.count(None)?;
    let raw = db.count(Some(lore_core::Stage::Raw))?;
    let compressed = db.count(Some(lore_core::Stage::Compressed))?;
    let dreamed = db.count(Some(lore_core::Stage::Dreamed))?;
    let leveled = db.count(Some(lore_core::Stage::Leveled))?;
    let embeddings = db.count_embeddings()?;

    println!("lore corpus ({db_path})");
    println!("───────────────────");
    println!("  total:      {total}");
    println!("  raw:        {raw}");
    println!("  compressed: {compressed}");
    println!("  dreamed:    {dreamed}");
    println!("  leveled:    {leveled}");
    println!("  embeddings: {embeddings}");

    let by_source = db.count_by_source()?;
    if !by_source.is_empty() {
        println!();
        println!("by source:");
        for (source, count) in &by_source {
            println!("  {source:<24} {count:>10}");
        }
    }

    Ok(())
}

// ──────────────────────────────────────────────────────────────────────
// Collect
// ──────────────────────────────────────────────────────────────────────

fn cmd_collect(
    db_path: &str,
    source: &str,
    limit: Option<usize>,
    corpus_dir: Option<String>,
    handle: &mut job::JobHandle,
) -> anyhow::Result<()> {
    use lore_collect::Collector;

    let db = lore_db::LoreDb::open(db_path)?;

    let collector: Box<dyn Collector> = match source {
        "arxiv" => Box::new(lore_collect::ArxivCollector::default()),
        "import" => match corpus_dir {
            Some(dir) => Box::new(lore_collect::CorpusImporter::new(dir.into())),
            None => Box::new(lore_collect::CorpusImporter::default()),
        },
        "wikipedia" | "wiki" => match corpus_dir {
            Some(dir) => Box::new(lore_collect::WikipediaCollector::new(dir.into())),
            None => Box::new(lore_collect::WikipediaCollector::default()),
        },
        "s2orc" | "semantic-scholar" => Box::new(lore_collect::S2orcCollector::default()),
        "openstax" | "textbooks" => Box::new(lore_collect::OpenstaxCollector::default()),
        "patent" | "patents" | "uspto" => Box::new(lore_collect::PatentCollector::default()),
        "fineweb-edu" | "fineweb" => Box::new(lore_collect::FinewebEduCollector::default()),
        "oeis" => Box::new(lore_collect::OeisCollector::default()),
        "gutenberg" => Box::new(lore_collect::GutenbergCollector::default()),
        "github" | "github-cad" => Box::new(lore_collect::GithubCollector::default()),
        "thingiverse" | "things" => Box::new(lore_collect::ThingiverseCollector::default()),
        "stackexchange" | "se" => Box::new(lore_collect::StackExchangeCollector::default()),
        "ocw" | "mit-ocw" | "mit" => Box::new(lore_collect::OcwCollector::default()),
        "asknature" | "biomimicry" => Box::new(lore_collect::AskNatureCollector::default()),
        "redpajama-arxiv" | "redpajama" | "rp-arxiv" => Box::new(lore_collect::RedPajamaArxivCollector::default()),
        other => anyhow::bail!("unknown source: {other}. supported: arxiv, redpajama-arxiv, import, wikipedia, s2orc, openstax, patent, fineweb-edu, oeis, gutenberg, github, thingiverse, stackexchange, ocw, asknature"),
    };

    handle.update_progress(serde_json::json!({
        "source": source,
        "status": "collecting",
    }));

    let stats = collector.collect(&db, limit)?;

    handle.complete(serde_json::json!({
        "source": source,
        "inserted": stats.inserted,
        "skipped": stats.skipped,
        "errors": stats.errors,
    }));

    Ok(())
}

// ──────────────────────────────────────────────────────────────────────
// Embed
// ──────────────────────────────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
fn cmd_textbooks_build(
    db_path: &str,
    openstax: Option<&str>,
    wikibooks: Option<&str>,
    min_chars: usize,
    min_pages: usize,
) -> anyhow::Result<()> {
    use lore_collect::textbooks::{self, BuildStats, Writer};
    let db = lore_db::LoreDb::open(db_path)?;
    db.conn().execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
    let mut w = Writer::new(&db)?;
    if let Some(dir) = openstax {
        let t = std::time::Instant::now();
        let mut st = BuildStats::default();
        let mut ws = BuildStats::default();
        textbooks::openstax_cnxml::build(std::path::Path::new(dir), &mut st, |s| w.write(s, &mut ws))?;
        st.sections = ws.sections;
        st.stubs_skipped += ws.stubs_skipped;
        println!("openstax {} ({:.1}s)", serde_json::to_string(&st)?, t.elapsed().as_secs_f64());
    }
    if let Some(path) = wikibooks {
        let t = std::time::Instant::now();
        let mut st = BuildStats::default();
        let path = path.to_string();
        let open = move || -> anyhow::Result<Box<dyn std::io::BufRead>> {
            Ok(Box::new(std::io::BufReader::with_capacity(4 << 20, std::fs::File::open(&path)?)))
        };
        let mut ws = BuildStats::default();
        textbooks::wikibooks::build(open, min_chars, min_pages, &mut st, |s| w.write(s, &mut ws))?;
        st.sections = ws.sections;
        st.stubs_skipped += ws.stubs_skipped;
        println!("wikibooks {} ({:.1}s)", serde_json::to_string(&st)?, t.elapsed().as_secs_f64());
    }
    w.finish()?;
    Ok(())
}

fn cmd_vec_build(
    db_path: &str,
    url: &str,
    model: &str,
    dims: usize,
    out: &str,
    batch: usize,
    concurrency: usize,
    chars: usize,
    limit: Option<u64>,
    handle: &mut job::JobHandle,
) -> anyhow::Result<()> {
    use lore_embed::vecstore::{Meta, VecWriter};
    use std::collections::BTreeMap;
    use std::sync::mpsc;

    anyhow::ensure!(dims % 64 == 0, "--dims must be a multiple of 64");
    let mut writer = VecWriter::open(
        std::path::Path::new(out),
        &Meta { dims, model: model.to_string() },
    )?;
    let start_id = writer.last_id().unwrap_or(0);
    let start_count = writer.count();
    tracing::info!(start_id, start_count, "vec-build resuming");

    let db = lore_db::LoreDb::open_readonly(db_path)?;
    let max_id: i64 = db.conn().query_row("SELECT COALESCE(MAX(rowid),0) FROM articles", [], |r| r.get(0))?;

    // One trace per batch: `vec.batch` (read → embed → ordered write) with `vec.read`,
    // `vec.embed` (one per attempt; tang's `embeddings` span is its child via traceparent)
    // and `vec.write` children. The batch's span travels with it between threads.
    let meter = opentelemetry::global::meter("lore");
    let written = meter
        .u64_counter("lore.vec.vectors_written")
        .with_description("Vectors appended to the store")
        .build();
    let retries = meter
        .u64_counter("lore.vec.retries")
        .with_description("Embeddings requests retried")
        .build();
    let embed_secs = meter
        .f64_histogram("lore.vec.embed.duration")
        .with_unit("s")
        .with_description("One embeddings request, client side")
        .with_boundaries(vec![0.05, 0.1, 0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0, 5.0, 10.0, 30.0])
        .build();
    let (retries, embed_secs) = (&retries, &embed_secs);

    type Batch = (u64, Vec<u32>, Vec<String>, tracing::Span);
    let (tx_in, rx_in) = mpsc::sync_channel::<Batch>(concurrency * 2);
    let rx_in = std::sync::Arc::new(std::sync::Mutex::new(rx_in));
    let (tx_out, rx_out) = mpsc::channel::<anyhow::Result<(u64, Vec<u32>, Vec<Vec<f32>>, tracing::Span)>>();

    let t0 = std::time::Instant::now();
    std::thread::scope(|scope| -> anyhow::Result<()> {
        // producer: walk rowids ascending
        scope.spawn(move || -> anyhow::Result<()> {
            let mut stmt = db.conn().prepare(
                "SELECT rowid, title, substr(body, 1, ?3) FROM articles
                 WHERE rowid > ?1 ORDER BY rowid LIMIT ?2",
            )?;
            let (mut cursor, mut seq, mut sent) = (start_id as i64, 0u64, 0u64);
            loop {
                let span = tracing::info_span!(parent: None, "vec.batch", seq, rows = tracing::field::Empty);
                let read = tracing::info_span!(parent: &span, "vec.read", after = cursor, rows = tracing::field::Empty);
                let rows: Vec<(i64, String, String)> = read.in_scope(|| {
                    stmt.query_map(rusqlite_params(cursor, batch, chars), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                        .collect::<Result<_, _>>()
                })?;
                read.record("rows", rows.len());
                span.record("rows", rows.len());
                drop(read);
                let Some(last) = rows.last() else { break };
                cursor = last.0;
                let ids = rows.iter().map(|r| r.0 as u32).collect();
                let texts = rows.into_iter().map(|(_, t, b)| format!("{t}\n\n{b}")).collect::<Vec<_>>();
                sent += texts.len() as u64;
                if tx_in.send((seq, ids, texts, span)).is_err() {
                    break;
                }
                seq += 1;
                if limit.is_some_and(|l| sent >= l) {
                    break;
                }
            }
            Ok(())
        });
        // embed workers
        for _ in 0..concurrency.max(1) {
            let rx_in = rx_in.clone();
            let tx_out = tx_out.clone();
            let emb = lore_embed::openai::OpenAiEmbedder::new(url, model, dims, std::time::Duration::from_secs(600));
            scope.spawn(move || loop {
                let Ok((seq, ids, texts, span)) = rx_in.lock().unwrap().recv() else { break };
                let mut tries = 0;
                let res = loop {
                    let call = tracing::info_span!(
                        parent: &span,
                        "vec.embed",
                        otel.kind = "client",
                        seq,
                        inputs = texts.len(),
                        attempt = tries,
                        chars = texts.iter().map(String::len).sum::<usize>(),
                    );
                    let t = std::time::Instant::now();
                    let tp = telemetry::traceparent(&call);
                    let r = call.in_scope(|| emb.embed_batch_traced(&texts, tp.as_deref()));
                    embed_secs.record(t.elapsed().as_secs_f64(), &[]);
                    drop(call);
                    match r {
                        Ok(v) => break Ok((seq, ids, v, span)),
                        Err(e) if tries < 5 => {
                            tries += 1;
                            retries.add(1, &[]);
                            tracing::warn!("embed batch {seq} failed ({e:#}), retry {tries}");
                            std::thread::sleep(std::time::Duration::from_secs(2u64.pow(tries)));
                        }
                        Err(e) => break Err(e),
                    }
                };
                if tx_out.send(res).is_err() {
                    break;
                }
            });
        }
        drop(tx_out);
        // ordered writer
        let (mut next, mut pending) = (0u64, BTreeMap::new());
        for res in rx_out {
            let (seq, ids, vecs, span) = res?;
            pending.insert(seq, (ids, vecs, span, std::time::Instant::now()));
            while let Some((ids, vecs, span, arrived)) = pending.remove(&next) {
                // `waited_ms`: how long it sat behind earlier batches still in flight.
                let w = tracing::info_span!(
                    parent: &span,
                    "vec.write",
                    rows = ids.len(),
                    waited_ms = arrived.elapsed().as_secs_f64() * 1e3,
                );
                w.in_scope(|| writer.append(&ids, &vecs))?;
                written.add(ids.len() as u64, &[]);
                drop((w, span));
                next += 1;
                let done = writer.count() - start_count;
                if next % 50 == 0 {
                    let rate = done as f64 / t0.elapsed().as_secs_f64();
                    let last = writer.last_id().unwrap_or(0);
                    tracing::info!(done, rate = format!("{rate:.0}/s"), last, "vec-build progress");
                    handle.update_progress(serde_json::json!({
                        "vectors": writer.count(), "rate": rate, "last_rowid": last, "max_rowid": max_id,
                    }));
                }
            }
        }
        Ok(())
    })?;
    handle.complete(serde_json::json!({ "vectors": writer.count() }));
    Ok(())
}

fn rusqlite_params(cursor: i64, batch: usize, chars: usize) -> [i64; 3] {
    [cursor, batch as i64, chars as i64]
}

fn cmd_embed(
    db_path: &str,
    min_quality: Option<f32>,
    backend: &str,
    handle: &mut job::JobHandle,
) -> anyhow::Result<()> {
    let db = lore_db::LoreDb::open(db_path)?;

    let embedder: Box<dyn lore_embed::Embedder> = match backend {
        "tei" => Box::new(lore_embed::tei::TeiEmbedder::default_local()),
        _ => Box::new(lore_embed::ollama::OllamaEmbedder::new()),
    };

    handle.update_progress(serde_json::json!({
        "status": "embedding",
        "backend": backend,
        "min_quality": min_quality,
    }));

    let count = lore_embed::pipeline::embed_missing_filtered(&db, embedder.as_ref(), min_quality)?;

    handle.complete(serde_json::json!({ "embedded": count }));
    Ok(())
}

// ──────────────────────────────────────────────────────────────────────
// Filter
// ──────────────────────────────────────────────────────────────────────

fn cmd_filter(db_path: &str, action: FilterAction) -> anyhow::Result<()> {
    let db = lore_db::LoreDb::open(db_path)?;

    match action {
        FilterAction::Quality => {
            let count = lore_filter::quality::score_all(&db)?;
            println!("scored {count} articles");
        }
        FilterAction::Domains => {
            let count = lore_filter::domain::classify_all(&db)?;
            println!("classified {count} articles");
        }
        FilterAction::Entities => {
            let count = lore_filter::entity::extract_all(&db)?;
            println!("extracted entities from {count} articles");
        }
        FilterAction::Dedup { threshold } => {
            let marked = lore_filter::dedup::dedup_all(&db, threshold)?;
            println!("marked {marked} duplicate articles");
        }
        FilterAction::All => {
            let q = lore_filter::quality::score_all(&db)?;
            let d = lore_filter::domain::classify_all(&db)?;
            let e = lore_filter::entity::extract_all(&db)?;
            println!("scored {q}, classified {d}, entities from {e} articles");
        }
    }
    Ok(())
}

// ──────────────────────────────────────────────────────────────────────
// Link
// ──────────────────────────────────────────────────────────────────────

fn cmd_link(
    db_path: &str,
    threshold: f32,
    k: usize,
    handle: &mut job::JobHandle,
) -> anyhow::Result<()> {
    let db = lore_db::LoreDb::open(db_path)?;
    let all = db.all_embeddings()?;

    if all.is_empty() {
        handle.complete(serde_json::json!({ "error": "no embeddings" }));
        return Ok(());
    }

    let total = all.len();
    let mut link_count = 0u64;

    for (i, (slug_a, emb_a)) in all.iter().enumerate() {
        let neighbors = lore_embed::similarity::find_nearest(emb_a, &all, k + 1);

        for (slug_b, sim) in neighbors {
            if &slug_b == slug_a || sim < threshold {
                continue;
            }
            let link = lore_core::ArticleLink {
                src_slug: slug_a.clone(),
                dst_slug: slug_b,
                relation: lore_core::LinkRelation::SeeAlso,
            };
            db.insert_link(&link)?;
            link_count += 1;
        }

        if (i + 1) % 500 == 0 {
            handle.update_progress(serde_json::json!({
                "processed": i + 1,
                "total": total,
                "links": link_count,
            }));
        }
    }

    handle.complete(serde_json::json!({
        "articles": total,
        "links": link_count,
    }));
    Ok(())
}

// ──────────────────────────────────────────────────────────────────────
// Synth
// ──────────────────────────────────────────────────────────────────────

fn cmd_synth(
    db_path: &str,
    action: SynthAction,
    handle: &mut job::JobHandle,
) -> anyhow::Result<()> {
    let db = lore_db::LoreDb::open(db_path)?;

    let (mode, stats) = match action {
        SynthAction::Compressed { run, llm } => {
            handle.update_progress(serde_json::json!({ "mode": "compressed", "limit": run.limit }));
            let stats = lore_synth::synth::synthesize_compressed(&db, &*llm.client()?, &run.opts())?;
            ("compressed", stats)
        }
        SynthAction::Leveled { run, llm } => {
            handle.update_progress(serde_json::json!({ "mode": "leveled", "limit": run.limit }));
            let stats = lore_synth::synth::synthesize_leveled(&db, &*llm.client()?, &run.opts())?;
            ("leveled", stats)
        }
        SynthAction::Dreamed { limit, llm } => {
            handle.update_progress(serde_json::json!({ "mode": "dreamed", "limit": limit }));
            let count = lore_synth::synth::synthesize_dreamed(&db, &*llm.client()?, limit)?;
            handle.complete(serde_json::json!({ "mode": "dreamed", "generated": count }));
            return Ok(());
        }
    };
    println!(
        "{mode}: {} parents, {} children written, {} failed",
        stats.parents, stats.generated, stats.failed
    );
    handle.complete(serde_json::json!({
        "mode": mode,
        "parents": stats.parents,
        "generated": stats.generated,
        "failed": stats.failed,
    }));
    Ok(())
}

// ──────────────────────────────────────────────────────────────────────
// Export
// ──────────────────────────────────────────────────────────────────────

fn cmd_export(
    db_path: &str,
    format: &str,
    output: &str,
    opts: export::ExportOpts,
    split_files: bool,
    pairs: bool,
    bpe_path: &str,
) -> anyhow::Result<()> {
    // Read-only: export must never migrate or write the corpus db.
    let db = lore_db::LoreDb::open_readonly(db_path)?;
    let stage_list = &opts.filter.stages;
    let min_quality = opts.filter.min_quality;

    let n = match (format, pairs) {
        ("jsonl", true) => {
            export::write_pairs(&db, &opts, &mut export::open_sink(output, split_files)?)?
        }
        (_, true) => anyhow::bail!("--pairs requires --format jsonl"),
        ("gtok", _) => return export_gtok(&db, output, stage_list, min_quality, bpe_path),
        ("corpus", _) => return export_corpus_dir(&db, output, stage_list, min_quality),
        ("jsonl", _) => export::write_articles(&db, &opts, &mut export::open_sink(output, split_files)?)?,
        ("txt", _) => export::write_txt(&db, &opts, &mut std::io::BufWriter::new(std::fs::File::create(output)?))?,
        (other, _) => anyhow::bail!("unknown format: {other}. supported: gtok, corpus, jsonl, txt"),
    };

    println!("exported {n} records to {output}");
    Ok(())
}

fn parse_stages(input: Option<&str>) -> anyhow::Result<Vec<lore_core::Stage>> {
    match input {
        None => Ok(vec![
            lore_core::Stage::Raw,
            lore_core::Stage::Compressed,
            lore_core::Stage::Dreamed,
            lore_core::Stage::Leveled,
        ]),
        Some(s) => {
            let mut stages = Vec::new();
            for name in s.split(',') {
                let stage = match name.trim() {
                    "raw" => lore_core::Stage::Raw,
                    "compressed" => lore_core::Stage::Compressed,
                    "dreamed" => lore_core::Stage::Dreamed,
                    "leveled" => lore_core::Stage::Leveled,
                    other => anyhow::bail!("unknown stage: {other}"),
                };
                stages.push(stage);
            }
            Ok(stages)
        }
    }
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

fn export_corpus_dir(
    db: &lore_db::LoreDb,
    output: &str,
    stages: &[lore_core::Stage],
    min_quality: Option<f32>,
) -> anyhow::Result<()> {
    use std::io::Write;

    std::fs::create_dir_all(output)?;

    let t0 = std::time::Instant::now();
    let batch_size = 10_000;
    let mut last_rowid: i64 = 0;
    let mut count: u64 = 0;
    let mut bytes: u64 = 0;

    loop {
        let (bodies, new_rowid) = db.fetch_article_bodies_batch(
            stages, min_quality, last_rowid, batch_size,
        )?;
        if bodies.is_empty() {
            break;
        }
        last_rowid = new_rowid;

        for body in &bodies {
            let body = body.trim();
            if body.is_empty() {
                continue;
            }
            // Shard into subdirectories (1000 files each)
            let shard = count / 1000;
            let shard_dir = format!("{output}/{shard:06}");
            if count % 1000 == 0 {
                std::fs::create_dir_all(&shard_dir)?;
            }
            let path = format!("{shard_dir}/{count:010}.txt");
            let mut f = std::fs::File::create(&path)?;
            f.write_all(body.as_bytes())?;
            bytes += body.len() as u64;
            count += 1;
        }

        let elapsed = t0.elapsed().as_secs_f64();
        let rate = count as f64 / elapsed;
        eprintln!(
            "  {} files | {:.1} GB | {:.0} files/s | ETA {:.0}m",
            count,
            bytes as f64 / 1e9,
            rate,
            (10_000_000.0 - count as f64) / rate / 60.0,
        );
    }

    println!(
        "exported {} articles ({:.1} GB) to {output}/ in {:.0}s",
        count,
        bytes as f64 / 1e9,
        t0.elapsed().as_secs_f64(),
    );
    println!("gaia can tokenize this directory directly via load_text_corpus()");
    Ok(())
}

// ──────────────────────────────────────────────────────────────────────
// Serve
// ──────────────────────────────────────────────────────────────────────

fn cmd_mcp(db_path: &str) -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(lore_mcp::serve_stdio(db_path.to_string()))
}

fn cmd_serve(db_path: &str, port: u16, handle: &mut job::JobHandle) -> anyhow::Result<()> {
    handle.update_progress(serde_json::json!({ "port": port }));
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(lore_web::server::serve(db_path.to_string(), port))
}

// ──────────────────────────────────────────────────────────────────────
// Publish
// ──────────────────────────────────────────────────────────────────────

fn cmd_publish(db_path: &str, output: &str) -> anyhow::Result<()> {
    let stats = lore_web::publish::publish(db_path, output)?;
    println!(
        "published {} articles ({} bytes) to {output}",
        stats.articles, stats.bytes
    );
    Ok(())
}

fn cmd_links_rank(links: &str, out: &str) -> anyhow::Result<()> {
    let t0 = std::time::Instant::now();
    let src = rusqlite::Connection::open_with_flags(links, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let tmp = format!("{out}.tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut dst = rusqlite::Connection::open(&tmp)?;
    dst.execute_batch(
        "PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF;
         CREATE TABLE indeg (dst TEXT PRIMARY KEY, n INTEGER NOT NULL) WITHOUT ROWID;",
    )?;
    // links_dst is (dst, src): a covering index scan, already grouped and sorted.
    let mut stmt = src.prepare(
        "SELECT dst, COUNT(DISTINCT src) FROM links INDEXED BY links_dst WHERE src <> dst GROUP BY dst",
    )?;
    let mut rows = stmt.query([])?;
    let tx = dst.transaction()?;
    let mut n = 0u64;
    {
        let mut ins = tx.prepare("INSERT INTO indeg (dst, n) VALUES (?1, ?2)")?;
        while let Some(r) = rows.next()? {
            ins.execute(rusqlite::params![r.get::<_, String>(0)?, r.get::<_, i64>(1)?])?;
            n += 1;
            if n % 1_000_000 == 0 {
                eprintln!("  {n} articles ({:.0}s)", t0.elapsed().as_secs_f64());
            }
        }
    }
    tx.commit()?;
    drop(dst);
    std::fs::rename(&tmp, out)?;
    eprintln!("wrote {n} in-degrees to {out} in {:.0}s", t0.elapsed().as_secs_f64());
    Ok(())
}

/// Open a dump for streaming: `.bz2` through `lbzip2 -dc` (returned child), else the file.
fn open_dump(
    dump: &str,
    threads: usize,
) -> anyhow::Result<(Box<dyn std::io::BufRead>, Option<std::process::Child>)> {
    use std::io::BufReader;
    use std::process::{Command as Proc, Stdio};
    let dump = match dump.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", std::env::var("HOME")?),
        None => dump.to_string(),
    };
    if !dump.ends_with(".bz2") {
        return Ok((Box::new(BufReader::with_capacity(8 << 20, std::fs::File::open(&dump)?)), None));
    }
    let mut c = Proc::new("lbzip2")
        .args(["-dc", "-n", &threads.to_string(), &dump])
        .stdout(Stdio::piped())
        .spawn()?;
    let so = c.stdout.take().expect("piped stdout");
    Ok((Box::new(BufReader::with_capacity(8 << 20, so)), Some(c)))
}

fn cmd_rebody(
    db: &str,
    dump: &str,
    threads: usize,
    limit_pages: Option<u64>,
    sample_out: Option<&str>,
    skip_fts: bool,
) -> anyhow::Result<()> {
    let canon = std::fs::canonicalize(db)?;
    anyhow::ensure!(
        sample_out.is_some() || !canon.ends_with("code/lore/data/lore.db"),
        "refusing to rebody the live {}; copy it first", canon.display()
    );
    let t0 = std::time::Instant::now();
    let conn = if sample_out.is_some() {
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?
    } else {
        rusqlite::Connection::open(db)?
    };
    let mut file = sample_out.map(std::fs::File::create).transpose()?.map(std::io::BufWriter::new);
    let (reader, mut child) = open_dump(dump, threads)?;
    let st = lore_collect::wikirebody::rebody(
        reader,
        &conn,
        limit_pages,
        file.as_mut().map(|f| f as &mut dyn std::io::Write),
    )?;
    if let Some(c) = child.as_mut() {
        if limit_pages.is_some() {
            let _ = c.kill();
        }
        let _ = c.wait();
    }
    eprintln!("{st:#?}");
    eprintln!("rebody: {:.1} min", t0.elapsed().as_secs_f64() / 60.0);
    if sample_out.is_some() {
        return Ok(());
    }
    if !skip_fts {
        let t1 = std::time::Instant::now();
        eprintln!("rebuilding articles_fts");
        conn.execute_batch("INSERT INTO articles_fts(articles_fts) VALUES('rebuild')")?;
        eprintln!("fts rebuild: {:.1} min", t1.elapsed().as_secs_f64() / 60.0);
    }
    // Restores the FTS update trigger dropped for the pass.
    drop(conn);
    lore_db::LoreDb::open(db)?;
    eprintln!("total: {:.1} min", t0.elapsed().as_secs_f64() / 60.0);
    Ok(())
}

fn cmd_aliases_build(db: &str, dump: &str, out: &str, threads: usize, limit_pages: Option<u64>) -> anyhow::Result<()> {
    let out = std::path::PathBuf::from(out);
    let t0 = std::time::Instant::now();
    eprintln!("loading wikipedia titles from {db} (read-only)");
    let titles = lore_collect::wikilinks::load_titles(db)?;
    eprintln!("  {} titles", titles.len());
    let (reader, mut child) = open_dump(dump, threads)?;
    let st = lore_collect::wikilinks::build_aliases(reader, &titles, &out, limit_pages)?;
    let dec_ok = match child.as_mut() {
        Some(c) => {
            if limit_pages.is_some() {
                let _ = c.kill();
            }
            c.wait().map(|s| s.success()).unwrap_or(false)
        }
        None => true,
    };
    eprintln!("{st:#?}");
    eprintln!("runtime: {:.1} min", t0.elapsed().as_secs_f64() / 60.0);
    if limit_pages.is_some() {
        eprintln!("dry run: left at {}", out.with_extension("db.tmp").display());
        return Ok(());
    }
    anyhow::ensure!(st.complete && dec_ok, "incomplete pass (complete={}, lbzip2 ok={dec_ok}); not installing", st.complete);
    lore_collect::wikilinks::install(&out)?;
    let size = std::fs::metadata(&out)?.len();
    eprintln!("wrote {} ({:.1} MB)", out.display(), size as f64 / 1e6);
    Ok(())
}

fn cmd_links_build(db: &str, dump: &str, out: &str, threads: usize, limit_pages: Option<u64>) -> anyhow::Result<()> {
    use std::io::BufReader;
    use std::process::{Command as Proc, Stdio};
    let dump = match dump.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", std::env::var("HOME")?),
        None => dump.to_string(),
    };
    let out = std::path::PathBuf::from(out);
    let t0 = std::time::Instant::now();
    eprintln!("loading wikipedia titles from {db} (read-only)");
    let titles = lore_collect::wikilinks::load_titles(db)?;
    eprintln!("  {} titles", titles.len());

    let mut child = None;
    let reader: Box<dyn std::io::BufRead> = if dump.ends_with(".bz2") {
        let mut c = Proc::new("lbzip2")
            .args(["-dc", "-n", &threads.to_string(), &dump])
            .stdout(Stdio::piped())
            .spawn()?;
        let so = c.stdout.take().expect("piped stdout");
        child = Some(c);
        Box::new(BufReader::with_capacity(8 << 20, so))
    } else {
        Box::new(BufReader::with_capacity(8 << 20, std::fs::File::open(&dump)?))
    };
    let st = lore_collect::wikilinks::build_links(reader, &titles, &out, limit_pages)?;
    let dec_ok = match child.as_mut() {
        Some(c) => {
            if limit_pages.is_some() {
                let _ = c.kill();
            }
            c.wait().map(|s| s.success()).unwrap_or(false)
        }
        None => true,
    };
    eprintln!("{st:#?}");
    eprintln!("runtime: {:.1} min", t0.elapsed().as_secs_f64() / 60.0);
    let tmp = out.with_extension("db.tmp");
    if limit_pages.is_some() {
        eprintln!("dry run: left at {}", tmp.display());
        return Ok(());
    }
    anyhow::ensure!(st.complete && dec_ok, "incomplete pass (complete={}, lbzip2 ok={dec_ok}); not installing", st.complete);
    lore_collect::wikilinks::install(&out)?;
    let size = std::fs::metadata(&out)?.len();
    eprintln!("wrote {} ({:.1} MB)", out.display(), size as f64 / 1e6);
    Ok(())
}

fn cmd_wikidata_build(dump: &str, out: &str, threads: usize, workers: usize, limit: Option<u64>) -> anyhow::Result<()> {
    use std::io::BufReader;
    use std::process::{Command as Proc, Stdio};
    let dump = match dump.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", std::env::var("HOME")?),
        None => dump.to_string(),
    };
    let t0 = std::time::Instant::now();
    let mut child = None;
    let reader: Box<dyn std::io::BufRead + Send> = if dump == "-" {
        Box::new(BufReader::with_capacity(8 << 20, std::io::stdin()))
    } else if dump.ends_with(".bz2") {
        let mut c = Proc::new("lbzip2").args(["-dc", "-n", &threads.to_string(), &dump]).stdout(Stdio::piped()).spawn()?;
        let so = c.stdout.take().expect("piped stdout");
        child = Some(c);
        Box::new(BufReader::with_capacity(8 << 20, so))
    } else {
        Box::new(BufReader::with_capacity(8 << 20, std::fs::File::open(&dump)?))
    };
    let st = lore_collect::wikidata::build(reader, std::path::Path::new(out), workers, limit)?;
    if let Some(mut c) = child {
        if limit.is_some() {
            let _ = c.kill();
        }
        let _ = c.wait();
    }
    eprintln!(
        "wikidata: {} lines, {} items, {} props, {} enwiki, {} claims, {} errors in {:.0}s; peak rss {} MiB",
        st.lines, st.items, st.props, st.enwiki, st.claims, st.errors, t0.elapsed().as_secs_f64(), st.peak_rss_mib
    );
    Ok(())
}

fn cmd_images_build(db: &str, dump: &str, out: &str, threads: usize, limit_pages: Option<u64>) -> anyhow::Result<()> {
    use std::io::BufReader;
    use std::process::{Command as Proc, Stdio};
    let dump = match dump.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", std::env::var("HOME")?),
        None => dump.to_string(),
    };
    let out = std::path::PathBuf::from(out);
    let t0 = std::time::Instant::now();
    eprintln!("loading wikipedia titles from {db} (read-only)");
    let titles = lore_collect::wikilinks::load_titles(db)?;
    eprintln!("  {} titles", titles.len());

    let mut child = None;
    let reader: Box<dyn std::io::BufRead> = if dump.ends_with(".bz2") {
        let mut c = Proc::new("lbzip2")
            .args(["-dc", "-n", &threads.to_string(), &dump])
            .stdout(Stdio::piped())
            .spawn()?;
        let so = c.stdout.take().expect("piped stdout");
        child = Some(c);
        Box::new(BufReader::with_capacity(8 << 20, so))
    } else {
        Box::new(BufReader::with_capacity(8 << 20, std::fs::File::open(&dump)?))
    };
    let st = lore_collect::wikiimages::build_images(reader, &titles, &out, limit_pages)?;
    let dec_ok = match child.as_mut() {
        Some(c) => {
            if limit_pages.is_some() {
                let _ = c.kill();
            }
            c.wait().map(|s| s.success()).unwrap_or(false)
        }
        None => true,
    };
    eprintln!("{st:#?}");
    eprintln!("runtime: {:.1} min", t0.elapsed().as_secs_f64() / 60.0);
    let tmp = out.with_extension("db.tmp");
    if limit_pages.is_some() {
        eprintln!("dry run: left at {}", tmp.display());
        return Ok(());
    }
    anyhow::ensure!(st.complete && dec_ok, "incomplete pass (complete={}, lbzip2 ok={dec_ok}); not installing", st.complete);
    lore_collect::wikilinks::install(&out)?;
    let size = std::fs::metadata(&out)?.len();
    eprintln!("wrote {} ({:.1} MB)", out.display(), size as f64 / 1e6);
    Ok(())
}
