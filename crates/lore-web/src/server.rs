//! lore reader: server-rendered, read-only web UI over the lore corpus.
//!
//! Single binary: CSS/JS/favicon are embedded with `include_str!`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use anyhow::Result;
use axum::{
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::{Html, IntoResponse, Json, Redirect, Response},
    routing::get,
    Router,
};
use lore_core::Article;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use tower_http::trace::TraceLayer;

const CSS: &str = include_str!("../assets/style.css");
const JS: &str = include_str!("../assets/app.js");
const FAVICON: &str = include_str!("../assets/favicon.svg");
const POOL: usize = 4;

// ------------------------------------------------------------------
// State
// ------------------------------------------------------------------

/// Reading levels, in switcher order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Level {
    Original,
    Core,
    Intro,
    Intermediate,
    Expert,
}

impl Level {
    fn label(self) -> &'static str {
        match self {
            Level::Original => "Original",
            Level::Core => "Core",
            Level::Intro => "Intro",
            Level::Intermediate => "Intermediate",
            Level::Expert => "Expert",
        }
    }
    fn from_suffix(s: &str) -> Option<Self> {
        match s {
            "compressed" => Some(Level::Core),
            "intro" => Some(Level::Intro),
            "intermediate" => Some(Level::Intermediate),
            "expert" => Some(Level::Expert),
            _ => None,
        }
    }
}

/// parent slug -> derived versions, and child slug -> parent slug.
/// Built once at startup from the (small, indexed) compressed/leveled stages,
/// because `parent_slug` has no index and a lookup scans 10M rows.
#[derive(Default)]
struct Levels {
    children: HashMap<String, Vec<(Level, String)>>,
    parent: HashMap<String, String>,
}

struct AppState {
    pool: Vec<Mutex<lore_db::LoreDb>>,
    next: AtomicUsize,
    levels: Levels,
    total: u64,
    semantic: Option<Semantic>,
    home: crate::home::HomeIndex,
}

/// Optional semantic search: a flat vector store plus the embeddings server
/// used for queries. Configured via `LORE_VEC_DIR` and `LORE_EMBED_URL`.
struct Semantic {
    dir: std::path::PathBuf,
    index: RwLock<Option<Arc<lore_embed::vecstore::VecIndex>>>,
    embedder: lore_embed::openai::OpenAiEmbedder,
}

impl Semantic {
    fn from_env() -> Option<Self> {
        let dir = std::env::var("LORE_VEC_DIR").ok()?;
        let url = std::env::var("LORE_EMBED_URL").ok()?;
        let dir = std::path::PathBuf::from(dir);
        let index = Self::load(&dir);
        let dims = index.as_ref().map(|i| i.meta.dims).unwrap_or(512);
        let model = index
            .as_ref()
            .map(|i| i.meta.model.clone())
            .unwrap_or_else(|| "Qwen/Qwen3-Embedding-0.6B".into());
        Some(Self {
            dir,
            index: RwLock::new(index),
            embedder: lore_embed::openai::OpenAiEmbedder::new(
                &url,
                &model,
                dims,
                std::time::Duration::from_secs(3),
            ),
        })
    }

    fn load(dir: &std::path::Path) -> Option<Arc<lore_embed::vecstore::VecIndex>> {
        match lore_embed::vecstore::VecIndex::open(dir) {
            Ok(i) if !i.is_empty() => {
                tracing::info!(vectors = i.len(), dims = i.meta.dims, "vector store loaded");
                Some(Arc::new(i))
            }
            Ok(_) => None,
            Err(e) => {
                tracing::warn!("no vector store at {}: {e:#}", dir.display());
                None
            }
        }
    }

