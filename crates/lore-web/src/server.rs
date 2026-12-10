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
use lore_query::{atlas::Atlas, clean_title, slugify, ArticleView, Level, Lore};
use serde::{Deserialize, Serialize};
use tower_http::{compression::CompressionLayer, trace::TraceLayer};

const CSS: &str = include_str!("../assets/style.css");
const JS: &str = include_str!("../assets/app.js");
const FAVICON: &str = include_str!("../assets/favicon.svg");

/// IBM Plex (SIL OFL 1.1), latin subset, self-hosted so the reader makes no outside requests.
const FONTS: &[(&str, &[u8])] = &[
    ("plex-sans-400.woff2", include_bytes!("../assets/fonts/plex-sans-400.woff2")),
    ("plex-sans-600.woff2", include_bytes!("../assets/fonts/plex-sans-600.woff2")),
    ("plex-mono-400.woff2", include_bytes!("../assets/fonts/plex-mono-400.woff2")),
    ("plex-mono-500.woff2", include_bytes!("../assets/fonts/plex-mono-500.woff2")),
    ("plex-serif-400.woff2", include_bytes!("../assets/fonts/plex-serif-400.woff2")),
    ("plex-serif-400i.woff2", include_bytes!("../assets/fonts/plex-serif-400i.woff2")),
    ("plex-serif-600.woff2", include_bytes!("../assets/fonts/plex-serif-600.woff2")),
    ("plex-serif-ext-400.woff2", include_bytes!("../assets/fonts/plex-serif-ext-400.woff2")),
    ("plex-serif-ext-400i.woff2", include_bytes!("../assets/fonts/plex-serif-ext-400i.woff2")),
    ("plex-serif-ext-600.woff2", include_bytes!("../assets/fonts/plex-serif-ext-600.woff2")),
    ("plex-serif-viet-400.woff2", include_bytes!("../assets/fonts/plex-serif-viet-400.woff2")),
];
const FONTS_LICENSE: &str = include_str!("../assets/fonts/OFL.txt");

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
    lore: Lore,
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

/// Results per search page.
const PER_PAGE: usize = 30;

/// One page of a hybrid search: hits, the size of the whole (deep) list, semantic on.
fn hybrid_search(s: &AppState, q: &str, offset: usize, limit: usize) -> Result<(Vec<Hit>, usize, bool)> {
    let r = s.search_page(q, offset, limit)?;
    Ok((r.hits.into_iter().map(Hit::from_query).collect(), r.total, r.semantic))
}

/// Start the reader on the given port, backed by the DB at `db_path` (opened read-only).
pub async fn serve(db_path: String, port: u16) -> Result<()> {
    let (lore, home, atlas) = tokio::task::spawn_blocking(move || -> Result<_> {
        let lore = Lore::open(&db_path)?;
        let home = lore.with_db(crate::home::HomeIndex::load)?;
        Ok((lore, home, Atlas::from_env()))
    })
    .await??;
    let state = Arc::new(AppState { lore, home, atlas, today_at: Default::default(), placing: Default::default() });
    tracing::info!(
        parents = state.levels.children.len(),
        total = state.total,
        "loaded level index"
    );
    tracing::info!(enabled = state.semantic_enabled(), "semantic search");
    place_today_soon(&state);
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
        .route("/api/atlas", get(atlas_handler))
        .route("/api/atlas/points", get(atlas_points_handler))
        .route("/api/atlas/titles", get(atlas_titles_handler))
        .route("/api/atlas/locate", get(atlas_locate_handler))
        .route("/api/atlas/peek", get(atlas_peek_handler))
        .route("/api/atlas/near", get(atlas_near_handler))
        .route("/atlas/open", get(atlas_open_handler))
        .route("/healthz", get(|| async { "ok" }))
        .route("/static/style.css", get(|| async { asset(CSS, "text/css; charset=utf-8") }))
        .route("/static/app.js", get(|| async { asset(JS, "text/javascript; charset=utf-8") }))
        .route("/favicon.svg", get(|| async { asset(FAVICON, "image/svg+xml") }))
        .route("/static/fonts/{name}", get(font_handler))
        .layer(CompressionLayer::new())
        .layer(TraceLayer::new_for_http())
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}")).await?;
    tracing::info!("lore-web listening on http://0.0.0.0:{port}");
    axum::serve(listener, app).await?;
    Ok(())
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

