//! lore reader: server-rendered, read-only web UI over the lore corpus.
//!
//! Single binary: CSS, JS, favicon and the IBM Plex webfonts are embedded.

use std::sync::Arc;

use anyhow::Result;
use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Json, Redirect, Response},
    routing::get,
    Router,
};
use lore_query::{atlas::Atlas, clean_title, ArticleView, ArticleImage, Level, Lore};
use serde::{Deserialize, Serialize};
use tower_http::{compression::CompressionLayer, trace::TraceLayer};

const CSS: &str = include_str!("../assets/style.css");
const JS: &str = include_str!("../assets/app.js");
const NAV_JS: &str = include_str!("../assets/atlas-nav.js");
const FAVICON: &str = include_str!("../assets/favicon.svg");

/// IBM Plex Sans/Mono and Source Serif 4 (SIL OFL 1.1), static instances subset to latin
/// (+ latin-ext by unicode-range), self-hosted so the reader makes no outside requests.
const FONTS: &[(&str, &[u8])] = &[
    ("plex-sans-400.woff2", include_bytes!("../assets/fonts/plex-sans-400.woff2")),
    ("plex-sans-600.woff2", include_bytes!("../assets/fonts/plex-sans-600.woff2")),
    ("plex-mono-400.woff2", include_bytes!("../assets/fonts/plex-mono-400.woff2")),
    ("plex-mono-500.woff2", include_bytes!("../assets/fonts/plex-mono-500.woff2")),
    ("source-serif-400.woff2", include_bytes!("../assets/fonts/source-serif-400.woff2")),
    ("source-serif-400i.woff2", include_bytes!("../assets/fonts/source-serif-400i.woff2")),
    ("source-serif-450.woff2", include_bytes!("../assets/fonts/source-serif-450.woff2")),
    ("source-serif-600.woff2", include_bytes!("../assets/fonts/source-serif-600.woff2")),
    ("source-serif-ext-400.woff2", include_bytes!("../assets/fonts/source-serif-ext-400.woff2")),
    ("source-serif-ext-400i.woff2", include_bytes!("../assets/fonts/source-serif-ext-400i.woff2")),
    ("source-serif-ext-450.woff2", include_bytes!("../assets/fonts/source-serif-ext-450.woff2")),
    ("source-serif-ext-600.woff2", include_bytes!("../assets/fonts/source-serif-ext-600.woff2")),
];
const FONTS_LICENSE: &str = include_str!("../assets/fonts/OFL.txt");

// KaTeX 0.16.45 (MIT), self-hosted; app.js loads it only on pages with math.
const KATEX_JS: &str = include_str!("../assets/katex/katex.min.js");
const KATEX_CSS: &str = include_str!("../assets/katex/katex.min.css");
const KATEX_LICENSE: &str = include_str!("../assets/katex/LICENSE.txt");
const KATEX_FONTS: &[(&str, &[u8])] = &[
    ("KaTeX_AMS-Regular.woff2", include_bytes!("../assets/katex/fonts/KaTeX_AMS-Regular.woff2")),
    ("KaTeX_Caligraphic-Bold.woff2", include_bytes!("../assets/katex/fonts/KaTeX_Caligraphic-Bold.woff2")),
    ("KaTeX_Caligraphic-Regular.woff2", include_bytes!("../assets/katex/fonts/KaTeX_Caligraphic-Regular.woff2")),
    ("KaTeX_Fraktur-Bold.woff2", include_bytes!("../assets/katex/fonts/KaTeX_Fraktur-Bold.woff2")),
    ("KaTeX_Fraktur-Regular.woff2", include_bytes!("../assets/katex/fonts/KaTeX_Fraktur-Regular.woff2")),
    ("KaTeX_Main-BoldItalic.woff2", include_bytes!("../assets/katex/fonts/KaTeX_Main-BoldItalic.woff2")),
    ("KaTeX_Main-Bold.woff2", include_bytes!("../assets/katex/fonts/KaTeX_Main-Bold.woff2")),
    ("KaTeX_Main-Italic.woff2", include_bytes!("../assets/katex/fonts/KaTeX_Main-Italic.woff2")),
    ("KaTeX_Main-Regular.woff2", include_bytes!("../assets/katex/fonts/KaTeX_Main-Regular.woff2")),
    ("KaTeX_Math-BoldItalic.woff2", include_bytes!("../assets/katex/fonts/KaTeX_Math-BoldItalic.woff2")),
    ("KaTeX_Math-Italic.woff2", include_bytes!("../assets/katex/fonts/KaTeX_Math-Italic.woff2")),
    ("KaTeX_SansSerif-Bold.woff2", include_bytes!("../assets/katex/fonts/KaTeX_SansSerif-Bold.woff2")),
    ("KaTeX_SansSerif-Italic.woff2", include_bytes!("../assets/katex/fonts/KaTeX_SansSerif-Italic.woff2")),
    ("KaTeX_SansSerif-Regular.woff2", include_bytes!("../assets/katex/fonts/KaTeX_SansSerif-Regular.woff2")),
    ("KaTeX_Script-Regular.woff2", include_bytes!("../assets/katex/fonts/KaTeX_Script-Regular.woff2")),
    ("KaTeX_Size1-Regular.woff2", include_bytes!("../assets/katex/fonts/KaTeX_Size1-Regular.woff2")),
    ("KaTeX_Size2-Regular.woff2", include_bytes!("../assets/katex/fonts/KaTeX_Size2-Regular.woff2")),
    ("KaTeX_Size3-Regular.woff2", include_bytes!("../assets/katex/fonts/KaTeX_Size3-Regular.woff2")),
    ("KaTeX_Size4-Regular.woff2", include_bytes!("../assets/katex/fonts/KaTeX_Size4-Regular.woff2")),
    ("KaTeX_Typewriter-Regular.woff2", include_bytes!("../assets/katex/fonts/KaTeX_Typewriter-Regular.woff2")),
];


/// Changes whenever the stylesheet or script does, so a deploy never pairs new HTML
/// with a cached old asset.
static ASSET_VERSION: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in CSS.bytes().chain(JS.bytes()) {
        h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{:08x}", h as u32)
});

// ------------------------------------------------------------------
// State
// ------------------------------------------------------------------

/// The shared query layer plus the reader's own home-page index.
struct AppState {
    lore: Arc<Lore>,
    home: crate::home::HomeIndex,
    /// The map of the corpus, when one has been built (`LORE_ATLAS_DIR`).
    atlas: Option<Atlas>,
    /// Where today's article sits on the map, worked out once per article.
    today_at: std::sync::Mutex<Option<(String, Option<[f32; 3]>)>>,
    /// Set while a placement runs, so page views do not start more of them.
    placing: std::sync::atomic::AtomicBool,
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

/// Search hits that get a lead-image thumbnail.
const THUMBS: usize = 6;

/// Results per search page.
const PER_PAGE: usize = 30;

/// One page of a hybrid search: hits, the size of the whole (deep) list, semantic on.
/// The query to actually search: `q` respelled when it looks misspelled (unless
/// `exact`), plus the original when a correction was applied.
fn respell(s: &AppState, q: &str, exact: bool) -> (String, Option<String>) {
    match (!exact).then(|| s.did_you_mean(q)).flatten() {
        Some(fixed) => (fixed, Some(q.to_string())),
        None => (q.to_string(), None),
    }
}

fn hybrid_search(s: &AppState, q: &str, offset: usize, limit: usize) -> Result<(Vec<Hit>, usize, bool)> {
    let r = s.search_page(q, offset, limit)?;
    Ok((r.hits.into_iter().map(Hit::from_query).collect(), r.total, r.semantic))
}

/// Start the reader on the given port, backed by the DB at `db_path` (opened read-only).
pub async fn serve(db_path: String, port: u16) -> Result<()> {
    let (lore, home, atlas) = tokio::task::spawn_blocking(move || -> Result<_> {
        let lore = Lore::open(&db_path)?;
        let home = lore.with_db(crate::home::HomeIndex::load)?;
        let atlas = Atlas::from_env(&db_path);
        Ok((lore, home, atlas))
    })
    .await??;
    let lore = Arc::new(lore);
    let state = Arc::new(AppState { lore: lore.clone(), home, atlas, today_at: Default::default(), placing: Default::default() });
    tracing::info!(
        parents = state.levels.children.len(),
        total = state.total,
        "loaded level index"
    );
    tracing::info!(enabled = state.semantic_enabled(), "semantic search");
    place_today_soon(&state);
    {
        let st = state.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(e) = st.lore.sources() {
                tracing::warn!("source counts: {e:#}");
            }
        });
    }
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
        .route("/open-source", get(open_source_handler))
        .route("/agents", get(agents_handler))
        .route("/api/suggest", get(suggest_handler))
        .route("/api/article/{slug}", get(article_json_handler))
        .route("/api/article/{slug}/facts", get(facts_json_handler))
        .route("/api/search", get(search_json_handler))
        .route("/api/passages", get(passages_json_handler))
        .route("/api/sources", get(sources_json_handler))
        .route("/api/stats", get(stats_handler))
        .route("/api/atlas", get(atlas_handler))
        .route("/api/atlas/points", get(atlas_points_handler))
        .route("/api/atlas/titles", get(atlas_titles_handler))
        .route("/api/atlas/overview", get(atlas_overview_handler))
        .route("/api/atlas/tile", get(atlas_tile_handler))
        .route("/api/atlas/tiles", get(atlas_tiles_handler))
        .route("/api/atlas/tile-names", get(atlas_tile_names_handler))
        .route("/api/atlas/locate", get(atlas_locate_handler))
        .route("/api/atlas/peek", get(atlas_peek_handler))
        .route("/api/peek/{slug}", get(link_peek_handler))
        .route("/api/atlas/near", get(atlas_near_handler))
        .route("/api/atlas/around", get(atlas_around_handler))
        .route("/atlas/open", get(atlas_open_handler))
        .route("/healthz", get(|| async { "ok" }))
        .route("/static/style.css", get(|| async { asset(CSS, "text/css; charset=utf-8") }))
        .route("/static/app.js", get(|| async { asset(JS, "text/javascript; charset=utf-8") }))
        .route("/static/atlas-nav.js", get(|| async { asset(NAV_JS, "text/javascript; charset=utf-8") }))
        .route("/favicon.svg", get(|| async { asset(FAVICON, "image/svg+xml") }))
        .route("/og.png", get(og_site_handler))
        .route("/og/{file}", get(og_article_handler))
        .route("/static/fonts/{name}", get(font_handler))
        .route("/static/katex/{*path}", get(katex_handler))
        .route("/llms.txt", get(|| async { asset(crate::LLMS_TXT, "text/plain; charset=utf-8") }))
        .layer(CompressionLayer::new())
        .layer(TraceLayer::new_for_http())
        .with_state(state)
        // MCP (streamable HTTP) over the same corpus; outside compression so
        // its event stream is not buffered
        .merge(lore_mcp::router(lore).layer(TraceLayer::new_for_http()));

    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}")).await?;
    tracing::info!("lore-web listening on http://0.0.0.0:{port}");
    axum::serve(listener, app).await?;
    Ok(())
}

async fn katex_handler(Path(path): Path<String>) -> Response {
    let immutable = |ctype: &'static str, body: &'static [u8]| {
        ([(header::CONTENT_TYPE, ctype), (header::CACHE_CONTROL, "public, max-age=31536000, immutable")], body)
            .into_response()
    };
    match path.as_str() {
        "katex.min.js" => immutable("text/javascript; charset=utf-8", KATEX_JS.as_bytes()),
        "katex.min.css" => immutable("text/css; charset=utf-8", KATEX_CSS.as_bytes()),
        "LICENSE.txt" => asset(KATEX_LICENSE, "text/plain; charset=utf-8"),
        p => match p.strip_prefix("fonts/").and_then(|n| KATEX_FONTS.iter().find(|(f, _)| *f == n)) {
            Some((_, bytes)) => immutable("font/woff2", bytes),
            None => StatusCode::NOT_FOUND.into_response(),
        },
    }
}