    fn current(&self) -> Option<Arc<lore_embed::vecstore::VecIndex>> {
        self.index.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Re-map the store if the backfill has appended to it.
    fn refresh(&self) {
        let cur = self.current().map(|i| i.len()).unwrap_or(0);
        if let Some(new) = Self::load(&self.dir) {
            if new.len() > cur {
                *self.index.write().unwrap_or_else(|e| e.into_inner()) = Some(new);
            }
        }
    }
}

impl AppState {
    fn with_db<T>(&self, f: impl FnOnce(&lore_db::LoreDb) -> Result<T>) -> Result<T> {
        let i = self.next.fetch_add(1, Ordering::Relaxed) % self.pool.len();
        let db = self.pool[i].lock().unwrap_or_else(|e| e.into_inner());
        f(&db)
    }
}

fn load_levels(db: &lore_db::LoreDb) -> Result<Levels> {
    let mut lv = Levels::default();
    let mut stmt = db.conn().prepare(
        "SELECT slug, parent_slug FROM articles
         WHERE stage IN ('compressed','leveled') AND parent_slug IS NOT NULL",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let slug: String = r.get(0)?;
        let parent: String = r.get(1)?;
        let Some(level) = slug
            .strip_prefix(parent.as_str())
            .and_then(|s| s.strip_prefix('-'))
            .and_then(Level::from_suffix)
        else {
            continue;
        };
        lv.parent.insert(slug.clone(), parent.clone());
        lv.children.entry(parent).or_default().push((level, slug));
    }
    for v in lv.children.values_mut() {
        v.sort();
    }
    Ok(lv)
}

/// Start the reader on the given port, backed by the DB at `db_path` (opened read-only).
pub async fn serve(db_path: String, port: u16) -> Result<()> {
    let pool = (0..POOL)
        .map(|_| lore_db::LoreDb::open_readonly(&db_path).map(Mutex::new))
        .collect::<Result<Vec<_>>>()?;
    let (levels, total) = {
        let db = pool[0].lock().unwrap();
        let levels = load_levels(&db)?;
        // max(rowid) is instant; COUNT(*) over 10M rows is not.
        let total: i64 = db
            .conn()
            .query_row("SELECT COALESCE(MAX(rowid),0) FROM articles", [], |r| r.get(0))?;
        (levels, total as u64)
    };
    tracing::info!(
        parents = levels.children.len(),
        total,
        "loaded level index"
    );
    let home = crate::home::HomeIndex::load(&pool[0].lock().unwrap())?;
    let semantic = Semantic::from_env();
    tracing::info!(enabled = semantic.is_some(), "semantic search");
    let state = Arc::new(AppState {
        pool,
        next: AtomicUsize::new(0),
        levels,
        total,
        semantic,
        home,
    });
    if state.semantic.is_some() {
        let st = state.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(300));
            tick.tick().await;
            loop {
                tick.tick().await;
                let st = st.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    if let Some(s) = &st.semantic {
                        s.refresh();
                    }
                })
                .await;
            }
        });
    }

    let app = Router::new()
        .route("/", get(index_handler))
        .route("/search", get(search_page_handler))
        .route("/article/{slug}", get(article_handler))
        .route("/random", get(random_handler))
        .route("/api/suggest", get(suggest_handler))
        .route("/api/article/{slug}", get(article_json_handler))
        .route("/api/search", get(search_json_handler))
        .route("/api/stats", get(stats_handler))
        .route("/healthz", get(|| async { "ok" }))
        .route("/static/style.css", get(|| async { asset(CSS, "text/css; charset=utf-8") }))
        .route("/static/app.js", get(|| async { asset(JS, "text/javascript; charset=utf-8") }))
        .route("/favicon.svg", get(|| async { asset(FAVICON, "image/svg+xml") }))
        .layer(TraceLayer::new_for_http())
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}")).await?;
    tracing::info!("lore-web listening on http://0.0.0.0:{port}");
    axum::serve(listener, app).await?;
    Ok(())
}

fn asset(body: &'static str, ctype: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, ctype),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        body,
    )
        .into_response()
}

async fn blocking<T: Send + 'static>(
    state: &Arc<AppState>,
    f: impl FnOnce(&AppState) -> Result<T> + Send + 'static,
) -> Result<T> {
    let state = state.clone();
    tokio::task::spawn_blocking(move || f(&state))
        .await
        .map_err(|e| anyhow::anyhow!(e))?
}

fn err500(e: anyhow::Error) -> Response {
    tracing::error!("{e:#}");
    (StatusCode::INTERNAL_SERVER_ERROR, "internal error").into_response()
}

// ------------------------------------------------------------------
// Queries
// ------------------------------------------------------------------

#[derive(Serialize)]
struct Hit {
    slug: String,
    title: String,
    source: String,
    domains: Vec<String>,
    /// Snippet with \u{2}..\u{3} marking matches (unescaped).
    #[serde(skip)]
    snippet_raw: String,
    snippet: String,
}

