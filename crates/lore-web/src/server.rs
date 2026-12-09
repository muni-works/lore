//! lore reader: server-rendered, read-only web UI over the lore corpus.
//!
//! Single binary: CSS/JS/favicon are embedded with `include_str!`.

use std::sync::Arc;

use anyhow::Result;
use axum::{
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::{Html, IntoResponse, Json, Redirect, Response},
    routing::get,
    Router,
};
use lore_query::{clean_title, slugify, ArticleView, Level, Lore};
use serde::{Deserialize, Serialize};
use tower_http::trace::TraceLayer;

const CSS: &str = include_str!("../assets/style.css");
const JS: &str = include_str!("../assets/app.js");
const FAVICON: &str = include_str!("../assets/favicon.svg");

// ------------------------------------------------------------------
// State
// ------------------------------------------------------------------

/// The shared query layer plus the reader's own home-page index.
struct AppState {
    lore: Lore,
    home: crate::home::HomeIndex,
}

impl std::ops::Deref for AppState {
    type Target = Lore;
    fn deref(&self) -> &Lore {
        &self.lore
    }
}

/// Search hit as `/api/search` serves it: snippet is escaped HTML with `<mark>`.
#[derive(Serialize)]
struct Hit {
    slug: String,
    title: String,
    source: String,
    domains: Vec<String>,
    snippet: String,
}

impl Hit {
    fn from_query(h: lore_query::Hit) -> Self {
        let snippet = esc(&h.snippet)
            .replace(lore_query::MARK_START, "<mark>")
            .replace(lore_query::MARK_END, "</mark>");
        Hit {
            slug: h.slug,
            title: h.title,
            source: h.source,
            domains: h.domains,
            snippet,
        }
    }
}

fn hybrid_search(s: &AppState, q: &str, limit: usize) -> Result<(Vec<Hit>, bool)> {
    let r = s.search(q, limit)?;
    Ok((r.hits.into_iter().map(Hit::from_query).collect(), r.semantic))
}

/// Start the reader on the given port, backed by the DB at `db_path` (opened read-only).
pub async fn serve(db_path: String, port: u16) -> Result<()> {
    let (lore, home) = tokio::task::spawn_blocking(move || -> Result<_> {
        let lore = Lore::open(&db_path)?;
        let home = lore.with_db(crate::home::HomeIndex::load)?;
        Ok((lore, home))
    })
    .await??;
    let state = Arc::new(AppState { lore, home });
    tracing::info!(
        parents = state.levels.children.len(),
        total = state.total,
        "loaded level index"
    );
    tracing::info!(enabled = state.semantic_enabled(), "semantic search");
    if state.semantic_enabled() {
        let st = state.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(300));
            tick.tick().await;
            loop {
                tick.tick().await;
                let st = st.clone();
                let _ = tokio::task::spawn_blocking(move || st.lore.refresh()).await;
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
    let res = blocking(&state, move |s| s.get_article(&s2, None)).await;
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
    match blocking(&state, move |s| s.article(&slug)).await {
        Ok(Some(a)) => Json(a).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, "article not found").into_response(),
        Err(e) => err500(e),
    }
}

async fn random_handler(State(state): State<Arc<AppState>>) -> Response {
    match blocking(&state, move |s| s.random()).await {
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