async fn font_handler(Path(name): Path<String>) -> Response {
    if name == "OFL.txt" {
        return asset(FONTS_LICENSE, "text/plain; charset=utf-8");
    }
    match FONTS.iter().find(|(n, _)| *n == name) {
        Some((_, bytes)) => (
            [
                (header::CONTENT_TYPE, "font/woff2"),
                (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
            ],
            *bytes,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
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

/// The page shell. The header is the same on every page: wordmark, search, agents, source, random, theme.
/// `home` puts the cursor in the search box.
/// What a shared link shows: the preview's title, text and card image.
struct Social<'a> {
    title: &'a str,
    desc: &'a str,
    /// Path of the card image on this server.
    image: String,
    /// Path of the page itself, when it has one canonical address.
    path: Option<String>,
}

const SITE_DESC: &str = "Everything worth knowing, at the level you need it. Search it, browse it on a map of every article, or hand it to an agent.";

/// The `<meta>` tags for link previews (Open Graph, which X and the chat apps also read).
fn social_tags(s: &Social) -> String {
    let base = lore_query::cite::public_url();
    let image = format!("{base}{}?v={}", s.image, ASSET_VERSION.as_str());
    let url = s.path.as_ref().map(|p| format!("<meta property=\"og:url\" content=\"{}\">\n", esc(&format!("{base}{p}")))).unwrap_or_default();
    format!(
        r#"<meta name="description" content="{desc}">
<meta property="og:site_name" content="lore">
<meta property="og:type" content="{kind}">
<meta property="og:title" content="{title}">
<meta property="og:description" content="{desc}">
{url}<meta property="og:image" content="{image}">
<meta property="og:image:width" content="{w}">
<meta property="og:image:height" content="{h}">
<meta property="og:image:alt" content="{title}, on lore">
<meta name="twitter:card" content="summary_large_image">"#,
        desc = esc(s.desc),
        title = esc(s.title),
        kind = if s.path.as_deref().is_some_and(|p| p.starts_with("/article/")) { "article" } else { "website" },
        image = esc(&image),
        w = crate::og::W,
        h = crate::og::H,
    )
}

fn page(title: &str, total: u64, q: &str, home: bool, main: &str) -> Html<String> {
    let name = if home { "lore: everything worth knowing" } else { title.split(" — ").next().unwrap_or(title) };
    let social = Social { title: name, desc: SITE_DESC, image: "/og.png".into(), path: home.then(|| "/".to_string()) };
    page_with(title, total, q, home, main, &social)
}

fn page_with(title: &str, total: u64, q: &str, home: bool, main: &str, social: &Social) -> Html<String> {
    let social = social_tags(social);
    let title = esc(title);
    let q = esc(q);
    let placeholder = format!("Search {} articles", fmt_count(total));
    let autofocus = if home { " autofocus" } else { "" };
    let v = ASSET_VERSION.as_str();
    Html(format!(
        r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<meta name="color-scheme" content="light dark">
<meta name="theme-color" content="#ffffff" media="(prefers-color-scheme: light)">
<meta name="theme-color" content="#0b0907" media="(prefers-color-scheme: dark)">
<title>{title}</title>
{social}
<script>try{{var t=localStorage.getItem("theme");if(t)document.documentElement.dataset.theme=t}}catch(e){{}}</script>
<link rel="icon" href="/favicon.svg" type="image/svg+xml">
<link rel="preload" href="/static/fonts/plex-sans-600.woff2" as="font" type="font/woff2" crossorigin>
<link rel="preload" href="/static/fonts/source-serif-400.woff2" as="font" type="font/woff2" crossorigin>
<link rel="stylesheet" href="/static/style.css?v={v}">
<script src="/static/app.js?v={v}" defer></script>
<script src="/static/atlas-nav.js?v={v}" defer></script>
</head>
<body>
<header class="top"><div class="top-in">
<a class="wm" href="/" aria-label="lore, home"><span class="gl" aria-hidden="true"><b></b><b></b><b></b></span><span>lore<i>.</i></span></a>
<form class="search" action="/search" role="search"><span class="slash" aria-hidden="true">/</span><input id="q" name="q" value="{q}" placeholder="{placeholder}" aria-label="Search" autocomplete="off" spellcheck="false"{autofocus}><ol class="suggest" id="suggest" hidden></ol></form>
<span class="spacer"></span>
<a class="btn wide" href="/agents">agents</a>
<a class="btn" href="/open-source" aria-label="Open source"><span class="lbl">source&nbsp;</span>&lt;/&gt;</a>
<a class="btn" href="/random"><span class="lbl">random&nbsp;</span>→</a>
<button class="btn" id="theme" type="button" aria-label="Switch between light and dark">◐</button>
</div></header>
{main}
<div class="keys" id="keys" hidden><span><b>/</b> search</span><span><b>1–4</b> reading level</span><span><b>j k</b> next, previous</span><span><b>r</b> random</span><span><b>?</b> close</span></div>
</body>
</html>"##
    ))
}

/// Wikipedia raw bodies are plaintext with section titles as bare short lines.
/// Promote those to `## ` headings so they render and appear in the TOC.
#[cfg(test)]
fn promote_bare_headings(body: &str) -> String {
    wiki_markdown(body, &[])
}

/// A Wikipedia body as markdown: headings recovered with the page's section list
/// from the dump (`sections`: (level, title) in page order; may be empty), then the
/// bare-line heuristic for the rest. A body that already has `#` headings is kept.
fn wiki_markdown(body: &str, sections: &[(u8, String)]) -> String {
    if body.lines().any(|l| l.starts_with('#')) {
        return body.to_string();
    }
    if sections.is_empty() {
        return promote_lines(body);
    }
    promote_lines(&fix_headings(body, sections))
}

/// Compare heading text the way the import left it: no apostrophes, single spaces.
fn heading_norm(s: &str) -> String {
    s.replace(['\'', '’'], "").split_whitespace().collect::<Vec<_>>().join(" ")
}

/// How far ahead of the last matched section a heading may be found
/// (sections whose text the import dropped never show up).
const SECTION_WINDOW: usize = 8;

/// The import flattened headings into the text: one glued onto the start of the next
/// paragraph (`History The business…`) or several run together (`Gravitational domain
/// and influence Planetary rings`). Walk the dump's section list in order and peel
/// known titles off the front of each paragraph, each as its own `#` heading at its
/// level. A prefix only counts when followed by a space and a capital (or the end).
fn fix_headings(body: &str, sections: &[(u8, String)]) -> String {
    let titles: Vec<(u8, String)> = sections.iter().map(|(l, t)| (*l, heading_norm(t))).filter(|(_, t)| !t.is_empty()).collect();
    let hashes = |l: u8| "#".repeat(l.clamp(2, 4) as usize);
    let mut out = String::with_capacity(body.len() + 256);
    let mut cur = 0usize;
    for (pi, para) in body.split("\n\n").enumerate() {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        // the lead's first paragraph never starts with a heading
        if pi == 0 {
            out.push_str(para);
            continue;
        }
        let mut rest: &str = para.trim();
        let mut heads: Vec<String> = vec![];
        loop {
            let glued = |t: &str| {
                strip_heading(rest, t).filter(|r| {
                    r.is_empty() || r.chars().next().is_some_and(|c| c.is_uppercase() || c.is_ascii_digit())
                })
            };
            let mut hit = (cur..titles.len().min(cur + SECTION_WINDOW)).find_map(|j| glued(&titles[j].1).map(|r| (j, r)));
            // an exact bare heading further on still counts (the cursor may lag)
            if hit.is_none() && heads.is_empty() {
                hit = (cur..titles.len()).find_map(|j| strip_heading(rest, &titles[j].1).filter(|r| r.is_empty()).map(|r| (j, r)));
            }
            let Some((j, r)) = hit else { break };
            heads.push(format!("{} {}", hashes(titles[j].0), titles[j].1));
            rest = r;
            cur = j + 1;
            if rest.is_empty() {
                break;
            }
        }
        if heads.is_empty() {
            out.push_str(para);
            continue;
        }
        out.push_str(&heads.join("\n\n"));
        if !rest.is_empty() {
            out.push_str("\n\n");
            out.push_str(rest);
        }
    }
    out
}

/// If `text` starts with heading `title` (already [`heading_norm`]ed), the rest after
/// it with leading whitespace trimmed. Apostrophes in `text` are skipped and any run
/// of whitespace matches one space. The title must end at a word boundary.
fn strip_heading<'a>(text: &'a str, title: &str) -> Option<&'a str> {
    let mut it = text.char_indices().peekable();
    for tc in title.chars() {
        while it.peek().is_some_and(|(_, c)| *c == '\'' || *c == '’') {
            it.next();
        }
        let (_, c) = it.next()?;
        if tc == ' ' {
            if !c.is_whitespace() {
                return None;
            }
            while it.peek().is_some_and(|(_, c)| c.is_whitespace()) {
                it.next();
            }
        } else if c != tc {
            return None;
        }
    }
    let at = it.peek().map_or(text.len(), |(i, _)| *i);
    let r = &text[at..];
    match r.chars().next() {
        None => Some(r),
        Some(c) if c.is_whitespace() => Some(r.trim_start()),
        _ => None,
    }
}

/// The bare-line heuristic: short capitalised lines alone between blank lines
/// become `## ` headings. Lines already marked `#` are left as they are.
fn promote_lines(body: &str) -> String {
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
/// Wikipedia-style inline links: the first occurrence of each target in body text
/// becomes a link, longest anchor first, whole words only.
struct Linker {
    ac: aho_corasick::AhoCorasick,
    /// destination slug per pattern
    dst: Vec<String>,
    done: std::collections::HashSet<String>,
}

impl Linker {
    /// `links` are `(anchor, dst)`; `None` when there is nothing to link.
    fn new(links: &[(String, String)]) -> Option<Self> {
        let mut seen = std::collections::HashSet::new();
        let (mut pats, mut dst) = (vec![], vec![]);
        for (a, d) in links {
            let a = a.trim();
            if a.chars().count() < 2 || !seen.insert(a) {
                continue;
            }
            pats.push(a);
            dst.push(d.clone());
        }
        if pats.is_empty() {
            return None;
        }
        let ac = aho_corasick::AhoCorasick::builder()
            .match_kind(aho_corasick::MatchKind::LeftmostLongest)
            .build(&pats)
            .ok()?;
        Some(Linker { ac, dst, done: Default::default() })
    }

    fn link<'a>(&mut self, text: &str, out: &mut Vec<pulldown_cmark::Event<'a>>) {
        use pulldown_cmark::Event;
        let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
        let mut at = 0;
        for m in self.ac.find_iter(text) {
            let d = &self.dst[m.pattern().as_usize()];
            if self.done.contains(d)
                || word(text[..m.start()].chars().next_back())
                || word(text[m.end()..].chars().next())
            {
                continue;
            }
            self.done.insert(d.clone());
            if m.start() > at {
                out.push(Event::Text(text[at..m.start()].to_string().into()));
            }
            out.push(Event::Html(format!(r#"<a class="wl" href="/article/{}">"#, esc(d)).into()));
            out.push(Event::Text(text[m.start()..m.end()].to_string().into()));
            out.push(Event::Html("</a>".into()));
            at = m.end();
        }
        if at < text.len() {
            out.push(Event::Text(text[at..].to_string().into()));
        }
    }
}

/// Render a body to HTML plus its contents list. `links` (anchor, dst) are linked inline
/// where their anchor text first appears; pass `&[]` for none.
#[cfg(test)]
fn render_body(md: &str, links: &[(String, String)]) -> (String, Vec<(u8, String, String)>) {
    let (html, toc, _) = render_body_figs(md, links, &[]);
    (html, toc)
}

/// An image to set into the text: before paragraph `para` of the section whose
/// heading id is `section` ("" = the lead).
struct Fig {
    section: String,
    para: u32,
    html: String,
}

/// [`render_body`] plus figures placed at their section and paragraph. A paragraph
/// index past the section's end puts the figure at the end of that section. Returns
/// the indices of figures whose section is not in the text (for a gallery).
fn render_body_figs(md: &str, links: &[(String, String)], figs: &[Fig]) -> (String, Vec<(u8, String, String)>, Vec<usize>) {
    use pulldown_cmark::{html, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

    // quotes are curled after linking (see `smarten`), so anchors match the source text
    let events: Vec<Event> = Parser::new_ext(md, Options::all() - Options::ENABLE_SMART_PUNCTUATION).collect();
    let mut linker = Linker::new(links);
    // inside a link, image (alt text) or code block: leave the text alone
    let mut skip = 0u32;
    let mut toc = Vec::new();
    let mut out: Vec<Event> = Vec::with_capacity(events.len());
    let mut used = std::collections::HashSet::new();
    let mut placed = vec![false; figs.len()];
    let mut cur_sec = String::new();
    let mut pcount = 0u32;
    // inside a list, quote, table…: paragraphs there don't count
    let mut nest = 0u32;
    let place = |out: &mut Vec<Event>, placed: &mut Vec<bool>, sec: &str, upto: Option<u32>| {
        for (k, f) in figs.iter().enumerate() {
            if !placed[k] && f.section == sec && upto.is_none_or(|n| f.para <= n) {
                placed[k] = true;
                out.push(Event::Html(f.html.clone().into()));
            }
        }
    };
    let mut i = 0;
    while i < events.len() {
        match &events[i] {
            Event::Start(Tag::List(_) | Tag::BlockQuote(_) | Tag::Table(_) | Tag::FootnoteDefinition(_) | Tag::HtmlBlock) => nest += 1,
            Event::End(TagEnd::List(_) | TagEnd::BlockQuote(_) | TagEnd::Table | TagEnd::FootnoteDefinition | TagEnd::HtmlBlock) => nest = nest.saturating_sub(1),
            Event::Start(Tag::Paragraph) if nest == 0 && !figs.is_empty() => {
                place(&mut out, &mut placed, &cur_sec, Some(pcount));
                pcount += 1;
            }
            _ => {}
        }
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
            let mut id = lore_core::section_id(&text);
            let base = id.clone();
            let mut k = 2;
            while !used.insert(id.clone()) {
                id = format!("{base}-{k}");
                k += 1;
            }
            if lvl <= 3 {
                toc.push((lvl, id.clone(), text.clone()));
            }
            // what is left of the section before ends here
            place(&mut out, &mut placed, &cur_sec, None);
            cur_sec = id.clone();
            pcount = 0;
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
        // body text, merged across the parser's splits so an anchor can span them
        if let (Event::Text(_), Some(l)) = (&events[i], linker.as_mut()) {
            let mut text = String::new();
            while let Some(Event::Text(t)) = events.get(i) {
                text.push_str(t);
                i += 1;
            }
            if skip > 0 {
                out.push(Event::Text(text.into()));
            } else {
                l.link(&text, &mut out);
            }
            continue;
        }
        match &events[i] {
            Event::Start(Tag::Link { .. } | Tag::Image { .. } | Tag::CodeBlock(_)) => skip += 1,
            Event::End(TagEnd::Link | TagEnd::Image | TagEnd::CodeBlock) => skip = skip.saturating_sub(1),
            _ => {}
        }
        // never pass raw HTML from corpus through
        match &events[i] {
            Event::Html(h) | Event::InlineHtml(h) => out.push(Event::Text(h.clone())),
            e => out.push(e.clone()),
        }
        i += 1;
    }
    place(&mut out, &mut placed, &cur_sec, None);
    smarten_events(&mut out);
    let mut s = String::new();
    html::push_html(&mut s, out.into_iter());
    let unplaced = placed.iter().enumerate().filter(|(_, p)| !**p).map(|(k, _)| k).collect();
    (s, toc, unplaced)
}

/// Typographic quotes and dashes in body text, after links are in: text events only,
/// never code, URLs or attributes. Context (the character before) carries across
/// events, so a quote just before or after an inserted link still curls the right way.
fn smarten_events(out: &mut [pulldown_cmark::Event]) {
    use pulldown_cmark::{Event, Tag, TagEnd};
    let mut prev = ' ';
    let mut code = 0u32;
    for e in out.iter_mut() {
        match e {
            Event::Start(Tag::CodeBlock(_)) => code += 1,
            Event::End(TagEnd::CodeBlock) => code = code.saturating_sub(1),
            Event::End(TagEnd::Emphasis | TagEnd::Strong | TagEnd::Link | TagEnd::Strikethrough) => {}
            Event::Start(Tag::Paragraph | Tag::Heading { .. } | Tag::Item | Tag::TableCell | Tag::BlockQuote(_))
            | Event::End(_)
            | Event::SoftBreak
            | Event::HardBreak => prev = ' ',
            Event::Code(_) => prev = 'x',
            Event::Text(t) if code == 0 => {
                let (s, last) = smarten(t, prev);
                prev = last;
                if s != **t {
                    *t = s.into();
                }
            }
            _ => {}
        }
    }
}

/// Curl `"` and `'`, turn `---` / `--` into em / en dashes and `...` into an ellipsis.
/// `prev` is the character before `text`; returns the text and its last character.
fn smarten(text: &str, prev: char) -> (String, char) {
    let cs: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + 8);
    let mut prev = prev;
    let opens = |p: char| p.is_whitespace() || "([{<\u{2014}\u{2013}/-\u{2018}\u{201c}".contains(p);
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        let next = cs.get(i + 1).copied();
        let ch = match c {
            // wikitext emphasis marks (two or three apostrophes) left in the text: drop them
            '\'' if next == Some('\'') => {
                while cs.get(i) == Some(&'\'') {
                    i += 1;
                }
                continue;
            }
            '"' => {
                if opens(prev) { '\u{201c}' } else { '\u{201d}' }
            }
            '\'' => {
                let year = next.is_some_and(|n| n.is_ascii_digit()) && cs.get(i + 2).is_some_and(|n| n.is_ascii_digit());
                if opens(prev) && !year { '\u{2018}' } else { '\u{2019}' }
            }
            '-' if next == Some('-') => {
                let (n, d) = if cs.get(i + 2) == Some(&'-') { (3, '\u{2014}') } else { (2, '\u{2013}') };
                i += n;
                out.push(d);
                prev = d;
                continue;
            }
            '.' if next == Some('.') && cs.get(i + 2) == Some(&'.') => {
                i += 3;
                out.push('\u{2026}');
                prev = '\u{2026}';
                continue;
            }
            c => c,
        };
        out.push(ch);
        prev = ch;
        i += 1;
    }
    (out, prev)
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

/// Simplest first, the source text last.
fn level_rank(l: Level) -> u8 {
    match l {
        Level::Intro => 0,
        Level::Core => 1,
        Level::Intermediate => 2,
        Level::Expert => 3,
        Level::Original => 4,
    }
}

/// JSON for a `<script>` block: nothing in it can close the element.
fn json_blob(v: &serde_json::Value) -> String {
    v.to_string().replace("</", "<\\/")
}

/// A name for a dot: the title, or for records titled only by their id, their opening words.
fn named(title: &str, slug: &str, body: &str) -> String {
    if !title.eq_ignore_ascii_case(slug) {
        return title.to_string();
    }
    let first = body.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or(title);
    let first = first.trim_start_matches('#').trim();
    match first.char_indices().nth(70) {
        Some((i, _)) => format!("{}…", first[..i].trim_end()),
        None => first.to_string(),
    }
}

fn round3(p: [f32; 3]) -> [f64; 3] {
    p.map(|x| (x as f64 * 10000.0).round() / 10000.0)
}

/// The map beside an article: the article itself, its nearest in meaning, and what it links
/// to, as `[x, y, z, title, slug]`. Empty when there is no atlas or the article is not on it.
fn article_map(s: &AppState, base: &str, title: &str) -> Result<String> {
    let Some(atlas) = &s.atlas else { return Ok(String::new()) };
    let Some(data) = article_map_data(s, base, title)? else { return Ok(String::new()) };
    let data = json_blob(&data);
    Ok(format!(
        r#"<section class="amap-wrap">
<h2 class="amap-h">On the map <span class="amap-views" hidden><button type="button" data-view="map">map</button><button type="button" data-view="ring" title="Neighbours by true similarity: nearer the centre is closer in meaning">ring</button></span><span><i class="k-near"></i>nearest in meaning <i class="k-link"></i>linked from here</span></h2>
<noscript><style>.amap-wrap {{ display: none; }}</style></noscript>
<div class="atlas amap" id="atlas" data-built="{built}" data-mode="article" hidden>
<canvas role="img" aria-label="This article on the map, with its nearest articles and links"></canvas>
<script type="application/json" class="atlas-data">{data}</script>
</div>
</section>"#,
        built = atlas.built_at,
    ))
}

/// The article's map data, `{self, near, links}`; None when it is not on the map. Also served
/// by `/api/atlas/around` so walk mode can hop without loading the page.
fn article_map_data(s: &AppState, base: &str, title: &str) -> Result<Option<serde_json::Value>> {
    let Some(atlas) = &s.atlas else { return Ok(None) };
    let Some(id) = rowid_of(s, base)? else { return Ok(None) };
    let Some(me) = atlas.position(id) else { return Ok(None) };
    // the last field is the true cosine similarity to the article, for the ring view
    let dot = |p: [f32; 3], t: &str, slug: &str, r: u32| {
        let [x, y, z] = round3(p);
        let cos = s.cosine(id, r).map(|c| (c as f64 * 1000.0).round() / 1000.0);
        serde_json::json!([x, y, z, clean_title(t), slug, cos])
    };
    let near_ids = s.neighbours_of(id, 30);
    let links = s.links(base)?;
    let (near, links) = s.with_db(|db| {
        let c = db.conn();
        let mut by_id = c.prepare_cached("SELECT slug, title, substr(body, 1, 200) FROM articles WHERE rowid = ?1")?;
        let mut near = vec![];
        for r in near_ids.into_iter().filter(|r| *r != id) {
            if near.len() >= 24 {
                break;
            }
            let Some(p) = atlas.position(r) else { continue };
            let row: Option<(String, String, String)> = rusqlite::OptionalExtension::optional(
                by_id.query_row([r], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?))),
            )?;
            if let Some((slug, t, body)) = row {
                near.push(dot(p, &named(&t, &slug, &body), &slug, r));
            }
        }
        let mut by_slug = c.prepare_cached("SELECT rowid, title, substr(body, 1, 200) FROM articles WHERE slug = ?1")?;
        let mut seen = std::collections::HashSet::new();
        let mut out = vec![];
        for (_, dst) in links.iter().take(600) {
            if out.len() >= 100 || !seen.insert(dst.clone()) {
                continue;
            }
            let row: Option<(i64, String, String)> = rusqlite::OptionalExtension::optional(
                by_slug.query_row([dst], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?))),
            )?;
            if let Some((r, t, body)) = row {
                if let Some(p) = atlas.position(r as u32) {
                    out.push(dot(p, &named(&t, dst, &body), dst, r as u32));
                }
            }
        }
        Ok((near, out))
    })?;
    Ok(Some(serde_json::json!({ "self": dot(me, title, base, id), "near": near, "links": links })))
}