/// Turn free text into a safe FTS5 query: every token quoted, implicit AND.
fn fts_query(q: &str) -> Option<String> {
    let toks: Vec<String> = q
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .take(12)
        .map(|t| format!("\"{t}\""))
        .collect();
    (!toks.is_empty()).then(|| toks.join(" "))
}

fn slugify(q: &str) -> String {
    let mut out = String::new();
    for c in q.trim().chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

fn parse_domains(s: &str) -> Vec<String> {
    serde_json::from_str(s).unwrap_or_default()
}

fn search(db: &lore_db::LoreDb, q: &str, limit: usize) -> Result<Vec<Hit>> {
    let Some(fq) = fts_query(q) else {
        return Ok(vec![]);
    };
    let conn = db.conn();
    let mut hits: Vec<Hit> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut titles = std::collections::HashSet::new();

    // 1. exact slug match (instant, via primary key)
    let exact = conn
        .query_row(
            "SELECT slug, title, source, domains, substr(body, 1, 240) FROM articles WHERE slug = ?1",
            params![slugify(q)],
            |r| {
                Ok(Hit {
                    slug: r.get(0)?,
                    title: r.get(1)?,
                    source: r.get(2)?,
                    domains: parse_domains(&r.get::<_, String>(3)?),
                    snippet_raw: r.get::<_, String>(4)? + "…",
                    snippet: String::new(),
                })
            },
        )
        .optional()?;
    if let Some(h) = exact {
        seen.insert(h.slug.clone());
        titles.insert(h.title.to_lowercase());
        hits.push(h);
    }

    // 2. title matches, then 3. body matches. Title postings are small,
    // so ranking them is fast; body ranking on common words can take seconds.
    let sql = "SELECT a.slug, a.title, a.source, a.domains,
                      snippet(articles_fts, 1, char(2), char(3), '…', 28)
               FROM articles_fts JOIN articles a ON a.rowid = articles_fts.rowid
               WHERE articles_fts MATCH ?1 ORDER BY rank LIMIT ?2";
    for (query, n) in [(format!("{{title}} : {fq}"), 10), (fq.clone(), limit)] {
        if hits.len() >= limit {
            break;
        }
        let mut stmt = conn.prepare_cached(sql)?;
        let mut rows = stmt.query(params![query, n as i64])?;
        while let Some(r) = rows.next()? {
            let slug: String = r.get(0)?;
            let title: String = r.get(1)?;
            if !seen.insert(slug.clone()) || !titles.insert(title.to_lowercase()) {
                continue;
            }
            hits.push(Hit {
                slug,
                title,
                source: r.get(2)?,
                domains: parse_domains(&r.get::<_, String>(3)?),
                snippet_raw: r.get(4)?,
                snippet: String::new(),
            });
        }
    }
    hits.truncate(limit);
    for h in &mut hits {
        h.snippet = esc(&h.snippet_raw)
            .replace('\u{2}', "<mark>")
            .replace('\u{3}', "</mark>");
    }
    Ok(hits)
}

/// Load display rows for rowids (vector hits), preserving order.
fn hits_by_rowid(db: &lore_db::LoreDb, ids: &[u32]) -> Result<Vec<Hit>> {
    let mut stmt = db.conn().prepare_cached(
        "SELECT slug, title, source, domains, substr(body, 1, 260) FROM articles WHERE rowid = ?1",
    )?;
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let row = stmt
            .query_row(params![*id as i64], |r| {
                Ok(Hit {
                    slug: r.get(0)?,
                    title: r.get(1)?,
                    source: r.get(2)?,
                    domains: parse_domains(&r.get::<_, String>(3)?),
                    snippet_raw: r.get::<_, String>(4)? + "…",
                    snippet: String::new(),
                })
            })
            .optional()?;
        out.extend(row);
    }
    for h in &mut out {
        h.snippet = esc(&h.snippet_raw);
    }
    Ok(out)
}