/// The page shell. The header is the same on every page: wordmark, search, random, theme.
/// `home` puts the cursor in the search box.
fn page(title: &str, total: u64, q: &str, home: bool, main: &str) -> Html<String> {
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
<script>try{{var t=localStorage.getItem("theme");if(t)document.documentElement.dataset.theme=t}}catch(e){{}}</script>
<link rel="icon" href="/favicon.svg" type="image/svg+xml">
<link rel="preload" href="/static/fonts/plex-sans-600.woff2" as="font" type="font/woff2" crossorigin>
<link rel="stylesheet" href="/static/style.css?v={v}">
<script src="/static/app.js?v={v}" defer></script>
</head>
<body>
<header class="top"><div class="top-in">
<a class="wm" href="/" aria-label="lore, home"><span class="gl" aria-hidden="true"><b></b><b></b><b></b></span><span>lore<i>.</i></span></a>
<form class="search" action="/search" role="search"><span class="slash" aria-hidden="true">/</span><input id="q" name="q" value="{q}" placeholder="{placeholder}" aria-label="Search" autocomplete="off" spellcheck="false"{autofocus}><ol class="suggest" id="suggest" hidden></ol></form>
<span class="spacer"></span>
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
    let Some(id) = rowid_of(s, base)? else { return Ok(String::new()) };
    let Some(me) = atlas.position(id) else { return Ok(String::new()) };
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
    let data = json_blob(&serde_json::json!({ "self": dot(me, title, base, id), "near": near, "links": links }));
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

fn render_article(v: &ArticleView, total: u64, map: &str) -> Html<String> {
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
    let license = lore_core::default_license(&source);
    if !license.is_empty() {
        prov.push(esc(license));
    }
    prov.extend(a.domains.iter().take(2).map(|d| esc(d)));
    let prov = prov.join(" · ");

    let md = if source.as_str() == "wikipedia" && v.current == Level::Original {
        promote_bare_headings(&a.body)
    } else {
        a.body.clone()
    };
    let (body_html, toc) = render_body(&md);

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
        format!(r#"<nav class="rail" aria-label="On this page"><ol>{items}</ol></nav>"#)
    } else {
        String::new()
    };

    let see_also = if v.related.items.is_empty() {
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
<div class="prose">{body_html}</div>
{see_also}
{map}
</article>
{rail}
</main>"#,
        norail = if rail.is_empty() { " no-rail" } else { "" },
        title = esc(&v.display_title),
    );
    page(&format!("{} — lore", v.display_title), total, "", false, &main)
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
}

/// `levels[i]` is how many reading levels hit `i` has (0 when it has only the original).
#[allow(clippy::too_many_arguments)]
fn render_results(
    q: &str,
    hits: &[Hit],
    levels: &[usize],
    pos: &[Option<[f32; 3]>],
    near: &[[f32; 3]],
    built: Option<u64>,
    total: u64,
    ms: u128,
    semantic: bool,
    paging: Paging,
) -> Html<String> {
    let mode = if semantic { "keyword + semantic" } else { "keyword" };
    let secs = format!("{:.1} s", ms as f64 / 1000.0);
    let main = if hits.is_empty() {
        format!(
            r#"<main class="page results"><div class="col">
<h1 class="display">Nothing for “{q}”</h1>
<p class="lede">No title or text matched. Try fewer or different words, or open a <a class="ulink" href="/random">random article</a>.</p>
</div></main>"#,
            q = esc(q)
        )
    } else {
        let body: String = hits
            .iter()
            .zip(levels)
            .zip(pos)
            .map(|((h, n), p)| {
                let mut meta = format!(r#"<span class="chip">{}</span>"#, esc(&source_label(&h.source).to_lowercase()));
                if *n > 1 {
                    meta.push_str(&format!("<span>{n} levels</span>"));
                }
                for d in h.domains.iter().take(2) {
                    meta.push_str(&format!("<span>{}</span>", esc(d)));
                }
                let at = p.map_or(String::new(), |[x, y, z]| format!(r#" data-pos="{x:.4},{y:.4},{z:.4}""#));
                format!(
                    r#"<li class="hit"{at}><a href="/article/{slug}"><span class="hit-title">{title}</span><span class="hit-snip">{snip}</span><span class="hit-meta">{meta}</span></a></li>"#,
                    slug = esc(&h.slug),
                    title = esc(clean_title(&h.title)),
                    snip = h.snippet,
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
                r#"<p class="more"><a class="more-link ulink" href="/search?q={qe}&amp;page={next}" data-page="{next}" rel="next">more results</a></p>"#,
                qe = url_encode(q),
                next = paging.page + 1,
            )
        } else {
            String::new()
        };
        format!(
            r#"<main class="page results"><div class="col">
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
    match main {
        Ok(main) => page("lore", total, "", true, &main).into_response(),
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
        let Ok(ids) = s.nearest_by_meaning(&q, 40) else { return Ok(None) };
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
    let t = std::time::Instant::now();
    let res = blocking(&state, move |s| {
        let (hits, found, sem) = hybrid_search(s, &qq, (page_no - 1) * PER_PAGE, PER_PAGE)?;
        let ms = t.elapsed().as_millis();
        // where each hit sits on the map, when it has been placed
        let Some(atlas) = &s.atlas else {
            let n = hits.len();
            return Ok((hits, found, sem, vec![None; n], vec![], ms));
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
        Ok((hits, found, sem, pos, near, ms))
    })
    .await;
    match res {
        Ok((hits, found, sem, pos, near, ms)) => {
            let levels: Vec<usize> = hits
                .iter()
                .map(|h| state.levels.versions(state.levels.base(&h.slug)).len())
                .collect();
            let built = state.atlas.as_ref().map(|a| a.built_at);
            let paging = Paging { page: page_no, found };
            render_results(&q, &hits, &levels, &pos, &near, built, total, ms, sem, paging).into_response()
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
    match blocking(&state, move |s| hybrid_search(s, &q, offset, limit)).await {
        Ok((hits, _, _)) if !paged => Json(hits).into_response(),
        Ok((hits, total, semantic)) => {
            let has_more = offset + hits.len() < total;
            Json(serde_json::json!({ "hits": hits, "total": total, "offset": offset, "has_more": has_more, "semantic": semantic }))
                .into_response()
        }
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
        Ok(Some((v, map)))
    })
    .await;
    match res {
        // the page depends on the level cookie, so caches must not share it across readers
        Ok(Some((v, map))) => ([(header::VARY, "Cookie")], render_article(&v, total, &map)).into_response(),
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
    fn level_cookie() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, "a=b; lvl=intro; c=d".parse().unwrap());
        assert_eq!(preferred_level(&h), Some(Level::Intro));
        h.insert(header::COOKIE, "lvl=nonsense".parse().unwrap());
        assert_eq!(preferred_level(&h), None);
        assert_eq!(preferred_level(&HeaderMap::new()), None);
    }

    #[test]
    fn header_is_shared() {
        let Html(p) = page("t", 10, "q<", false, "<main></main>");
        assert!(p.contains(r#"id="q" name="q" value="q&lt;""#));
        assert!(p.contains("/static/style.css?v="));
        assert!(!p.contains("autofocus"));
        assert!(page("t", 10, "", true, "").0.contains("autofocus"));
    }

    #[test]
    fn raw_html_escaped() {
        let (h, _) = render_body("<script>x</script>");
        assert!(!h.contains("<script>"));
    }
}