/// Why a related article is related, as the row says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    Mutual,
    LinksHere,
    LinkedFrom,
    Meaning,
}

impl Why {
    fn label(self) -> &'static str {
        match self {
            Why::Mutual => "link ↔",
            Why::LinksHere => "← link",
            Why::LinkedFrom => "link →",
            Why::Meaning => "meaning",
        }
    }
}

/// Everything around an article from links.db, rank.db and the vectors. All optional:
/// an article renders without any of it.
#[derive(Default)]
struct Extras {
    /// Inline links `(anchor, dst)`, only targets that are stored; empty off the original text.
    links: Vec<(String, String)>,
    /// Lead image file name on Wikimedia.
    image: Option<String>,
    /// `(slug, title, why)`, best first.
    related: Vec<(String, String, Why)>,
    /// Top articles linking here by their own in-degree: `(slug, title)`.
    linked_from: Vec<(String, String, u32)>,
    /// How many articles link here.
    linked_total: usize,
    categories: Vec<String>,
    refs: Vec<lore_query::Citation>,
    /// Article images from images.db (original page, any level), lead included.
    images: Vec<ArticleImage>,
    /// Section headings from the dump, to repair flattened headings; original level only.
    sections: Vec<(u8, String)>,
    /// Wikidata facts (wikidata.db), Wikipedia articles only.
    facts: Option<lore_query::facts::Facts>,
    /// License as the db (pack) holding the article states it; empty = the source default.
    license: String,
}

/// Outgoing links considered for Related and checked for existence.
const LINKS_SCAN: usize = 1500;
/// Backlinks sampled to pick the "Linked from" chips (hub pages have 100k+).
const BACKLINK_SCAN: usize = 400;