/// FTS + semantic, fused with reciprocal rank fusion. The exact-slug hit (if
/// any) stays pinned first. Falls back to FTS alone if semantic is off or the
/// embeddings server is unreachable.
fn hybrid_search(s: &AppState, q: &str, limit: usize) -> Result<(Vec<Hit>, bool)> {
    let fts = s.with_db(|db| search(db, q, limit))?;
    let Some(sem) = &s.semantic else {
        return Ok((fts, false));
    };
    let Some(index) = sem.current() else {
        return Ok((fts, false));
    };
    let qv = match sem.embedder.embed_query(q) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("query embedding failed, FTS only: {e:#}");
            return Ok((fts, false));
        }
    };
    let ids: Vec<u32> = index.search(&qv, limit, 400).into_iter().map(|(id, _)| id).collect();
    let vec_hits = s.with_db(|db| hits_by_rowid(db, &ids))?;

    let pinned = fts
        .first()
        .filter(|h| h.slug == slugify(q))
        .map(|h| h.slug.clone());
    const K: f32 = 60.0;
    let mut score: HashMap<String, f32> = HashMap::new();
    let mut rows: HashMap<String, Hit> = HashMap::new();
    for list in [fts, vec_hits] {
        for (rank, h) in list.into_iter().enumerate() {
            *score.entry(h.slug.clone()).or_default() += 1.0 / (K + rank as f32 + 1.0);
            // prefer the FTS row (it has highlighted snippets)
            rows.entry(h.slug.clone()).or_insert(h);
        }
    }
    let mut order: Vec<(String, f32)> = score.into_iter().collect();
    order.sort_by(|a, b| b.1.total_cmp(&a.1));
    if let Some(p) = &pinned {
        if let Some(i) = order.iter().position(|(s, _)| s == p) {
            let e = order.remove(i);
            order.insert(0, e);
        }
    }
    let mut titles = std::collections::HashSet::new();
    let out = order
        .into_iter()
        .filter_map(|(slug, _)| rows.remove(&slug))
        .filter(|h| titles.insert(h.title.to_lowercase()))
        .take(limit)
        .collect();
    Ok((out, true))
}

/// Semantic neighbours of an article, if it has a vector.
fn neighbours(s: &AppState, slug: &str, k: usize) -> Result<Vec<(String, String)>> {
    let Some(index) = s.semantic.as_ref().and_then(|x| x.current()) else {
        return Ok(vec![]);
    };
    let rowid: Option<i64> = s.with_db(|db| {
        Ok(db
            .conn()
            .query_row("SELECT rowid FROM articles WHERE slug = ?1", params![slug], |r| r.get(0))
            .optional()?)
    })?;
    let Some(pos) = rowid.and_then(|r| index.position(r as u32)) else {
        return Ok(vec![]);
    };
    let v = index.vector(pos);
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-12);
    let v: Vec<f32> = v.into_iter().map(|x| x / n).collect();
    let ids: Vec<u32> = index
        .search(&v, k + 1, 200)
        .into_iter()
        .map(|(id, _)| id)
        .filter(|id| Some(*id as i64) != rowid)
        .take(k)
        .collect();
    let hits = s.with_db(|db| hits_by_rowid(db, &ids))?;
    Ok(hits.into_iter().map(|h| (h.slug, h.title)).collect())
}

struct Related {
    items: Vec<(String, String)>, // slug, title
    total: usize,
}

fn related(db: &lore_db::LoreDb, slug: &str, skip: &[&str]) -> Result<Related> {
    let conn = db.conn();
    let mut stmt = conn.prepare_cached(
        "SELECT CASE WHEN l.src_slug = ?1 THEN l.dst_slug ELSE l.src_slug END AS other,
                COALESCE(a.title, '')
         FROM article_links l
         LEFT JOIN articles a ON a.slug = (CASE WHEN l.src_slug = ?1 THEN l.dst_slug ELSE l.src_slug END)
         WHERE l.src_slug = ?1 OR l.dst_slug = ?1
         LIMIT 200",
    )?;
    let mut items = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut rows = stmt.query(params![slug])?;
    while let Some(r) = rows.next()? {
        let other: String = r.get(0)?;
        if skip.contains(&other.as_str()) || !seen.insert(other.clone()) {
            continue;
        }
        let title: String = r.get(1)?;
        items.push((other, title));
    }
    let total = items.len();
    items.truncate(8);
    Ok(Related { items, total })
}

fn random_slug(db: &lore_db::LoreDb, max: u64) -> Result<Option<String>> {
    // Random rowid probe instead of ORDER BY RANDOM() over 10M rows.
    // Prefer articles with some substance.
    let mut fallback = None;
    for _ in 0..12 {
        let n = (rand_u64() % max.max(1)) as i64 + 1;
        let row: Option<(String, i64)> = db
            .conn()
            .query_row(
                "SELECT slug, length(body) FROM articles WHERE rowid >= ?1 LIMIT 1",
                params![n],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((slug, len)) = row {
            if len > 1500 {
                return Ok(Some(slug));
            }
            fallback.get_or_insert(slug);
        }
    }
    Ok(fallback)
}

fn rand_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    );
    h.finish()
}

// ------------------------------------------------------------------
// Rendering
// ------------------------------------------------------------------

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            _ => o.push(c),
        }
    }
    o
}

fn fmt_count(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}

const ICON_RANDOM: &str = r#"<svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M16 3h5v5"/><path d="M4 20 21 3"/><path d="M21 16v5h-5"/><path d="m15 15 6 6"/><path d="M4 4l5 5"/></svg>"#;
const ICON_SEARCH: &str = r#"<svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" aria-hidden="true"><circle cx="11" cy="11" r="7"/><path d="m20 20-3.5-3.5"/></svg>"#;

fn page(title: &str, total: u64, q: &str, show_search: bool, main: &str) -> Html<String> {
    let title = esc(title);
    let q = esc(q);
    let placeholder = format!("Search {} articles", fmt_count(total));
    let search = if show_search {
        format!(
            r#"<form class="search" action="/search" role="search">{ICON_SEARCH}<input name="q" value="{q}" placeholder="{placeholder}" aria-label="Search" autocomplete="off" spellcheck="false"></form>"#
        )
    } else {
        String::new()
    };
    Html(format!(
        r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<meta name="color-scheme" content="light dark">
<meta name="theme-color" content="#fbfaf8" media="(prefers-color-scheme: light)">
<meta name="theme-color" content="#121212" media="(prefers-color-scheme: dark)">
<title>{title}</title>
<link rel="icon" href="/favicon.svg" type="image/svg+xml">
<link rel="stylesheet" href="/static/style.css">
<script src="/static/app.js" defer></script>
</head>
<body>
<header class="top"><div class="top-in">
<a class="wordmark" href="/">lore</a>
{search}
<a class="icon-btn" href="/random" title="Random article" aria-label="Random article">{ICON_RANDOM}</a>
</div></header>
{main}
</body>
</html>"##
    ))
}

/// Wikipedia raw bodies are plaintext with section titles as bare short lines.
/// Promote those to `## ` headings so they render and appear in the TOC.
fn promote_bare_headings(body: &str) -> String {
    if body.lines().any(|l| l.starts_with('#')) {
        return body.to_string();
    }
    let lines: Vec<&str> = body.lines().collect();
    let mut out = String::with_capacity(body.len() + 64);
    for (i, l) in lines.iter().enumerate() {
        let t = l.trim();
        let prev_blank = i == 0 || lines[i - 1].trim().is_empty();
        let next_blank = lines.get(i + 1).is_none_or(|n| n.trim().is_empty());
        let looks_heading = i > 0
            && prev_blank
            && next_blank
            && !t.is_empty()
            && t.len() <= 60
            && !t.ends_with(['.', ':', ',', ';', '?', '!', ')'])
            && t.chars().next().is_some_and(|c| c.is_uppercase())
            && t.split_whitespace().count() <= 8;
        if looks_heading {
            out.push_str("## ");
        }
        out.push_str(l);
        out.push('\n');
    }
    out
}