fn article_extras(s: &AppState, v: &ArticleView) -> Result<Extras> {
    let base = v.base.as_str();
    let mut x = Extras { license: s.license_of(&v.article.slug)?.unwrap_or_default(), ..Extras::default() };
    let wiki = source_str(&v.article.source) == "wikipedia";
    let versions: std::collections::HashSet<&str> =
        v.levels.iter().map(|(_, sl)| sl.as_str()).chain([base, v.article.slug.as_str()]).collect();

    if wiki {
        x.images = s.images(base)?;
        x.facts = s.facts(base);
        if v.current == Level::Original {
            x.sections = s.sections(base)?;
        }
    }
    let (outs, sample) = if wiki && s.links_enabled() {
        x.image = s.page_meta(base)?.and_then(|m| m.image).map(|i| {
            i.trim_start_matches("File:").trim_start_matches("Image:").trim().to_string()
        }).filter(|i| !i.is_empty());
        x.categories = s.categories(base)?;
        x.refs = s.refs(base)?;
        let mut links = s.links(base)?;
        links.truncate(LINKS_SCAN);
        (links, s.backlink_sample(base, BACKLINK_SCAN)?)
    } else {
        (vec![], vec![])
    };

    // no lead image in page_meta: the first infobox image stands in
    if x.image.is_none() {
        x.image = x.images.iter().find(|i| i.kind == "infobox").map(|i| i.file.clone());
    }

    // one batched lookup for every slug we may show
    let mut want: Vec<String> = outs.iter().map(|(_, d)| d.clone()).collect();
    want.extend(sample.iter().cloned());
    want.sort();
    want.dedup();
    let known = s.titles(&want)?;

    let indeg = s.indeg(sample.iter().map(String::as_str).chain([base]));
    x.linked_total = indeg.get(base).map(|n| *n as usize).unwrap_or(sample.len());
    let mut backs: Vec<&String> = sample.iter().filter(|sl| known.contains_key(*sl) && !versions.contains(sl.as_str())).collect();
    backs.sort_by_key(|sl| std::cmp::Reverse(indeg.get(*sl).copied().unwrap_or(0)));
    x.linked_from = backs.iter().take(8).map(|sl| ((*sl).clone(), known[*sl].1.clone(), indeg.get(*sl).copied().unwrap_or(0))).collect();

    if v.current == Level::Original {
        // the article's own name links nowhere else, even where a later sentence used it so
        let me_t = clean_title(&v.display_title).to_lowercase();
        x.links = outs
            .iter()
            .filter(|(a, d)| !versions.contains(d.as_str()) && known.contains_key(d) && a.trim().to_lowercase() != me_t)
            .cloned()
            .collect();
    }

    // Related: semantic neighbours and link relations in one ranked list
    let me = match known.get(base) {
        Some((id, _)) => Some(*id),
        None => rowid_of(s, base)?,
    };
    let mut cand: Vec<(String, String, u32)> = vec![];
    let mut seen = std::collections::HashSet::new();
    if let Some(id) = me {
        let near = s.neighbours_of(id, 30);
        let rows = s.with_db(|db| {
            let mut st = db.conn().prepare_cached("SELECT slug, title FROM articles WHERE rowid = ?1")?;
            let mut out = vec![];
            for r in near {
                let row: Option<(String, String)> =
                    rusqlite::OptionalExtension::optional(st.query_row([r], |x| Ok((x.get(0)?, x.get(1)?))))?;
                if let Some((sl, t)) = row {
                    out.push((sl, t, r));
                }
            }
            Ok(out)
        })?;
        cand.extend(rows);
    }
    let outset: std::collections::HashSet<&str> = outs.iter().take(150).map(|(_, d)| d.as_str()).collect();
    for (_, d) in outs.iter().take(150) {
        if let Some((id, t)) = known.get(d) {
            cand.push((d.clone(), t.clone(), *id));
        }
    }
    for sl in backs.iter().take(20) {
        let (id, t) = &known[*sl];
        cand.push(((*sl).clone(), t.clone(), *id));
    }
    cand.retain(|(sl, t, _)| !t.is_empty() && !versions.contains(sl.as_str()) && seen.insert(sl.clone()));
    let inset = if wiki && s.links_enabled() {
        s.which_link_to(base, &cand.iter().map(|c| c.0.clone()).collect::<Vec<_>>())?
    } else {
        Default::default()
    };
    let mut scored: Vec<(f32, String, String, Why)> = cand
        .into_iter()
        .map(|(sl, t, r)| {
            let (o, i) = (outset.contains(sl.as_str()), inset.contains(&sl));
            let cos = me.and_then(|id| s.cosine(id, r)).unwrap_or(0.0);
            let score = cos + if o { 0.12 } else { 0.0 } + if i { 0.12 } else { 0.0 } + if o && i { 0.06 } else { 0.0 };
            let why = match (o, i) {
                (true, true) => Why::Mutual,
                (false, true) => Why::LinksHere,
                (true, false) => Why::LinkedFrom,
                _ => Why::Meaning,
            };
            (score, sl, t, why)
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    x.related = scored.into_iter().take(8).map(|(_, sl, t, w)| (sl, t, w)).collect();
    Ok(x)
}

/// A Wikimedia file name as a URL path segment: spaces as `_`, the rest percent-encoded.
fn file_path_encode(name: &str) -> String {
    name.replace(' ', "_")
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'(' | b')' | b',' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// A hotlinked Wikimedia thumbnail `width` px wide (works for Commons and enwiki-local files).
fn wm_thumb(name: &str, width: u32) -> String {
    format!("https://en.wikipedia.org/wiki/Special:FilePath/{}?width={width}", file_path_encode(name))
}

/// Properties not worth an infobox row (the image is the lead figure already).
const FACTS_HIDDEN: &[&str] = &["P18", "P225"];
const FACTS_ROWS: usize = 14;

/// An infobox-like facts block from Wikidata, floated beside the text under the lead image.
fn render_facts(f: &lore_query::facts::Facts) -> String {
    let rows: String = f
        .facts
        .iter()
        .filter(|r| !FACTS_HIDDEN.contains(&r.pid.as_str()))
        .take(FACTS_ROWS)
        .map(|r| {
            let vals: Vec<String> = r
                .values
                .iter()
                .take(4)
                .map(|v| match (&v.slug, r.pid.as_str()) {
                    (Some(sl), _) => format!(r#"<a class="ulink" href="/article/{}">{}</a>"#, esc(sl), esc(&v.text)),
                    (None, "P856") => format!(r#"<a href="{0}" rel="noopener noreferrer" target="_blank">{0}</a>"#, esc(&v.text)),
                    (None, "P625") => format!(
                        r#"<a href="https://www.openstreetmap.org/?mlat={0}&amp;mlon={1}#map=8/{0}/{1}" rel="noopener noreferrer" target="_blank">{2}</a>"#,
                        esc(v.raw.split(',').next().unwrap_or("")),
                        esc(v.raw.split(',').nth(1).unwrap_or("")),
                        esc(&v.text)
                    ),
                    _ => esc(&v.text),
                })
                .collect();
            let more = if r.values.len() > 4 { format!(" <span class=\"facts-more\">+{}</span>", r.values.len() - 4) } else { String::new() };
            format!("<tr><th>{}</th><td>{}{more}</td></tr>", esc(&r.property), vals.join(", "))
        })
        .collect();
    if rows.is_empty() {
        return String::new();
    }
    let desc = f.description.as_deref().map(|d| format!("<p class=\"facts-desc\">{}</p>", esc(d))).unwrap_or_default();
    format!(
        r#"<aside class="facts" data-qid="{q}"><div class="facts-h">Facts{desc}</div><table>{rows}</table><a class="facts-src" href="https://www.wikidata.org/wiki/{q}" target="_blank" rel="noopener noreferrer">Wikidata {q} ↗</a></aside>"#,
        q = esc(&f.qid)
    )
}

/// Words that put an image behind a warning. Matched as whole words (a trailing
/// `s` ignored) against file names, captions and article titles. Categories are
/// left out: they veil portraits of people filed under "Deaths from breast cancer".
const SENSITIVE: &[&str] = &[
    "nude", "nudity", "nudism", "nudist", "naturism", "topless", "penis", "phallus", "foreskin",
    "circumcision", "scrotum", "testicle", "vagina", "vulva", "labia", "clitoris", "genital", "genitalia",
    "pubic", "anus", "buttock", "breast", "nipple", "erection", "ejaculation", "semen", "masturbation",
    "intercourse", "sexual", "orgasm", "fellatio", "cunnilingus", "porn", "pornography", "pornographic",
    "erotic", "erotica", "hentai", "fetish", "fetishism", "bdsm", "striptease",
    "prostitution", "decapitation", "beheading", "mutilation",
    "dismemberment", "lynching",
];

/// Whether any of `texts` names something to hide behind the sensitive-image warning.
fn sensitive<'a>(texts: impl IntoIterator<Item = &'a str>) -> bool {
    texts.into_iter().any(|t| {
        t.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .any(|w| SENSITIVE.contains(&w) || w.strip_suffix('s').is_some_and(|w| SENSITIVE.contains(&w)))
    })
}

/// The class and attributes that blur a figure until it is clicked (style.css, app.js).
fn veil(hide: bool) -> &'static str {
    if hide { r#" nsfw" tabindex="0" role="button" aria-label="Sensitive image. Show"# } else { "" }
}

fn lead_image(name: &str, caption: &str, hide: bool) -> String {
    let file = file_path_encode(name);
    let veil = veil(hide || sensitive([name, caption]));
    format!(
        r#"<figure class="lead-img{veil}"><img class="lb" src="{a}" srcset="{b} 2x" alt="{cap}" width="330" loading="lazy" decoding="async" referrerpolicy="no-referrer" data-full="{full}" data-caption="{cap}" data-credit="{credit}" onerror="this.closest('figure').remove()"><figcaption>{capline}<a href="{credit}" target="_blank" rel="noopener noreferrer">Wikimedia ↗</a></figcaption></figure>"#,
        capline = if caption.is_empty() { String::new() } else { format!("<span class=\"fig-cap\">{}</span> ", esc(caption)) },
        a = esc(&wm_thumb(name, 330)),
        b = esc(&wm_thumb(name, 660)),
        full = esc(&wm_thumb(name, 1280)),
        cap = esc(caption),
        credit = esc(&format!("https://en.wikipedia.org/wiki/File:{file}")),
    )
}

/// A file name compared the way MediaWiki does: first letter case-insensitive, `_` = space.
fn file_key(name: &str) -> String {
    let n = name.trim().trim_start_matches("File:").trim_start_matches("Image:").replace('_', " ");
    let mut cs = n.chars();
    cs.next().map(|f| f.to_uppercase().chain(cs).collect()).unwrap_or_default()
}

/// Most images set into one section's text; the rest go to the gallery.
const INLINE_PER_SECTION: usize = 4;

/// One article image: an inline figure (`gallery` false) or a gallery tile. The
/// image opens the lightbox (app.js) at 1280px; the credit links the File: page.
fn image_figure(img: &ArticleImage, gallery: bool, hide: bool) -> String {
    let file = file_path_encode(&img.file);
    let veil = veil(hide || sensitive([img.file.as_str(), img.caption.as_str()]));
    let credit = format!("https://en.wikipedia.org/wiki/File:{file}");
    let (w, class) = if gallery { (240, "gal-item") } else { (300, "fig") };
    let cap = esc(&img.caption);
    let capline = if gallery || img.caption.is_empty() {
        String::new()
    } else {
        format!("<span class=\"fig-cap\">{cap}</span> ")
    };
    format!(
        r#"<figure class="{class}{veil}"><img class="lb" src="{a}" srcset="{a} 1x, {b} 2x" alt="{cap}" width="{w}" loading="lazy" decoding="async" referrerpolicy="no-referrer" data-full="{full}" data-caption="{cap}" data-credit="{credit}" onerror="this.closest('figure').remove()"><figcaption>{capline}<a class="credit" href="{credit}" target="_blank" rel="noopener noreferrer" title="{t}">Wikimedia ↗</a></figcaption></figure>"#,
        a = esc(&wm_thumb(&img.file, w)),
        b = esc(&wm_thumb(&img.file, w * 2)),
        full = esc(&wm_thumb(&img.file, 1280)),
        credit = esc(&credit),
        t = esc(&img.file),
    )
}

fn render_gallery(imgs: &[&ArticleImage], hide: bool) -> String {
    if imgs.is_empty() {
        return String::new();
    }
    let items: String = imgs.iter().map(|i| image_figure(i, true, hide)).collect();
    format!(r#"<section class="gallery"><h2 class="panel-h">Gallery · {}</h2><div class="gal-grid">{items}</div></section>"#, imgs.len())
}

/// Related, Linked from and Categories: in the rail on wide screens, after the article on narrow.
fn render_panels(x: &Extras) -> String {
    let mut out = String::new();
    if !x.related.is_empty() {
        let rows: String = x
            .related
            .iter()
            .map(|(sl, t, w)| {
                format!(
                    r#"<li><a href="/article/{}" class="wl-rel">{}</a><span class="why why-{}">{}</span></li>"#,
                    esc(sl),
                    esc(clean_title(t)),
                    match w { Why::Mutual => "mutual", Why::LinksHere => "in", Why::LinkedFrom => "out", Why::Meaning => "meaning" },
                    w.label()
                )
            })
            .collect();
        out.push_str(&format!(r#"<section class="panel related"><h2 class="panel-h">Related</h2><ul>{rows}</ul></section>"#));
    }
    if !x.linked_from.is_empty() {
        let rows: String = x
            .linked_from
            .iter()
            .map(|(sl, t, n)| {
                let t = esc(clean_title(t));
                format!(
                    r#"<li><a href="/article/{}" class="wl-rel" title="{t}">{t}</a><span class="why" title="articles linking there">{}</span></li>"#,
                    esc(sl),
                    fmt_count(*n as u64)
                )
            })
            .collect();
        let more = x.linked_total.saturating_sub(x.linked_from.len());
        let more = if more > 0 { format!(r#"<p class="panel-more">+{} more</p>"#, fmt_count(more as u64)) } else { String::new() };
        out.push_str(&format!(
            r#"<section class="panel related"><h2 class="panel-h">Linked from · {}</h2><ul>{rows}</ul>{more}</section>"#,
            fmt_count(x.linked_total as u64)
        ));
    }
    if !x.categories.is_empty() {
        let chips: String = x
            .categories
            .iter()
            .take(16)
            .map(|c| format!(r#"<a class="chip" href="/search?q={}" title="{c}">{c}</a>"#, url_encode(c), c = esc(c)))
            .collect();
        out.push_str(&format!(r#"<section class="panel cats"><h2 class="panel-h">Categories</h2><div class="chips">{chips}</div></section>"#));
    }
    out
}

/// The page's citations, numbered; the first few open, the rest folded.
fn render_sources(refs: &[lore_query::Citation]) -> String {
    if refs.is_empty() {
        return String::new();
    }
    let item = |c: &lore_query::Citation| {
        let url = c
            .url
            .as_deref()
            .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
            .map(|u| format!(r#" <a class="src-url" href="{}" target="_blank" rel="noopener noreferrer nofollow">{} ↗</a>"#, esc(u), esc(domain_of(u))))
            .unwrap_or_default();
        format!("<li>{}{url}</li>", esc(&c.text))
    };
    let head: String = refs.iter().take(8).map(item).collect();
    let rest = if refs.len() > 8 {
        let tail: String = refs[8..].iter().map(item).collect();
        format!(r#"<details><summary>{} more</summary><ol start="9">{tail}</ol></details>"#, refs.len() - 8)
    } else {
        String::new()
    };
    format!(r#"<section class="sources"><h2 class="panel-h">Sources · {}</h2><ol>{head}</ol>{rest}</section>"#, refs.len())
}

fn domain_of(u: &str) -> &str {
    let rest = u.split_once("://").map_or(u, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    host.strip_prefix("www.").unwrap_or(host)
}

fn render_article(v: &ArticleView, total: u64, map: &str, x: &Extras) -> Html<String> {
    let a = &v.article;
    let source = source_str(&a.source);

    let switcher = if v.levels.len() > 1 {
        let mut levels = v.levels.clone();
        levels.sort_by_key(|(l, _)| level_rank(*l));
        let items: String = levels
            .iter()
            .map(|(lvl, slug)| {
                let cur = if *lvl == v.current {
                    r#" aria-current="page" class="on""#
                } else {
                    ""
                };
                let name = lvl.label().to_lowercase();
                format!(r#"<a href="/article/{}" data-level="{name}"{cur}>{name}</a>"#, esc(slug))
            })
            .collect();
        format!(r#"<nav class="levels" aria-label="Reading level">{items}</nav>"#)
    } else {
        String::new()
    };

    // where the words came from: the source and its license, and whether a model rewrote them
    let mut prov = Vec::new();
    if v.current != Level::Original {
        prov.push(format!("rewritten from {}", esc(&source_label(&source).to_lowercase())));
    } else {
        prov.push(esc(&source_label(&source).to_lowercase()));
    }
    let license = if x.license.is_empty() { lore_core::default_license(&source) } else { x.license.as_str() };
    if !license.is_empty() {
        prov.push(esc(license));
    }
    prov.extend(a.domains.iter().take(2).map(|d| esc(d)));
    let prov = prov.join(" · ");

    let original_wiki = source.as_str() == "wikipedia" && v.current == Level::Original;
    let md = if original_wiki {
        wiki_markdown(&a.body, &x.sections)
    } else {
        a.body.clone()
    };
    // an article about a sensitive subject veils all of its images
    let hide = sensitive([v.display_title.as_str()]);
    // the lead image sits at the top; everything else inline (original text) or in the gallery
    let lead_key = x.image.as_deref().map(file_key);
    let rest: Vec<&ArticleImage> = x.images.iter().filter(|i| Some(file_key(&i.file)) != lead_key).collect();
    let mut gallery: Vec<&ArticleImage> = vec![];
    let mut inline: Vec<&ArticleImage> = vec![];
    let mut per_sec: std::collections::HashMap<&str, usize> = Default::default();
    for i in rest {
        let n = per_sec.entry(i.section.as_str()).or_default();
        if original_wiki && i.kind != "gallery" && *n < INLINE_PER_SECTION {
            *n += 1;
            inline.push(i);
        } else {
            gallery.push(i);
        }
    }
    let figs: Vec<Fig> = inline
        .iter()
        .map(|i| Fig { section: i.section.clone(), para: i.para, html: image_figure(i, false, hide) })
        .collect();
    let (body_html, toc, unplaced) = render_body_figs(&md, &x.links, &figs);
    // a section the text doesn't have: gallery, in page order
    let mut gal: Vec<&ArticleImage> = unplaced.iter().map(|&k| inline[k]).collect();
    gal.extend(gallery);
    let ord = |i: &ArticleImage| x.images.iter().position(|j| std::ptr::eq(j, i)).unwrap_or(0);
    gal.sort_by_key(|i| ord(i));
    let gallery_html = render_gallery(&gal, hide);

    let rail = if toc.len() >= 2 {
        let items: String = toc
            .iter()
            .map(|(lvl, id, text)| {
                format!(
                    r##"<li class="l{lvl}"><a href="#{id}">{}</a></li>"##,
                    esc(text)
                )
            })
            .collect();
        format!(r#"<nav class="rail" aria-label="On this page"><h2 class="panel-h">On this page</h2><ol>{items}</ol></nav>"#)
    } else {
        String::new()
    };
    let panels = render_panels(x);
    // the rail holds only the contents, sticky; the rest sits under the text, in the page's own scroll
    let side = if rail.is_empty() { String::new() } else { format!(r#"<aside class="side">{rail}</aside>"#) };
    let panels = if panels.is_empty() { panels } else { format!(r#"<div class="around">{panels}</div>"#) };
    let lead_cap = lead_key
        .as_ref()
        .and_then(|k| x.images.iter().find(|i| file_key(&i.file) == *k))
        .map(|i| i.caption.as_str())
        .unwrap_or("");
    let figure = x.image.as_deref().map(|f| lead_image(f, lead_cap, hide)).unwrap_or_default();
    let figure = format!("{figure}{}", x.facts.as_ref().map(render_facts).unwrap_or_default());
    let sources = render_sources(&x.refs);

    // the blended Related list replaces the plain one when there is one
    let see_also = if v.related.items.is_empty() || !x.related.is_empty() {
        String::new()
    } else {
        let items: String = v
            .related
            .items
            .iter()
            .map(|(slug, title)| {
                let t = if title.is_empty() { slug } else { title };
                format!(
                    r#"<li><a class="ulink" href="/article/{}">{}</a></li>"#,
                    esc(slug),
                    esc(clean_title(t))
                )
            })
            .collect();
        format!(r#"<section class="see-also"><h2>See also</h2><ul>{items}</ul></section>"#)
    };

    let main = format!(
        r#"<main class="page article-wrap{norail}">
<article class="article">
<h1 class="display">{title}</h1>
<div class="byline">{switcher}<p class="meta">{prov}</p></div>
{figure}<div class="prose">{body_html}</div>
{gallery_html}
{sources}
{panels}
{see_also}
{map}
</article>
{side}
</main>"#,
        norail = if side.is_empty() { " no-rail" } else { "" },
        title = esc(&v.display_title),
    );
    let desc = crate::home::lead(&a.body, 200);
    let social = Social {
        title: &v.display_title,
        desc: if desc.is_empty() { SITE_DESC } else { &desc },
        image: format!("/og/{}.png", v.base),
        path: Some(format!("/article/{}", v.base)),
    };
    page_with(&format!("{} — lore", v.display_title), total, "", false, &main, &social)
}

/// Percent-encode a query-string value (spaces as `+`).
fn url_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            b' ' => "+".into(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Where a results page sits in the whole list.
struct Paging {
    /// 1-based.
    page: usize,
    /// Results in the whole list.
    found: usize,
    /// Spelling correction was turned off (`exact=1`); later pages keep it off.
    exact: bool,
}

/// `levels[i]` is how many reading levels hit `i` has (0 when it has only the original).
#[allow(clippy::too_many_arguments)]
fn render_results(
    q: &str,
    spell: Option<&(String, String)>,
    hits: &[Hit],
    levels: &[usize],
    pos: &[Option<[f32; 3]>],
    thumbs: &[Option<String>],
    near: &[[f32; 3]],
    built: Option<u64>,
    total: u64,
    ms: u128,
    semantic: bool,
    paging: Paging,
) -> Html<String> {
    let mode = if semantic { "keyword + semantic" } else { "keyword" };
    let secs = format!("{:.1} s", ms as f64 / 1000.0);
    // Google-style: the corrected query was searched; one click gets the original
    let dym = spell.map_or(String::new(), |(fixed, orig)| {
        format!(
            r#"<p class="lede spell">Showing results for <a class="ulink" href="/search?q={fe}"><strong>{f}</strong></a>. Search instead for <a class="ulink" href="/search?q={oe}&amp;exact=1">{o}</a>.</p>"#,
            fe = url_encode(fixed),
            f = esc(fixed),
            oe = url_encode(orig),
            o = esc(orig),
        )
    });
    let main = if hits.is_empty() {
        format!(
            r#"<main class="page results"><div class="col">
<h1 class="display">Nothing for “{q}”</h1>{dym}
<p class="lede">No title or text matched. Try fewer or different words, or open a <a class="ulink" href="/random">random article</a>.</p>
</div></main>"#,
            q = esc(q)
        )
    } else {
        let body: String = hits
            .iter()
            .zip(levels)
            .zip(pos)
            .enumerate()
            .map(|(i, ((h, n), p))| {
                let mut meta = format!(r#"<span class="chip">{}</span>"#, esc(&source_label(&h.source).to_lowercase()));
                if *n > 1 {
                    meta.push_str(&format!("<span>{n} levels</span>"));
                }
                for d in h.domains.iter().take(2) {
                    meta.push_str(&format!("<span>{}</span>", esc(d)));
                }
                let at = p.map_or(String::new(), |[x, y, z]| format!(r#" data-pos="{x:.4},{y:.4},{z:.4}""#));
                format!(
                    r#"<li class="hit"{at}><a href="/article/{slug}">{thumb}<span class="hit-title">{title}</span><span class="hit-snip">{snip}</span><span class="hit-meta">{meta}</span></a></li>"#,
                    slug = esc(&h.slug),
                    title = esc(clean_title(&h.title)),
                    snip = h.snippet,
                    thumb = thumbs.get(i).cloned().flatten().map_or(String::new(), |u| format!(
                        r#"<img class="hit-thumb" src="{}" alt="" width="56" height="56" loading="lazy" decoding="async" referrerpolicy="no-referrer" onerror="this.remove()">"#,
                        esc(&u)
                    )),
                )
            })
            .collect();
        // the hits on the map, beside the list; the script lays the two out side by side
        let placed = pos.iter().filter(|p| p.is_some()).count();
        let map = match built {
            Some(built) if placed > 0 => format!(
                r#"
<noscript><style>.atlas {{ display: none; }}</style></noscript>
<section class="atlas satlas" id="atlas" data-built="{built}" data-mode="search" hidden>
<canvas id="atlas-canvas" role="img" aria-label="Map of the corpus with {placed} of these results marked"></canvas>
<script type="application/json" class="atlas-data">{data}</script>
</section>"#,
                data = json_blob(&serde_json::json!({ "near": near.iter().map(|p| round3(*p)).collect::<Vec<_>>() })),
            ),
            _ => String::new(),
        };
        let first = (paging.page - 1) * PER_PAGE;
        let shown = if paging.page == 1 && paging.found <= PER_PAGE {
            format!("{} results", hits.len())
        } else {
            format!("{}–{} of {} results", first + 1, first + hits.len(), paging.found)
        };
        // a plain link to the next page; the script turns it into "load more" in place
        let more = if first + hits.len() < paging.found {
            format!(
                r#"<p class="more"><a class="more-link ulink" href="/search?q={qe}&amp;page={next}{ex}" data-page="{next}" rel="next">more results</a></p>"#,
                qe = url_encode(q),
                ex = if paging.exact { "&amp;exact=1" } else { "" },
                next = paging.page + 1,
            )
        } else {
            String::new()
        };
        format!(
            r#"<main class="page results"><div class="col">{dym}
<p class="meta">{shown} · {mode} · {secs}</p>
<ol class="hits" start="{start}">{body}</ol>{more}
</div>{map}</main>"#,
            start = first + 1,
        )
    };
    page(&format!("{q} — lore search"), total, q, false, &main)
}

fn not_found(total: u64, slug: &str) -> Response {
    let words = slug.replace('-', " ");
    let main = format!(
        r#"<main class="page"><div class="col">
<h1 class="display">No article here</h1>
<p class="meta" style="margin-top:14px">/article/{slug}</p>
<p class="lede">Nothing is stored at this address. <a class="ulink" href="/search?q={query}">Search for “{words}”</a> or open a <a class="ulink" href="/random">random article</a>.</p>
</div></main>"#,
        slug = esc(slug),
        query = esc(&words.replace(' ', "+")),
        words = esc(&words),
    );
    (StatusCode::NOT_FOUND, page("Not found — lore", total, "", false, &main)).into_response()
}

/// The reading level the reader last chose (the `lvl` cookie), if any.
fn preferred_level(headers: &HeaderMap) -> Option<Level> {
    let cookies = headers.get(header::COOKIE)?.to_str().ok()?;
    cookies
        .split(';')
        .filter_map(|c| c.trim().strip_prefix("lvl="))
        .next()
        .and_then(Level::parse)
}

// ------------------------------------------------------------------
// Handlers
// ------------------------------------------------------------------

async fn index_handler(State(state): State<Arc<AppState>>) -> Response {
    let total = state.total;
    let main = blocking(&state, move |s| {
        let Some(atlas) = &s.atlas else {
            return s.with_db(|db| crate::home::render_main(db, &s.home, s.total));
        };
        // The marker's position is worked out in the background (it can need the
        // embedding server); until it is known the page shows no marker.
        let today = s.with_db(|db| crate::home::today(db, &s.home))?.map(|t| {
            let cached = s.today_at.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let at = cached.filter(|(slug, _)| *slug == t.slug).and_then(|(_, at)| at);
            (t, at)
        });
        let view = crate::home::AtlasView { built_at: atlas.built_at, placed: atlas.len(), today };
        Ok(crate::home::render_atlas_main(&view, s.total))
    })
    .await;
    place_today_soon(&state);
    {
        let st = state.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(e) = st.lore.sources() {
                tracing::warn!("source counts: {e:#}");
            }
        });
    }
    match main {
        Ok(main) => page("lore", total, "", true, &main).into_response(),
        Err(e) => err500(e),
    }
}

/// Where the code and the packs live.
const REPO_URL: &str = "https://github.com/muni-works/lore";
const PACKS_URL: &str = "https://huggingface.co/datasets/municipal-robotics/lore";

/// The `<main>` for `/open-source`: the code's license, how to run it, and what
/// this server's data is licensed under (from the installed sources).
fn render_open_source(sources: &[lore_query::cite::SourceInfo]) -> String {
    let rows: String = sources
        .iter()
        .map(|s| {
            let license = if s.license.is_empty() { "see the source" } else { s.license.as_str() };
            format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td></tr>",
                esc(&source_label(&s.source)),
                fmt_count(s.articles),
                esc(license)
            )
        })
        .collect();
    let data = if rows.is_empty() {
        String::new()
    } else {
        format!("<table><thead><tr><th>Source</th><th>Articles</th><th>License</th></tr></thead><tbody>{rows}</tbody></table>")
    };
    format!(
        r##"<main class="page"><div class="col">
<p class="meta">Open source</p>
<h1 class="display">Run it yourself.</h1>
<article class="prose open">
<p>lore is one small server plus downloadable data packs. The code is MIT licensed and the packs are open data, so you can run this whole site on your own machine, offline, and point your agents at it.</p>
<h2>Code</h2>
<p>The source is at <a href="{REPO_URL}">github.com/muni-works/lore</a>. It is a Rust workspace with the reader, the search engine, the atlas, the JSON API and the MCP server. The license is MIT, copyright Cam Pedersen. Issues and pull requests are welcome.</p>
<pre><code>git clone {REPO_URL}.git &amp;&amp; cd lore
cargo build --release -p lore-cli
./target/release/lore pull wikipedia-simple
./target/release/lore --foreground serve</code></pre>
<p>That serves Simple English Wikipedia at <code>localhost:3000</code>. It has about 220,000 articles and is a 500 MB download. The repository has a Dockerfile if you would rather build an image.</p>
<h2>Data</h2>
<p>A pack is a folder of read-only files (SQLite, vectors, the atlas) with a manifest that states its license and attribution. We publish packs as a <a href="{PACKS_URL}">Hugging Face dataset</a>, and <code>lore pull</code> checks every file's sha256.</p>
<p>The code and the data are licensed separately. Each article keeps its source's license and links back to where it came from. This server has:</p>
{data}
<p>A model writes the reading-level rewrites from the original text, and they keep the original's license. Cite the original for facts.</p>
<h2>For agents</h2>
<p>Every lore server speaks MCP at <code>/mcp</code> and has a JSON API with stable passage ids, so an agent can quote exactly what it read. The <a href="/agents">agents page</a> has the setup.</p>
</article>
</div></main>"##
    )
}

/// The `<main>` for `/agents`: how to connect over MCP, the tools, the JSON API and
/// how to cite. `base` is this server's public origin, no trailing slash.
const AGENTS_HTML: &str = include_str!("../assets/agents.html");

fn render_agents(base: &str, semantic: bool) -> String {
    let note = if semantic {
        "Search on this server is by keyword and by meaning."
    } else {
        "Search on this server is by keyword."
    };
    AGENTS_HTML.replace("{base}", &esc(base.trim_end_matches('/'))).replace("{search_note}", note)
}

async fn agents_handler(State(state): State<Arc<AppState>>) -> Response {
    let main = render_agents(&lore_query::cite::public_url(), state.lore.semantic_enabled());
    page("For agents · lore", state.total, "", false, &main).into_response()
}

async fn open_source_handler(State(state): State<Arc<AppState>>) -> Response {
    let total = state.total;
    match blocking(&state, |s| Ok(s.lore.sources()?)).await {
        Ok(sources) => page("Open source · lore", total, "", false, &render_open_source(&sources)).into_response(),
        Err(e) => err500(e),
    }
}

// ---- atlas ----------------------------------------------------------------

fn rowid_of(s: &AppState, slug: &str) -> Result<Option<u32>> {
    s.with_db(|db| {
        let r: Option<i64> = rusqlite::OptionalExtension::optional(db.conn().query_row(
            "SELECT rowid FROM articles WHERE slug = ?1",
            [slug],
            |r| r.get(0),
        ))?;
        Ok(r.map(|r| r as u32))
    })
}

/// Where text lands on the map: the position of the placed article nearest
/// it in meaning, with that article's rowid. Meaning only, no keyword search:
/// a keyword pass over 10M bodies can take seconds and hold a connection.
/// `Err` when the embedding server cannot be reached.
fn locate(s: &AppState, atlas: &Atlas, q: &str) -> Result<Option<([f32; 3], u32)>> {
    for id in s.nearest_by_meaning(q, 20)? {
        if let Some(p) = atlas.position(id) {
            return Ok(Some((p, id)));
        }
    }
    Ok(None)
}

/// Today's article on the map: its own position when it is placed, otherwise
/// that of the best placed hit of a search for its opening text. `Err` means
/// "ask again later": a keyword-only answer is not a placement by meaning.
fn place_today(s: &AppState, atlas: &Atlas, t: &crate::home::Today) -> Result<Option<[f32; 3]>> {
    if let Some(p) = rowid_of(s, &t.slug)?.and_then(|r| atlas.position(r)) {
        return Ok(Some(p));
    }
    // title and the start of the lead: enough meaning to place it, short enough that the
    // keyword half of the search stays cheap
    let gist: String = t.lead.chars().take(90).collect();
    Ok(locate(s, atlas, &format!("{}. {gist}", t.title))?.map(|(p, _)| p))
}

/// Work out where today's article sits, off the request path, unless that is
/// already known. A failure is not remembered, so a later page view tries again.
fn place_today_soon(state: &Arc<AppState>) {
    use std::sync::atomic::Ordering::SeqCst;
    if state.atlas.is_none() || state.placing.swap(true, SeqCst) {
        return;
    }
    let st = state.clone();
    tokio::task::spawn_blocking(move || {
        struct Done<'a>(&'a std::sync::atomic::AtomicBool);
        impl Drop for Done<'_> {
            fn drop(&mut self) {
                self.0.store(false, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let _done = Done(&st.placing);
        let (Some(atlas), Ok(Some(t))) = (&st.atlas, st.with_db(|db| crate::home::today(db, &st.home))) else {
            return;
        };
        let known = matches!(&*st.today_at.lock().unwrap_or_else(|e| e.into_inner()), Some((slug, _)) if *slug == t.slug);
        if known {
            return;
        }
        match place_today(&st, atlas, &t) {
            Ok(at) => *st.today_at.lock().unwrap_or_else(|e| e.into_inner()) = Some((t.slug, at)),
            Err(e) => tracing::warn!("today's article not placed yet: {e:#}"),
        }
    });
}

/// Atlas files are fetched with the build time in the address, so they can be cached for good.
fn atlas_file(content_type: &'static str, body: impl IntoResponse) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        body,
    )
        .into_response()
}

async fn atlas_handler(State(state): State<Arc<AppState>>) -> Response {
    match &state.atlas {
        Some(a) => atlas_file("application/json", a.json.clone()),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn atlas_titles_handler(State(state): State<Arc<AppState>>) -> Response {
    match &state.atlas {
        Some(a) => atlas_file("text/plain; charset=utf-8", a.titles.clone()),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn atlas_points_handler(State(state): State<Arc<AppState>>) -> Response {
    match &state.atlas {
        Some(a) => atlas_file("application/octet-stream", a.sample.clone()),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Deserialize)]
struct OverviewQuery {
    n: Option<usize>,
    /// cut into columnar blocks of this many points, for a reader that draws as it goes
    c: Option<usize>,
}

/// The overview (atlas v2), or its first `n` points: any prefix is a fair sample.
async fn atlas_overview_handler(State(state): State<Arc<AppState>>, Query(q): Query<OverviewQuery>) -> Response {
    let Some(ov) = state.atlas.as_ref().and_then(|a| a.overview.as_ref()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let n = ov.len() / 12;
    if let Some(c) = q.c {
        return atlas_file("application/octet-stream", lore_query::atlas::blocks(ov, n, q.n.unwrap_or(n), c));
    }
    match q.n {
        Some(m) if m < n => atlas_file("application/octet-stream", lore_query::atlas::prefix(ov, n, m)),
        _ => atlas_file("application/octet-stream", ov.clone()),
    }
}

async fn atlas_tiles_handler(State(state): State<Arc<AppState>>) -> Response {
    match &state.atlas {
        Some(a) if !a.tiles.is_empty() => atlas_file("application/json", a.tiles_json.clone()),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Deserialize)]
struct TileQuery {
    t: usize,
}

/// Titles for a tile's most linked-to points, written on the map when it is zoomed far in.
async fn atlas_tile_names_handler(State(state): State<Arc<AppState>>, Query(q): Query<TileQuery>) -> Response {
    match state.atlas.as_ref().and_then(|a| a.tile_names.get(q.t)) {
        Some(j) => atlas_file("application/json", j.clone()),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// One detail tile's points (atlas v2), loaded by the map as it is zoomed.
async fn atlas_tile_handler(State(state): State<Arc<AppState>>, Query(q): Query<TileQuery>) -> Response {
    let got = blocking(&state, move |s| match &s.atlas {
        Some(a) => a.tile(q.t),
        None => Ok(None),
    })
    .await;
    match got {
        Ok(Some(b)) => atlas_file("application/octet-stream", b),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => err500(e),
    }
}

#[derive(Serialize)]
struct Located {
    p: [f32; 3],
    slug: String,
    title: String,
    /// where the next nearest placed articles in meaning sit, nearest first
    near: Vec<[f32; 3]>,
}

/// Where a search lands on the map: the position of its best hit that is
/// placed. `null` when none of the top hits is.
async fn atlas_locate_handler(
    State(state): State<Arc<AppState>>,
    Query(params): Query<SearchQuery>,
) -> Response {
    let q = params.q.trim().to_string();
    if state.atlas.is_none() || q.is_empty() {
        return Json(None::<Located>).into_response();
    }
    let found = blocking(&state, move |s| {
        let Some(atlas) = &s.atlas else { return Ok(None) };
        let mut ids = s.nearest_by_meaning(&q, 40).unwrap_or_default();
        if ids.is_empty() {
            // no embeddings server: the best keyword hit and its neighbours
            let top = s.search(&q, 1)?.hits.into_iter().next();
            if let Some(r) = top.map(|h| rowid_of(s, &h.slug)).transpose()?.flatten() {
                ids = std::iter::once(r).chain(s.neighbours_of(r, 39)).collect();
            }
        }
        let mut placed = ids.into_iter().filter_map(|id| atlas.position(id).map(|p| (id, p)));
        let Some((id, p)) = placed.next() else { return Ok(None) };
        let near = placed.map(|(_, p)| p).take(12).collect();
        let hit = s.with_db(|db| lore_query::hits_by_rowid(db, &[id]))?.into_iter().next();
        Ok(hit.map(|h| Located { p, title: clean_title(&h.title).to_string(), slug: h.slug, near }))
    })
    .await;
    match found {
        Ok(l) => Json(l).into_response(),
        Err(e) => err500(e),
    }
}

#[derive(Deserialize)]
struct SlugQuery {
    slug: String,
}

/// Where an article's nearest articles in meaning sit on the map, nearest first: the
/// connections drawn from the marker. By its own vector when it has one, otherwise by
/// a search for its title.
async fn atlas_near_handler(State(state): State<Arc<AppState>>, Query(q): Query<SlugQuery>) -> Response {
    let near = blocking(&state, move |s| {
        let Some(atlas) = &s.atlas else { return Ok(vec![]) };
        let base = s.levels.base(&q.slug).to_string();
        let mut ids = match rowid_of(s, &base)? {
            Some(r) => s.neighbours_of(r, 40),
            None => vec![],
        };
        if ids.is_empty() {
            let title = s.with_db(|db| {
                Ok(rusqlite::OptionalExtension::optional(db.conn().query_row(
                    "SELECT title FROM articles WHERE slug = ?1",
                    [&base],
                    |r| r.get::<_, String>(0),
                ))?)
            })?;
            if let Some(t) = title {
                ids = s.nearest_by_meaning(clean_title(&t), 41).unwrap_or_default();
                ids.retain(|&id| Some(id) != rowid_of(s, &base).ok().flatten());
            }
        }
        Ok(ids.into_iter().filter_map(|id| atlas.position(id)).take(12).collect::<Vec<_>>())
    })
    .await;
    match near {
        Ok(n) => ([(header::CACHE_CONTROL, "public, max-age=3600")], Json(n)).into_response(),
        Err(e) => err500(e),
    }
}

/// An article's place and surroundings, `{self, near, links}` as on its page, for walk mode.
async fn atlas_around_handler(State(state): State<Arc<AppState>>, Query(q): Query<SlugQuery>) -> Response {
    let data = blocking(&state, move |s| {
        let base = s.levels.base(&q.slug).to_string();
        let row: Option<(String, String)> = s.with_db(|db| {
            Ok(rusqlite::OptionalExtension::optional(db.conn().query_row(
                "SELECT title, substr(body, 1, 200) FROM articles WHERE slug = ?1",
                [&base],
                |r| Ok((r.get(0)?, r.get(1)?)),
            ))?)
        })?;
        let Some((t, body)) = row else { return Ok(None) };
        let t = named(&t, &base, &body);
        article_map_data(s, &base, clean_title(&t))
    })
    .await;
    match data {
        Ok(Some(d)) => ([(header::CACHE_CONTROL, "public, max-age=3600")], Json(d)).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => err500(e),
    }
}

#[derive(Deserialize)]
struct OpenQuery {
    id: u32,
}

#[derive(Serialize)]
struct Peek {
    slug: String,
    title: String,
    source: String,
    lead: String,
    /// where its nearest articles in meaning sit on the map, nearest first
    near: Vec<[f32; 3]>,
}

/// What a point on the map stands for, for the preview shown before a click.
async fn atlas_peek_handler(State(state): State<Arc<AppState>>, Query(q): Query<OpenQuery>) -> Response {
    let peek = blocking(&state, move |s| {
        let slug: Option<String> = s.with_db(|db| {
            Ok(rusqlite::OptionalExtension::optional(db.conn().query_row(
                "SELECT slug FROM articles WHERE rowid = ?1",
                [q.id],
                |r| r.get(0),
            ))?)
        })?;
        let Some(a) = slug.map(|slug| s.article(&slug)).transpose()?.flatten() else {
            return Ok(None);
        };
        Ok(Some(Peek {
            title: clean_title(&a.title).to_string(),
            lead: crate::home::lead(&a.body, 170),
            source: source_label(&source_str(&a.source)).to_lowercase(),
            slug: a.slug,
            near: match &s.atlas {
                Some(atlas) => s.neighbours_of(q.id, 24).into_iter().filter_map(|id| atlas.position(id)).take(12).collect(),
                None => vec![],
            },
        }))
    })
    .await;
    match peek {
        // a point always stands for the same article, so the preview can be kept
        Ok(Some(p)) => ([(header::CACHE_CONTROL, "public, max-age=86400")], Json(p)).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => err500(e),
    }
}

#[derive(Serialize)]
struct LinkPeek {
    slug: String,
    title: String,
    source: String,
    lead: String,
    /// how many articles link here, when rank.db knows
    indeg: Option<u32>,
    /// a small lead-image thumbnail URL
    image: Option<String>,
}

/// What an inline link points at, for the hover card / tap sheet. Reads only the head of
/// the body, so it stays cheap for long articles.
async fn link_peek_handler(State(state): State<Arc<AppState>>, Path(slug): Path<String>) -> Response {
    let peek = blocking(&state, move |s| {
        let row: Option<(String, String, String, String)> = s.with_db(|db| {
            Ok(rusqlite::OptionalExtension::optional(db.conn().query_row(
                "SELECT slug, title, source, substr(body, 1, 2000) FROM articles WHERE slug = ?1",
                [&slug],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            ))?)
        })?;
        let Some((slug, title, source, body)) = row else { return Ok(None) };
        let base = s.levels.base(&slug).to_string();
        let (indeg, image) = if source == "wikipedia" {
            // no thumbnail when the article or its image is sensitive: a card has no room to warn
            let image = s.page_meta(&base)?.and_then(|m| m.image).filter(|i| !sensitive([i.as_str(), title.as_str()])).map(|i| {
                wm_thumb(i.trim_start_matches("File:").trim_start_matches("Image:").trim(), 320)
            });
            (s.indeg([base.as_str()]).get(&base).copied(), image)
        } else {
            (None, None)
        };
        Ok(Some(LinkPeek {
            title: clean_title(if title.is_empty() { &slug } else { &title }).to_string(),
            lead: crate::home::lead(&body, 220),
            source: source_label(&source).to_lowercase(),
            slug,
            indeg,
            image,
        }))
    })
    .await;
    match peek {
        Ok(Some(p)) => ([(header::CACHE_CONTROL, "public, max-age=86400")], Json(p)).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => err500(e),
    }
}

/// Open the article a point on the map stands for.
async fn atlas_open_handler(State(state): State<Arc<AppState>>, Query(q): Query<OpenQuery>) -> Response {
    let slug = blocking(&state, move |s| {
        s.with_db(|db| {
            Ok(rusqlite::OptionalExtension::optional(db.conn().query_row(
                "SELECT slug FROM articles WHERE rowid = ?1",
                [q.id],
                |r| r.get::<_, String>(0),
            ))?)
        })
    })
    .await;
    match slug {
        Ok(Some(slug)) => Redirect::to(&format!("/article/{slug}")).into_response(),
        Ok(None) => Redirect::to("/").into_response(),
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
struct LevelQuery {
    level: Option<String>,
}

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
    /// 1-based page of [`PER_PAGE`] results (HTML and JSON).
    page: Option<usize>,
    /// Raw offset into the results (JSON); wins over `page`.
    offset: Option<usize>,
    /// Results per response (JSON), at most 100.
    limit: Option<usize>,
    /// Search the query as typed, without spelling correction.
    exact: Option<u8>,
}

impl SearchQuery {
    fn page(&self) -> usize {
        self.page.unwrap_or(1).max(1)
    }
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
    let page_no = params.page();
    let qq = q.clone();
    let exact = params.exact.unwrap_or(0) != 0;
    let t = std::time::Instant::now();
    let res = blocking(&state, move |s| {
        let (qq, orig) = respell(s, &qq, exact);
        let (hits, found, sem) = hybrid_search(s, &qq, (page_no - 1) * PER_PAGE, PER_PAGE)?;
        let ms = t.elapsed().as_millis();
        // lead-image thumbnails for the first few hits only: a few primary-key lookups
        let thumbs: Vec<Option<String>> = hits
            .iter()
            .enumerate()
            .map(|(i, h)| {
                if i >= THUMBS || h.source != "wikipedia" {
                    return None;
                }
                let img = s.page_meta(&h.slug).ok().flatten()?.image?;
                if sensitive([img.as_str(), h.title.as_str()]) {
                    return None;
                }
                Some(wm_thumb(img.trim_start_matches("File:").trim_start_matches("Image:").trim(), 112))
            })
            .collect();
        // where each hit sits on the map, when it has been placed
        let Some(atlas) = &s.atlas else {
            let n = hits.len();
            return Ok((hits, found, sem, vec![None; n], vec![], ms, thumbs, qq, orig));
        };
        let rows = hits.iter().map(|h| rowid_of(s, &h.slug)).collect::<Result<Vec<_>>>()?;
        let pos = rows.iter().map(|r| r.and_then(|r| atlas.position(r))).collect();
        // the nearest in meaning to the top hits, faint on the map around them
        let mut seen: std::collections::HashSet<u32> = rows.iter().flatten().copied().collect();
        let mut near = vec![];
        for r in rows.iter().flatten().take(5) {
            for n in s.neighbours_of(*r, 40) {
                if near.len() < 150 && seen.insert(n) {
                    if let Some(p) = atlas.position(n) {
                        near.push(p);
                    }
                }
            }
        }
        Ok((hits, found, sem, pos, near, ms, thumbs, qq, orig))
    })
    .await;
    match res {
        Ok((hits, found, sem, pos, near, ms, thumbs, shown, orig)) => {
            let levels: Vec<usize> = hits
                .iter()
                .map(|h| state.levels.versions(state.levels.base(&h.slug)).len())
                .collect();
            let built = state.atlas.as_ref().map(|a| a.built_at);
            let paging = Paging { page: page_no, found, exact };
            let spell = orig.map(|o| (shown, o));
            render_results(&q, spell.as_ref(), &hits, &levels, &pos, &thumbs, &near, built, total, ms, sem, paging).into_response()
        }
        Err(e) => err500(e),
    }
}

async fn search_json_handler(
    State(state): State<Arc<AppState>>,
    Query(params): Query<SearchQuery>,
) -> Response {
    // a plain `?q=` keeps the old shape (an array of the first page); asking for a
    // page or offset gets `{hits, total, offset, has_more}`
    let paged = params.page.is_some() || params.offset.is_some() || params.limit.is_some();
    let limit = params.limit.unwrap_or(PER_PAGE).clamp(1, 100);
    let offset = params.offset.unwrap_or((params.page() - 1) * limit);
    let q = params.q;
    let exact = params.exact.unwrap_or(0) != 0;
    let res = blocking(&state, move |s| {
        let (q, orig) = respell(s, &q, exact);
        hybrid_search(s, &q, offset, limit).map(|r| (r, q, orig))
    })
    .await;
    match res {
        // the bare-array shape can't carry fields: the correction rides in a header
        Ok(((hits, _, _), q, orig)) if !paged => {
            let mut r = Json(hits).into_response();
            if let Some(v) = orig.and(axum::http::HeaderValue::from_str(&q).ok()) {
                r.headers_mut().insert("x-lore-corrected", v);
            }
            r
        }
        Ok(((hits, total, semantic), q, orig)) => {
            let has_more = offset + hits.len() < total;
            // `corrected`: the query searched in place of `original` (both null when none)
            let corrected = orig.as_ref().map(|_| q);
            Json(serde_json::json!({ "hits": hits, "total": total, "offset": offset, "has_more": has_more, "semantic": semantic, "corrected": corrected, "original": orig }))
                .into_response()
        }
        Err(e) => err500(e),
    }
}

fn png(bytes: Vec<u8>) -> Response {
    ([(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "public, max-age=86400")], bytes).into_response()
}

/// The site's own preview card.
async fn og_site_handler(State(state): State<Arc<AppState>>) -> Response {
    let count = fmt_count(state.total);
    match tokio::task::spawn_blocking(move || crate::og::site(&lore_query::cite::public_url(), &count)).await {
        Ok(Ok(card)) => png(card),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// An article's preview card, `/og/<slug>.png`: its title, source and license.
async fn og_article_handler(State(state): State<Arc<AppState>>, Path(file): Path<String>) -> Response {
    let Some(slug) = file.strip_suffix(".png").map(str::to_string) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let count = fmt_count(state.total);
    let card = blocking(&state, move |s| {
        let Some(v) = s.get_article(&slug, None)? else { return Ok(None) };
        let base = lore_query::cite::public_url();
        let source = source_str(&v.article.source);
        let license = s.license_of(&v.article.slug)?.unwrap_or_else(|| lore_core::default_license(&source).to_string());
        let card = crate::og::article(&base, clean_title(&v.display_title), &source, &license)
            // a title in a script the card's font lacks gets the site's card
            .or_else(|_| crate::og::site(&base, &count))?;
        Ok(Some(card))
    })
    .await;
    match card {
        Ok(Some(card)) => png(card),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => err500(e),
    }
}

async fn article_handler(
    State(state): State<Arc<AppState>>,
    Path(slug): Path<String>,
    Query(lq): Query<LevelQuery>,
    headers: HeaderMap,
) -> Response {
    let total = state.total;
    let s2 = slug.clone();
    // A plain address opens at the reader's remembered level when the article has it.
    // An address that names a level (`…-intro`, or `?level=`) always wins.
    let asked = lq.level.as_deref().and_then(Level::parse);
    let pref = match asked {
        Some(l) => Some(l),
        None => preferred_level(&headers),
    }
    .filter(|l| *l != Level::Original);
    let res = blocking(&state, move |s| {
        let mut v = None;
        if let Some(level) = pref {
            if s.levels.base(&s2) == s2 {
                v = s.get_article(&s2, Some(level))?;
            }
        }
        let Some(v) = v.map_or_else(|| s.get_article(&s2, None), |v| Ok(Some(v)))? else { return Ok(None) };
        // the map is extra: an article still opens if it cannot be placed
        let map = article_map(s, &v.base, &v.display_title).unwrap_or_default();
        let extras = article_extras(s, &v).unwrap_or_else(|e| {
            tracing::warn!("article extras for {}: {e:#}", v.base);
            Extras::default()
        });
        Ok(Some((v, map, extras)))
    })
    .await;
    match res {
        // the page depends on the level cookie, so caches must not share it across readers
        Ok(Some((v, map, x))) => ([(header::VARY, "Cookie")], render_article(&v, total, &map, &x)).into_response(),
        Ok(None) => {
            // a redirect title or plural (`/article/usa`, `/article/mitochondria`): send to the article
            let s2 = slug.clone();
            match blocking(&state, move |s| s.canonical_slug(&s2)).await {
                Ok(Some(to)) => Redirect::permanent(&format!("/article/{to}")).into_response(),
                _ => not_found(total, &slug),
            }
        }
        Err(e) => err500(e),
    }
}

#[derive(Deserialize)]
struct PassageParams {
    #[serde(default)]
    q: String,
    source: Option<String>,
    limit: Option<usize>,
    per: Option<usize>,
}

fn api_response(r: std::result::Result<serde_json::Value, crate::api::ApiError>) -> Response {
    use crate::api::ApiError;
    match r {
        Ok(v) => Json(v).into_response(),
        Err(ApiError::BadRequest(m)) => (StatusCode::BAD_REQUEST, m).into_response(),
        Err(ApiError::NotFound(m)) => (StatusCode::NOT_FOUND, m).into_response(),
        Err(ApiError::Internal(e)) => err500(e),
    }
}

/// The stored row plus citation fields (sections, passage ids, offsets, license,
/// QID, URLs); `?level=`, `?section=`, `?offset=`, `?max_chars=` select text.
async fn article_json_handler(
    State(state): State<Arc<AppState>>,
    Path(slug): Path<String>,
    Query(q): Query<crate::api::ArticleQuery>,
) -> Response {
    let r = tokio::task::spawn_blocking(move || crate::api::article(&state.lore, &slug, &q)).await;
    api_response(r.unwrap_or_else(|e| Err(anyhow::anyhow!(e).into())))
}

/// Best passages of the top search hits, citable by id and offsets.
async fn passages_json_handler(State(state): State<Arc<AppState>>, Query(p): Query<PassageParams>) -> Response {
    let q = crate::api::PassageQuery { q: p.q, source: p.source, limit: p.limit, per: p.per };
    let r = tokio::task::spawn_blocking(move || crate::api::passages(&state.lore, &q)).await;
    api_response(r.unwrap_or_else(|e| Err(anyhow::anyhow!(e).into())))
}

/// Installed sources with article counts and default licenses.
async fn sources_json_handler(State(state): State<Arc<AppState>>) -> Response {
    let r = tokio::task::spawn_blocking(move || crate::api::sources(&state.lore)).await;
    api_response(r.unwrap_or_else(|e| Err(anyhow::anyhow!(e).into())))
}

/// `{qid, label, description, aliases, enwiki, facts:[{pid, property, values}]}` from wikidata.db.
async fn facts_json_handler(State(state): State<Arc<AppState>>, Path(slug): Path<String>) -> Response {
    match blocking(&state, move |s| Ok(s.facts(&slug))).await {
        Ok(Some(f)) => Json(f).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, "no wikidata facts for this article").into_response(),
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
    #[test]
    fn math_renders_as_katex_spans() {
        let md = "Mass and energy: $E = mc^2$, where c is light speed.\n\n$$F = G \\frac{m_1 m_2}{r^2}$$\n\nwhere G is constant. It costs $5 and $10.";
        let (html, _) = render_body(md, &[("Energy".into(), "energy".into())]);
        assert!(html.contains(r#"<span class="math math-inline">E = mc^2</span>"#), "{html}");
        assert!(html.contains(r#"<span class="math math-display">F = G \frac{m_1 m_2}{r^2}</span>"#), "{html}");
        assert!(html.contains("$5 and $10"), "{html}");
    }

    use super::*;

    #[test]
    fn promotes_wiki_headings() {
        let md = promote_bare_headings("Intro text here.\n\nHistory\n\nBody.\n");
        assert!(md.contains("## History"));
    }

    fn secs(v: &[(u8, &str)]) -> Vec<(u8, String)> {
        v.iter().map(|(l, t)| (*l, t.to_string())).collect()
    }

    #[test]
    fn splits_heading_glued_to_paragraph() {
        let body = "Partridge Wilson Engineering was a company.\n\nHistory The business of Partridge Wilson was formed in 1926.\n\nElectric road vehicles\n\nDevelopment\n\nIn 1934 it began.";
        let md = wiki_markdown(body, &secs(&[(2, "History"), (2, "Electric road vehicles"), (3, "Development")]));
        assert!(md.contains("\n\n## History\n\nThe business of Partridge Wilson"), "{md}");
        assert!(md.contains("## Electric road vehicles\n\n### Development\n\nIn 1934"), "{md}");
        // lowercase after the title: an ordinary sentence, left alone
        let md = wiki_markdown("Lead.\n\nHistory of the firm is long.", &secs(&[(2, "History")]));
        assert!(!md.contains("## History"), "{md}");
    }

    #[test]
    fn splits_merged_headings_with_levels() {
        let body = "Lead.\n\nRings and moons\n\nText.\n\nGravitational domain and influence Planetary rings\n\nJupiter has a faint ring.\n\nObservation and exploration history Pre-telescopic research The first records.";
        let s = secs(&[
            (2, "Rings and moons"),
            (2, "Gravitational domain and influence"),
            (3, "Planetary rings"),
            (2, "Observation and exploration history"),
            (3, "Pre-telescopic research"),
        ]);
        let md = wiki_markdown(body, &s);
        assert!(md.contains("## Gravitational domain and influence\n\n### Planetary rings\n\nJupiter has"), "{md}");
        assert!(md.contains("## Observation and exploration history\n\n### Pre-telescopic research\n\nThe first records."), "{md}");
        let (_, toc) = render_body(&md, &[]);
        let ids: Vec<&str> = toc.iter().map(|t| t.1.as_str()).collect();
        assert_eq!(ids, ["rings-and-moons", "gravitational-domain-and-influence", "planetary-rings", "observation-and-exploration-history", "pre-telescopic-research"]);
        assert_eq!(toc[2].0, 3);
    }

    #[test]
    fn heading_match_ignores_apostrophes() {
        let md = wiki_markdown("Lead.\n\nJupiters moons The moons.", &secs(&[(2, "Jupiters moons")]));
        assert!(md.contains("## Jupiters moons\n\nThe moons."), "{md}");
        let md = wiki_markdown("Lead.\n\nJupiter's moons\n\nThe moons.", &secs(&[(2, "Jupiters moons")]));
        assert!(md.contains("## Jupiters moons"), "{md}");
    }

    #[test]
    fn figures_placed_by_section_and_paragraph() {
        let md = "Lead one.\n\nLead two.\n\n## History\n\nP0.\n\nP1.\n\n- a list\n\nP2.\n\n## End\n\nE0.\n";
        let f = |s: &str, p: u32, h: &str| Fig { section: s.into(), para: p, html: h.into() };
        let figs = vec![f("", 1, "<i>L</i>"), f("history", 2, "<i>H2</i>"), f("history", 9, "<i>H9</i>"), f("nowhere", 0, "<i>X</i>"), f("end", 0, "<i>E</i>")];
        let (html, _, unplaced) = render_body_figs(md, &[], &figs);
        let at = |s: &str| html.find(s).unwrap();
        assert!(at("Lead one") < at("<i>L</i>") && at("<i>L</i>") < at("Lead two"));
        assert!(at("P1.") < at("<i>H2</i>") && at("<i>H2</i>") < at("P2."), "{html}");
        // out of range: end of its section, before the next heading
        assert!(at("P2.") < at("<i>H9</i>") && at("<i>H9</i>") < at("id=\"end\""));
        assert!(at("id=\"end\"") < at("<i>E</i>") && at("<i>E</i>") < at("E0."));
        assert_eq!(unplaced, vec![3]);
    }

    #[test]
    fn toc_ids_unique() {
        let (_, toc) = render_body("intro\n\n## A\n\ntext\n\n## A\n", &[]);
        assert_eq!(toc[0].1, "a");
        assert_eq!(toc[1].1, "a-2");
    }

    #[test]
    fn level_cookie() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, "a=b; lvl=intro; c=d".parse().unwrap());
        assert_eq!(preferred_level(&h), Some(Level::Intro));
        h.insert(header::COOKIE, "lvl=nonsense".parse().unwrap());
        assert_eq!(preferred_level(&h), None);
        assert_eq!(preferred_level(&HeaderMap::new()), None);
    }

    #[test]
    fn pages_carry_preview_tags() {
        let Html(p) = page("Oak — lore", 10, "", false, "<main></main>");
        assert!(p.contains(r#"<meta property="og:title" content="Oak">"#));
        assert!(p.contains("/og.png?v=") && p.contains(r#"content="summary_large_image""#));
        let s = Social { title: "A & B", desc: "x \"y\"", image: "/og/a-b.png".into(), path: Some("/article/a-b".into()) };
        let t = social_tags(&s);
        assert!(t.contains(r#"og:title" content="A &amp; B""#) && t.contains("/og/a-b.png?v="));
        assert!(t.contains(r#"og:type" content="article""#) && t.contains("/article/a-b\">"));
    }

    #[test]
    fn open_source_page_lists_installed_sources() {
        let src = [lore_query::cite::SourceInfo { source: "wikipedia".into(), articles: 222_195, license: "CC-BY-SA-4.0".into() }];
        let m = render_open_source(&src);
        assert!(m.contains("<td>Wikipedia</td><td>222.2k</td><td>CC-BY-SA-4.0</td>"), "{m}");
        assert!(m.contains(REPO_URL) && m.contains(PACKS_URL));
        assert!(!render_open_source(&[]).contains("<table>"));
    }

    #[test]
    fn sensitive_images_are_veiled() {
        assert!(sensitive(["Human penis"]) && sensitive(["File:Nude_study.jpg"]) && sensitive(["Breasts"]));
        assert!(!sensitive(["Sussex", "Essex cathedral", "Analysis", "Scunthorpe", "Al Gore", "Naked mole rat"]));
        let img = |file: &str, caption: &str| ArticleImage { file: file.into(), caption: caption.into(), section: String::new(), para: 0, kind: "thumb".into() };
        assert!(image_figure(&img("Nude study.jpg", ""), false, false).contains(r#"<figure class="fig nsfw" tabindex="0""#));
        assert!(image_figure(&img("Oak.jpg", "An oak"), true, false).contains(r#"<figure class="gal-item"><img"#));
        assert!(image_figure(&img("Oak.jpg", "An oak"), true, true).contains(r#"class="gal-item nsfw""#));
        assert!(lead_image("Oak.jpg", "", true).contains(r#"class="lead-img nsfw""#));
        assert!(!lead_image("Oak.jpg", "", false).contains("nsfw"));
    }

    #[test]
    fn agents_page_names_this_server() {
        let m = render_agents("https://lore.example/", false);
        assert!(m.contains("claude mcp add --transport http lore https://lore.example/mcp"), "{m}");
        assert!(m.contains("by keyword.") && !m.contains("{base}") && !m.contains("{search_note}"));
        assert!(m.contains("/api/article/{slug}"));
        assert!(render_agents("http://x", true).contains("by meaning"));
    }

    #[test]
    fn header_is_shared() {
        let Html(p) = page("t", 10, "q<", false, "<main></main>");
        assert!(p.contains(r#"id="q" name="q" value="q&lt;""#));
        assert!(p.contains("/static/style.css?v="));
        assert!(p.contains(r#"href="/open-source""#));
        assert!(!p.contains("autofocus"));
        assert!(page("t", 10, "", true, "").0.contains("autofocus"));
    }

    fn l(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(a, d)| (a.to_string(), d.to_string())).collect()
    }

    #[test]
    fn smart_quotes_after_links() {
        let (h, _) = render_body(
            "He said \"O'Brien's heat\" -- in the '90s... `don't \"x\"` and ''La F\u{e8}re''.\n\n    let s = \"q\";\n",
            &[("O'Brien".into(), "obrien".into())],
        );
        assert!(h.contains("He said \u{201c}<a class=\"wl\" href=\"/article/obrien\">O\u{2019}Brien</a>\u{2019}s heat\u{201d} \u{2013} in the \u{2019}90s\u{2026}"), "{h}");
        assert!(h.contains("<code>don't \"x\"</code>"), "{h}");
        assert!(h.contains("and La F\u{e8}re."), "{h}");
        assert!(h.contains("let s = \"q\";"), "{h}");
    }

    #[test]
    fn links_first_occurrence_per_target() {
        let (h, _) = render_body("Heat and heat. Heat again; also Temperature.", &l(&[("Heat", "heat"), ("heat", "heat"), ("Temperature", "temperature")]));
        assert_eq!(h.matches(r#"href="/article/heat""#).count(), 1);
        assert!(h.contains(r#"<a class="wl" href="/article/heat">Heat</a> and heat"#));
        assert!(h.contains(r#"<a class="wl" href="/article/temperature">Temperature</a>"#));
    }

    #[test]
    fn links_longest_anchor_and_whole_words() {
        let (h, _) = render_body("Astrophysics differs from second law of thermodynamics and physics.", &l(&[("physics", "physics"), ("thermodynamics", "thermodynamics"), ("second law of thermodynamics", "2nd")]));
        assert!(h.contains(r#"<a class="wl" href="/article/2nd">second law of thermodynamics</a>"#));
        assert!(!h.contains(r#"href="/article/thermodynamics""#));
        // not inside "Astrophysics"
        assert!(h.contains(r#"Astrophysics differs"#));
        assert!(h.contains(r#"and <a class="wl" href="/article/physics">physics</a>"#));
    }

    #[test]
    fn links_skip_headings_links_code_and_escape() {
        let md = "intro\n\n## Heat\n\nSee [Heat](x) and `Heat` then AT&T <b> and Heat.\n\n```\nHeat\n```\n";
        let (h, _) = render_body(md, &l(&[("Heat", "heat"), ("AT&T", "at-t"), ("<b>", "b")]));
        assert!(h.contains(r#"<h2 id="heat">Heat</h2>"#));
        assert_eq!(h.matches(r#"href="/article/heat""#).count(), 1);
        assert!(h.contains(r#"and <a class="wl" href="/article/heat">Heat</a>."#));
        assert!(h.contains(r#"<a class="wl" href="/article/at-t">AT&amp;T</a>"#));
        assert!(!h.contains("<b>"));
        assert!(h.contains("<code>Heat</code>"));
    }

    #[test]
    fn no_links_without_list() {
        let (h, _) = render_body("Heat flows.", &[]);
        assert!(!h.contains("class=\"wl\""));
    }

    #[test]
    fn file_paths_encode() {
        assert_eq!(file_path_encode("Ice cube (1).jpg"), "Ice_cube_(1).jpg");
        assert_eq!(file_path_encode("A+B é.png"), "A%2BB_%C3%A9.png");
        assert_eq!(domain_of("https://www.example.org/a?b"), "example.org");
    }

    #[test]
    fn raw_html_escaped() {
        let (h, _) = render_body("<script>x</script>", &[]);
        assert!(!h.contains("<script>"));
    }
}