/// Render markdown, assigning ids to h2/h3 and returning the TOC entries.
fn render_body(md: &str) -> (String, Vec<(u8, String, String)>) {
    use pulldown_cmark::{html, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

    let events: Vec<Event> = Parser::new_ext(md, Options::all()).collect();
    let mut toc = Vec::new();
    let mut out: Vec<Event> = Vec::with_capacity(events.len());
    let mut used = std::collections::HashSet::new();
    let mut i = 0;
    while i < events.len() {
        if let Event::Start(Tag::Heading { level, .. }) = &events[i] {
            // collect heading text
            let mut j = i + 1;
            let mut text = String::new();
            while j < events.len() && !matches!(events[j], Event::End(TagEnd::Heading(_))) {
                if let Event::Text(t) | Event::Code(t) = &events[j] {
                    text.push_str(t);
                }
                j += 1;
            }
            // a leading heading just restates the title; drop it
            if i == 0 {
                i = j + 1;
                continue;
            }
            // demote h1 inside body to h2: the page title is the h1
            let lvl = match level {
                HeadingLevel::H1 | HeadingLevel::H2 => 2u8,
                HeadingLevel::H3 => 3,
                _ => 4,
            };
            let mut id = slugify(&text);
            if id.is_empty() {
                id = "section".into();
            }
            let base = id.clone();
            let mut k = 2;
            while !used.insert(id.clone()) {
                id = format!("{base}-{k}");
                k += 1;
            }
            if lvl <= 3 {
                toc.push((lvl, id.clone(), text.clone()));
            }
            out.push(Event::Html(
                format!(r#"<h{lvl} id="{id}">"#).into(),
            ));
            for e in &events[i + 1..j] {
                out.push(e.clone());
            }
            out.push(Event::Html(format!("</h{lvl}>\n").into()));
            i = j + 1;
            continue;
        }
        // never pass raw HTML from corpus through
        match &events[i] {
            Event::Html(h) | Event::InlineHtml(h) => out.push(Event::Text(h.clone())),
            e => out.push(e.clone()),
        }
        i += 1;
    }
    let mut s = String::new();
    html::push_html(&mut s, out.into_iter());
    (s, toc)
}

/// Strip trailing " (intro)" etc. from derived titles.
fn clean_title(t: &str) -> &str {
    for suf in [" (compressed)", " (intro)", " (intermediate)", " (expert)"] {
        if let Some(s) = t.strip_suffix(suf) {
            return s;
        }
    }
    t
}

fn source_str(s: &lore_core::Source) -> String {
    serde_json::to_value(s)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn source_label(s: &str) -> String {
    match s {
        "wikipedia" => "Wikipedia".into(),
        "stackexchange" => "Stack Exchange".into(),
        "arxiv" => "arXiv".into(),
        "fineweb-edu" => "FineWeb-Edu".into(),
        "s2orc" => "S2ORC".into(),
        "openstax" => "OpenStax".into(),
        "patent" => "Patents".into(),
        "nasa" => "NASA".into(),
        "nist" => "NIST".into(),
        "openalex" => "OpenAlex".into(),
        other => other.into(),
    }
}

struct ArticleView {
    article: Article,
    display_title: String,
    levels: Vec<(Level, String)>, // includes Original
    current: Level,
    related: Related,
}

fn render_article(v: &ArticleView, total: u64) -> Html<String> {
    let a = &v.article;
    let mut meta: Vec<String> = a.domains.iter().map(|d| esc(d)).collect();
    meta.push(esc(&source_label(source_str(&a.source).as_str())));
    let meta = meta.join(r#"<span class="dot">·</span>"#);

    let switcher = if v.levels.len() > 1 {
        let items: String = v
            .levels
            .iter()
            .map(|(lvl, slug)| {
                let cur = if *lvl == v.current {
                    r#" aria-current="page" class="on""#
                } else {
                    ""
                };
                format!(
                    r#"<a href="/article/{}"{cur}>{}</a>"#,
                    esc(slug),
                    lvl.label()
                )
            })
            .collect();
        format!(r#"<nav class="levels" aria-label="Reading level">{items}</nav>"#)
    } else {
        String::new()
    };

    let md = if source_str(&a.source).as_str() == "wikipedia" && v.current == Level::Original {
        promote_bare_headings(&a.body)
    } else {
        a.body.clone()
    };
    let (body_html, toc) = render_body(&md);

    let toc_html = if toc.len() >= 2 {
        let items: String = toc
            .iter()
            .map(|(lvl, id, text)| {
                format!(
                    r##"<li class="l{lvl}"><a href="#{id}">{}</a></li>"##,
                    esc(text)
                )
            })
            .collect();
        format!(
            r#"<section class="rail-box toc"><h2>On this page</h2><ol>{items}</ol></section>"#
        )
    } else {
        String::new()
    };

    let rel_html = if v.related.items.is_empty() {
        String::new()
    } else {
        let items: String = v
            .related
            .items
            .iter()
            .map(|(slug, title)| {
                let t = if title.is_empty() { slug } else { title };
                format!(
                    r#"<li><a href="/article/{}">{}</a></li>"#,
                    esc(slug),
                    esc(clean_title(t))
                )
            })
            .collect();
        let more = v.related.total.saturating_sub(v.related.items.len());
        let more = if more > 0 {
            format!(r#"<p class="more">+{more} linked</p>"#)
        } else {
            String::new()
        };
        format!(
            r#"<section class="rail-box related"><h2>Related in lore</h2><ul>{items}</ul>{more}</section>"#
        )
    };

    let rail = if toc_html.is_empty() && rel_html.is_empty() {
        String::new()
    } else {
        format!(r#"<aside class="rail">{toc_html}{rel_html}</aside>"#)
    };

    let main = format!(
        r#"<main class="article-wrap{norail}">
<article class="article">
<p class="meta">{meta}</p>
<h1 class="title">{title}</h1>
{switcher}
<div class="prose">{body_html}</div>
</article>
{rail}
</main>"#,
        norail = if rail.is_empty() { " no-rail" } else { "" },
        title = esc(&v.display_title),
    );
    page(&format!("{} — lore", v.display_title), total, "", true, &main)
}

fn render_results(q: &str, hits: &[Hit], total: u64, ms: u128, semantic: bool) -> Html<String> {
    let body = if hits.is_empty() {
        format!(
            r#"<p class="empty">No results for “{}”.</p>"#,
            esc(q)
        )
    } else {
        hits.iter()
            .map(|h| {
                let mut meta: Vec<String> = h.domains.iter().map(|d| esc(d)).collect();
                meta.push(esc(&source_label(&h.source)));
                format!(
                    r#"<li class="hit"><a href="/article/{slug}"><span class="hit-meta">{meta}</span><span class="hit-title">{title}</span><span class="hit-snip">{snip}</span></a></li>"#,
                    slug = esc(&h.slug),
                    meta = meta.join(" · "),
                    title = esc(clean_title(&h.title)),
                    snip = h.snippet,
                )
            })
            .collect::<String>()
    };
    let main = format!(
        r#"<main class="results">
<p class="results-meta">{n} results for <strong>{q}</strong> <span>· {mode} · {ms} ms</span></p>
<ol class="hits">{body}</ol>
</main>"#,
        n = hits.len(),
        q = esc(q),
        mode = if semantic { "keyword + semantic" } else { "keyword" },
    );
    page(&format!("{q} — lore search"), total, q, true, &main)
}

fn not_found(total: u64, slug: &str) -> Response {
    let main = format!(
        r#"<main class="results"><p class="empty">No article at <code>{}</code>. Try <a href="/search?q={}">searching</a>.</p></main>"#,
        esc(slug),
        esc(&slug.replace('-', "+"))
    );
    (StatusCode::NOT_FOUND, page("Not found — lore", total, "", true, &main)).into_response()
}

// ------------------------------------------------------------------
// Handlers
// ------------------------------------------------------------------

async fn index_handler(State(state): State<Arc<AppState>>) -> Response {
    let total = state.total;
    let main = blocking(&state, move |s| {
        s.with_db(|db| crate::home::render_main(db, &s.home, s.total))
    })
    .await;
    match main {
        Ok(main) => page("lore", total, "", false, &main).into_response(),
        Err(e) => err500(e),
    }
}

async fn suggest_handler(
    State(state): State<Arc<AppState>>,
    Query(params): Query<SearchQuery>,
) -> Response {
    let q = params.q;
    match blocking(&state, move |s| s.with_db(|db| crate::home::suggest(db, &q, 6))).await {
        Ok(items) => Json(items).into_response(),
        Err(e) => err500(e),
    }
}

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
}

async fn search_page_handler(
    State(state): State<Arc<AppState>>,
    Query(params): Query<SearchQuery>,
) -> Response {
    let q = params.q.trim().to_string();
    if q.is_empty() {
        return Redirect::to("/").into_response();
    }
    let total = state.total;
    let qq = q.clone();
    let t = std::time::Instant::now();
    match blocking(&state, move |s| hybrid_search(s, &qq, 30)).await {
        Ok((hits, sem)) => render_results(&q, &hits, total, t.elapsed().as_millis(), sem).into_response(),
        Err(e) => err500(e),
    }
}

async fn search_json_handler(
    State(state): State<Arc<AppState>>,
    Query(params): Query<SearchQuery>,
) -> Response {
    let q = params.q;
    match blocking(&state, move |s| hybrid_search(s, &q, 30)).await {
        Ok((hits, _)) => Json(hits).into_response(),
        Err(e) => err500(e),
    }
}

async fn article_handler(
    State(state): State<Arc<AppState>>,
    Path(slug): Path<String>,
) -> Response {
    let total = state.total;
    let s2 = slug.clone();
    let res = blocking(&state, move |s| {
        let Some(article) = s.with_db(|db| db.get_article(&s2))? else {
            return Ok(None);
        };
        let base = s.levels.parent.get(&article.slug).cloned().unwrap_or_else(|| article.slug.clone());
        let mut levels = Vec::new();
        if let Some(kids) = s.levels.children.get(&base) {
            levels.push((Level::Original, base.clone()));
            levels.extend(kids.iter().cloned());
        }
        let current = levels
            .iter()
            .find(|(_, sl)| *sl == article.slug)
            .map(|(l, _)| *l)
            .unwrap_or(Level::Original);
        let skip: Vec<&str> = levels.iter().map(|(_, s)| s.as_str()).collect();
        let mut related = s.with_db(|db| related(db, &base, &skip))?;
        if related.items.len() < 8 {
            let have: std::collections::HashSet<String> =
                related.items.iter().map(|(sl, _)| sl.clone()).collect();
            for (sl, t) in neighbours(s, &base, 8).unwrap_or_default() {
                if related.items.len() >= 8 {
                    break;
                }
                if !have.contains(&sl) && !skip.contains(&sl.as_str()) {
                    related.items.push((sl, t));
                    related.total += 1;
                }
            }
        }
        let display_title = if base != article.slug {
            s.with_db(|db| db.get_article(&base))?
                .map(|p| p.title)
                .unwrap_or_else(|| clean_title(&article.title).to_string())
        } else {
            article.title.clone()
        };
        Ok(Some(ArticleView {
            article,
            display_title,
            levels,
            current,
            related,
        }))
    })
    .await;
    match res {
        Ok(Some(v)) => render_article(&v, total).into_response(),
        Ok(None) => not_found(total, &slug),
        Err(e) => err500(e),
    }
}

async fn article_json_handler(
    State(state): State<Arc<AppState>>,
    Path(slug): Path<String>,
) -> Response {
    match blocking(&state, move |s| s.with_db(|db| db.get_article(&slug))).await {
        Ok(Some(a)) => Json(a).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, "article not found").into_response(),
        Err(e) => err500(e),
    }
}

async fn random_handler(State(state): State<Arc<AppState>>) -> Response {
    let max = state.total;
    match blocking(&state, move |s| s.with_db(|db| random_slug(db, max))).await {
        Ok(Some(slug)) => Redirect::to(&format!("/article/{slug}")).into_response(),
        Ok(None) => Redirect::to("/").into_response(),
        Err(e) => err500(e),
    }
}

#[derive(Serialize)]
struct StatsResponse {
    total: u64,
    leveled_parents: usize,
}

async fn stats_handler(State(state): State<Arc<AppState>>) -> Response {
    Json(StatsResponse {
        total: state.total,
        leveled_parents: state.levels.children.len(),
    })
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fts_query_quotes_tokens() {
        assert_eq!(fts_query("foo-bar \"baz"), Some("\"foo\" \"bar\" \"baz\"".into()));
        assert_eq!(fts_query("  ()  "), None);
    }

    #[test]
    fn promotes_wiki_headings() {
        let md = promote_bare_headings("Intro text here.\n\nHistory\n\nBody.\n");
        assert!(md.contains("## History"));
    }

    #[test]
    fn toc_ids_unique() {
        let (_, toc) = render_body("intro\n\n## A\n\ntext\n\n## A\n");
        assert_eq!(toc[0].1, "a");
        assert_eq!(toc[1].1, "a-2");
    }

    #[test]
    fn raw_html_escaped() {
        let (h, _) = render_body("<script>x</script>");
        assert!(!h.contains("<script>"));
    }
}
