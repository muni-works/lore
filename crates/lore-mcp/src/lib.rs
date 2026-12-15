//! lore's MCP server: the corpus as tools for agents.
//!
//! Tools: `search`, `get_article`, `related`, `random`, `facts`, `sources`.
//! Output is plain text, bounded, and citable: every article carries its
//! canonical url, license and QID, and article text is tagged with passage ids
//! (`[history.p2]`) whose char offsets `/api/article/{slug}` also serves.
//!
//! Transports: stdio ([`serve_stdio`], `lore mcp`) and streamable HTTP
//! ([`router`], mounted by `lore serve` at `/mcp`). Logs go to stderr.

use std::sync::Arc;

use anyhow::Result;
use lore_query::{
    cite::{article_url, slice_chars, Cited},
    clean_title, Level, Lore,
};
use rmcp::{
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{Implementation, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router, ServerHandler, ServiceExt,
};
use schemars::JsonSchema;
use serde::Deserialize;
use tokio::sync::OnceCell;

// ------------------------------------------------------------------
// Bounds
// ------------------------------------------------------------------

const SEARCH_DEFAULT: usize = 8;
const SEARCH_MAX: usize = 25;
const SNIPPET_DEFAULT: usize = 240;
const SNIPPET_MAX: usize = 1000;
const ARTICLE_DEFAULT: usize = 4000;
/// Hard cap on article text in one call; page with `offset` for more.
const ARTICLE_MAX: usize = 20_000;
const OUTLINE_SHOWN: usize = 60;
const RANDOM_DEFAULT: usize = 1500;
const FACTS_DEFAULT: usize = 40;
const FACTS_MAX: usize = 200;
const VALUES_SHOWN: usize = 8;
const REFS_SHOWN: usize = 8;
const LINKS_SHOWN: usize = 40;
const BACKLINKS_SHOWN: usize = 10;
const RELATED_DEFAULT: usize = 15;

// ------------------------------------------------------------------
// Formatting (pure, tested)
// ------------------------------------------------------------------

/// Cut to at most `max` chars on a char boundary, preferring a word break.
fn cap(s: &str, max: usize) -> (String, bool) {
    if s.chars().count() <= max {
        return (s.to_string(), false);
    }
    let end = s.char_indices().nth(max).map(|(i, _)| i).unwrap_or(s.len());
    let cut = &s[..end];
    let cut = match cut.rfind(char::is_whitespace) {
        Some(i) if i > end * 3 / 4 => &cut[..i],
        _ => cut,
    };
    (format!("{}…", cut.trim_end()), true)
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn fmt_hits(q: &str, hits: &[lore_query::Hit], semantic: bool, max_chars: usize) -> String {
    if hits.is_empty() {
        return format!("No results for \"{q}\".");
    }
    let mode = if semantic { "keyword + semantic" } else { "keyword" };
    let mut out = format!("{} results for \"{q}\" ({mode}):\n", hits.len());
    for (i, h) in hits.iter().enumerate() {
        let (snip, _) = cap(&one_line(&h.plain_snippet()), max_chars);
        out.push_str(&format!(
            "\n{}. {} [{}]\n   slug: {} · {}\n   {}\n",
            i + 1,
            clean_title(&h.title),
            h.source,
            h.slug,
            article_url(&h.slug),
            snip
        ));
    }
    out
}

fn fmt_passage_hits(q: &str, res: &[lore_query::cite::PassageResult], semantic: bool, max_chars: usize) -> String {
    if res.is_empty() {
        return format!("No results for \"{q}\".");
    }
    let mode = if semantic { "keyword + semantic" } else { "keyword" };
    let mut out = format!("{} articles for \"{q}\" ({mode}), best passages:\n", res.len());
    for (i, r) in res.iter().enumerate() {
        out.push_str(&format!(
            "\n{}. {} [{}] · slug: {} · {} · {}{}\n",
            i + 1,
            clean_title(&r.title),
            r.source,
            r.slug,
            r.url,
            r.license,
            r.qid.as_deref().map(|q| format!(" · {q}")).unwrap_or_default(),
        ));
        for p in &r.passages {
            let (t, _) = cap(&one_line(&p.text), max_chars);
            out.push_str(&format!("   [{}] (chars {}–{}) {}\n", p.id, p.start, p.end, t));
        }
    }
    out
}

/// Header of a cited article: where it lives, what it may be used under.
fn fmt_header(c: &Cited) -> String {
    let mut out = format!("# {}\nslug: {} · source: {} · level: {}\n", c.title, c.slug, c.source, c.level);
    out.push_str(&format!("url: {}\n", c.url));
    if let Some(u) = &c.source_url {
        out.push_str(&format!("source_url: {u}\n"));
    }
    out.push_str(&format!("license: {}", c.license));
    if let Some(q) = &c.qid {
        out.push_str(&format!(" · wikidata: {q}"));
    }
    out.push_str(&format!(" · rev: {} · {} chars\n", c.rev, c.chars));
    if !c.article.domains.is_empty() {
        out.push_str(&format!("domains: {}\n", c.article.domains.join(", ")));
    }
    if c.levels.len() > 1 {
        let lv: Vec<&str> = c.levels.iter().map(|(l, _)| l.as_str()).collect();
        out.push_str(&format!("levels: {}\n", lv.join(", ")));
    }
    out
}

/// Section list with ids and sizes, so an agent can ask for just one.
fn fmt_outline(c: &Cited) -> String {
    if c.sections.len() < 2 {
        return String::new();
    }
    let mut out = String::from("sections:");
    for s in c.sections.iter().take(OUTLINE_SHOWN) {
        let indent = "  ".repeat(s.level.saturating_sub(1) as usize);
        out.push_str(&format!("\n{indent}{} ({} chars)", s.id, s.end - s.start));
    }
    if c.sections.len() > OUTLINE_SHOWN {
        out.push_str(&format!("\n(+{} more)", c.sections.len() - OUTLINE_SHOWN));
    }
    out.push('\n');
    out
}

/// Text of `[a, b)` with a passage id tag at the start of each passage, and
/// section headings where sections begin.
fn fmt_window(c: &Cited, a: usize, b: usize) -> String {
    let body = c.body();
    let mut out = String::new();
    for s in &c.sections {
        if s.end <= a || s.start >= b {
            continue;
        }
        if s.start >= a {
            if let Some(t) = &s.title {
                out.push_str(&format!("\n{} {t}\n", "#".repeat(s.level as usize)));
            }
        }
        for p in &s.passages {
            if p.end <= a || p.start >= b {
                continue;
            }
            let (x, y) = (p.start.max(a), p.end.min(b));
            let cont = if x > p.start { " …" } else { "" };
            out.push_str(&format!("\n[{}]{cont} {}\n", p.id, slice_chars(body, x, y)));
        }
    }
    out
}

fn fmt_facts(f: &lore_query::facts::Facts, max: usize) -> String {
    let mut out = format!("Wikidata {} (https://www.wikidata.org/wiki/{})", f.qid, f.qid);
    if let Some(l) = &f.label {
        out.push_str(&format!(" · {l}"));
    }
    out.push('\n');
    if let Some(d) = &f.description {
        out.push_str(&format!("{d}\n"));
    }
    if !f.aliases.is_empty() {
        out.push_str(&format!("aliases: {}\n", f.aliases.iter().take(10).cloned().collect::<Vec<_>>().join(", ")));
    }
    out.push_str("license: CC0-1.0\n\n");
    for fact in f.facts.iter().take(max) {
        let vals: Vec<String> = fact
            .values
            .iter()
            .take(VALUES_SHOWN)
            .map(|v| match &v.slug {
                Some(s) => format!("{} (slug: {s})", v.text),
                None => v.text.clone(),
            })
            .collect();
        let more = fact.values.len().saturating_sub(VALUES_SHOWN);
        let more = if more > 0 { format!(" (+{more})") } else { String::new() };
        out.push_str(&format!("{} [{}]: {}{more}\n", fact.property, fact.pid, vals.join("; ")));
    }
    if f.facts.len() > max {
        out.push_str(&format!("(+{} more properties; raise max_facts)\n", f.facts.len() - max));
    }
    out
}

fn fmt_sources(s: &[lore_query::cite::SourceInfo], semantic: bool) -> String {
    let total: u64 = s.iter().map(|x| x.articles).sum();
    let mut out = format!(
        "{total} articles installed · semantic search {}\n\nsource · articles · default license\n",
        if semantic { "on" } else { "off (keyword only)" }
    );
    for x in s {
        out.push_str(&format!("{} · {} · {}\n", x.source, x.articles, x.license));
    }
    out
}

fn fmt_related(slug: &str, r: &lore_query::Related, limit: usize) -> String {
    if r.items.is_empty() {
        return format!("Nothing related to {slug}.");
    }
    let mut out = format!("Related to {slug}:\n");
    for (s, t) in r.items.iter().take(limit) {
        let t = if t.is_empty() { s.as_str() } else { clean_title(t) };
        out.push_str(&format!("- {t} · slug: {s}\n"));
    }
    let more = r.total.saturating_sub(r.items.len().min(limit));
    if more > 0 {
        out.push_str(&format!("(+{more} more linked)\n"));
    }
    out
}

/// Wikilinks out of and into an article, appended to `related`.
fn fmt_wikilinks(out_links: &[(String, String)], back: &[(String, String)], back_total: usize) -> String {
    let mut out = String::new();
    if !out_links.is_empty() {
        let mut seen = std::collections::HashSet::new();
        let dsts: Vec<&str> = out_links
            .iter()
            .map(|(_, d)| d.as_str())
            .filter(|d| seen.insert(*d))
            .collect();
        let shown = dsts.len().min(LINKS_SHOWN);
        out.push_str(&format!("\nLinks from this article ({}): {}", dsts.len(), dsts[..shown].join(", ")));
        if dsts.len() > shown {
            out.push_str(", …");
        }
        out.push('\n');
    }
    if !back.is_empty() {
        out.push_str(&format!("\nLinked from ({back_total}):\n"));
        for (s, t) in back {
            let t = if t.is_empty() { s.as_str() } else { clean_title(t) };
            out.push_str(&format!("- {t} · slug: {s}\n"));
        }
        let more = back_total.saturating_sub(back.len());
        if more > 0 {
            out.push_str(&format!("(+{more} more)\n"));
        }
    }
    out
}

/// The article's own references, appended to `get_article` on the first page.
fn fmt_refs(refs: &[lore_query::Citation]) -> String {
    if refs.is_empty() {
        return String::new();
    }
    let mut out = format!("\nReferences ({}):\n", refs.len());
    for r in refs.iter().take(REFS_SHOWN) {
        let (t, _) = cap(&one_line(&r.text), 200);
        match &r.url {
            Some(u) => out.push_str(&format!("- {t} <{u}>\n")),
            None => out.push_str(&format!("- {t}\n")),
        }
    }
    if refs.len() > REFS_SHOWN {
        out.push_str(&format!("(+{} more)\n", refs.len() - REFS_SHOWN));
    }
    out
}

fn parse_level(s: Option<&str>) -> Result<Option<Level>, String> {
    match s.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => Level::parse(s)
            .map(Some)
            .ok_or_else(|| format!("unknown level {s:?}; use original, core, intro, intermediate or expert")),
    }
}

/// Render `get_article`: header, outline (whole-article reads only), the
/// selected window with passage tags, and a paging hint.
fn render_article(
    c: &Cited,
    section: Option<&str>,
    offset: usize,
    max: usize,
    refs: &[lore_query::Citation],
) -> Result<String, String> {
    let (start, end, what) = match section.map(str::trim).filter(|s| !s.is_empty()) {
        None => (0, c.chars, None),
        Some(id) => {
            let (s, p) = c.find(id).ok_or_else(|| {
                let ids: Vec<&str> = c.sections.iter().map(|s| s.id.as_str()).collect();
                format!("no section {id:?} in {}; sections: {}", c.slug, ids.join(", "))
            })?;
            match p {
                Some(p) => (p.start, p.end, Some(p.id.clone())),
                None => (s.start, s.end, Some(s.id.clone())),
            }
        }
    };
    let a = (start + offset).min(end);
    let b = (a + max).min(end);
    let mut out = fmt_header(c);
    if what.is_none() && offset == 0 {
        out.push_str(&fmt_outline(c));
    }
    match &what {
        Some(id) => out.push_str(&format!("\nshowing {id}: chars {a}–{b}\n")),
        None => out.push_str(&format!("\nshowing chars {a}–{b} of {}\n", c.chars)),
    }
    out.push_str(&fmt_window(c, a, b));
    if b < end {
        out.push_str(&format!(
            "\n[truncated: {} more chars; call again with offset={}{}]\n",
            end - b,
            b - start,
            what.as_deref().map(|s| format!(" section={s}")).unwrap_or_default()
        ));
    }
    if what.is_none() && offset == 0 {
        out.push_str(&fmt_refs(refs));
    }
    Ok(out)
}

// ------------------------------------------------------------------
// Server
// ------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct SearchArgs {
    /// What to look for: keywords or a natural-language question.
    pub query: String,
    /// Max results (default 8, max 25).
    pub limit: Option<usize>,
    /// Only this source, e.g. "wikipedia", "arxiv", "oeis", "patent" (see the sources tool).
    pub source: Option<String>,
    /// Return the best matching passages of each hit (ids + char offsets) instead of snippets.
    pub passages: Option<bool>,
    /// Max chars per snippet or passage (default 240, max 1000).
    pub max_chars: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
pub struct ArticleArgs {
    /// Article slug, from search results (e.g. "entropy").
    pub slug: String,
    /// Reading level: original, core, intro, intermediate or expert. Omit for the slug as given.
    pub level: Option<String>,
    /// Only this section or passage id, from the article's outline (e.g. "history" or "history.p2").
    pub section: Option<String>,
    /// Char offset into the selected text, to page past a truncation.
    pub offset: Option<usize>,
    /// Max chars of text to return (default 4000, max 20000).
    pub max_chars: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
pub struct RelatedArgs {
    /// Article slug.
    pub slug: String,
    /// Max related articles (default 15, max 50).
    pub limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
pub struct FactsArgs {
    /// Article slug (Wikipedia articles have Wikidata facts).
    pub slug: String,
    /// Max properties to list (default 40, max 200).
    pub max_facts: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
pub struct RandomArgs {
    /// Max chars of text to return (default 1500, max 20000).
    pub max_chars: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
pub struct NoArgs {}

#[derive(Clone)]
pub struct LoreMcp {
    lore: Arc<OnceCell<Arc<Lore>>>,
    db: Arc<String>,
    tool_router: ToolRouter<Self>,
}

type ToolResult = Result<String, String>;

impl LoreMcp {
    /// A server that opens `db` (read-only) on first use.
    pub fn new(db: String) -> Self {
        Self { lore: Arc::new(OnceCell::new()), db: Arc::new(db), tool_router: Self::tool_router() }
    }

    /// A server over an already open corpus (shared with the web reader).
    pub fn with_lore(lore: Arc<Lore>) -> Self {
        Self {
            lore: Arc::new(OnceCell::new_with(Some(lore))),
            db: Arc::new(String::new()),
            tool_router: Self::tool_router(),
        }
    }

    pub async fn lore(&self) -> Result<Arc<Lore>, String> {
        let db = self.db.clone();
        self.lore
            .get_or_try_init(|| async move {
                tokio::task::spawn_blocking(move || Lore::open(&db).map(Arc::new))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| format!("{e:#}"))
            })
            .await
            .cloned()
    }

    /// Run blocking query work off the async runtime.
    async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Lore) -> anyhow::Result<T> + Send + 'static,
    ) -> Result<T, String> {
        let lore = self.lore().await?;
        tokio::task::spawn_blocking(move || f(&lore))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("{e:#}"))
    }
}

#[tool_router]
impl LoreMcp {
    /// Search the corpus (Wikipedia, arXiv, patents, OEIS, papers, textbooks…;
    /// call sources for what is installed) with hybrid keyword + semantic
    /// search. Returns title, slug, source, url and a snippet per hit; with
    /// passages=true, the best passages with citable ids instead. Read a hit
    /// with get_article.
    #[tool]
    async fn search(&self, Parameters(a): Parameters<SearchArgs>) -> ToolResult {
        let limit = a.limit.unwrap_or(SEARCH_DEFAULT).clamp(1, SEARCH_MAX);
        let max = a.max_chars.unwrap_or(SNIPPET_DEFAULT).clamp(40, SNIPPET_MAX);
        let q = a.query.trim().to_string();
        if q.is_empty() {
            return Err("query is empty".into());
        }
        let source = a.source.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
        let q2 = q.clone();
        if a.passages.unwrap_or(false) {
            let (res, sem) = self
                .run(move |l| l.passage_search(&q2, source.as_deref(), limit.min(10), 2))
                .await?;
            return Ok(fmt_passage_hits(&q, &res, sem, max));
        }
        let r = self
            .run(move |l| match source {
                Some(s) => l.search_source(&q2, &s, limit),
                None => l.search(&q2, limit),
            })
            .await?;
        Ok(fmt_hits(&q, &r.hits, r.semantic, max))
    }

    /// Read an article by slug, with its url, license and Wikidata QID for
    /// citing. Text is tagged with passage ids like [history.p2]; the first
    /// call lists section ids, so you can fetch just one section (section=)
    /// instead of the whole body. Optional reading level (intro, core,
    /// intermediate, expert). Capped at max_chars; page with offset.
    #[tool]
    async fn get_article(&self, Parameters(a): Parameters<ArticleArgs>) -> ToolResult {
        let level = parse_level(a.level.as_deref())?;
        let max = a.max_chars.unwrap_or(ARTICLE_DEFAULT).clamp(100, ARTICLE_MAX);
        let slug = a.slug.trim().to_string();
        let s2 = slug.clone();
        let first_page = a.section.is_none() && a.offset.unwrap_or(0) == 0;
        let got = self
            .run(move |l| {
                let c = l.cited(&s2, level)?;
                let refs = match &c {
                    Some(c) if first_page => l.refs(&c.base).unwrap_or_default(),
                    _ => vec![],
                };
                // a redirect title or plural: say where the article is
                let canon = if c.is_none() && level.is_none() { l.canonical_slug(&s2)? } else { None };
                Ok((c, refs, canon))
            })
            .await?;
        match got {
            (Some(c), refs, _) => render_article(&c, a.section.as_deref(), a.offset.unwrap_or(0), max, &refs),
            (None, _, Some(to)) => Err(format!("no article {slug}; did you mean slug \"{to}\"?")),
            (None, _, None) if level.is_some() => Err(format!(
                "no {} version of {slug} (or no such article)",
                level.map(|l| l.label().to_lowercase()).unwrap_or_default()
            )),
            (None, _, None) => Err(format!("no article with slug {slug}; try search")),
        }
    }

    /// Wikidata facts for an article (dates, places, people, quantities…) as
    /// property: value lines, with lore slugs for linked items. Wikipedia
    /// articles only.
    #[tool]
    async fn facts(&self, Parameters(a): Parameters<FactsArgs>) -> ToolResult {
        let max = a.max_facts.unwrap_or(FACTS_DEFAULT).clamp(1, FACTS_MAX);
        let slug = a.slug.trim().to_string();
        let s2 = slug.clone();
        let f = self.run(move |l| Ok(l.facts(l.levels.base(&s2)))).await?;
        f.map(|f| fmt_facts(&f, max)).ok_or_else(|| format!("no Wikidata facts for {slug}"))
    }

    /// Articles related to a slug: explicit links first, then semantic
    /// neighbours, plus its Wikipedia links (outgoing slugs and "linked from").
    #[tool]
    async fn related(&self, Parameters(a): Parameters<RelatedArgs>) -> ToolResult {
        let limit = a.limit.unwrap_or(RELATED_DEFAULT).clamp(1, 50);
        let slug = a.slug.trim().to_string();
        let s2 = slug.clone();
        let (r, outl, (back, total)) = self
            .run(move |l| Ok((l.related(&s2)?, l.links(&s2)?, l.backlinks(&s2, BACKLINKS_SHOWN)?)))
            .await?;
        Ok(format!("{}{}", fmt_related(&slug, &r, limit), fmt_wikilinks(&outl, &back, total)))
    }

    /// A random article with some substance.
    #[tool]
    async fn random(&self, Parameters(a): Parameters<RandomArgs>) -> ToolResult {
        let max = a.max_chars.unwrap_or(RANDOM_DEFAULT).clamp(100, ARTICLE_MAX);
        let c = self
            .run(|l| match l.random()? {
                Some(s) => l.cited(&s, None),
                None => Ok(None),
            })
            .await?;
        let c = c.ok_or_else(|| "corpus is empty".to_string())?;
        render_article(&c, None, 0, max, &[])
    }

    /// What is installed: each source with its article count and default
    /// license, and whether semantic search is on.
    #[tool]
    async fn sources(&self, Parameters(_): Parameters<NoArgs>) -> ToolResult {
        let (s, sem) = self.run(|l| Ok((l.sources()?, l.semantic_enabled()))).await?;
        Ok(fmt_sources(&s, sem))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for LoreMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("lore", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "lore is an offline knowledge corpus (Wikipedia and more). search to find \
                 articles, get_article to read one (fetch one section at a time for long \
                 articles), facts for Wikidata, related to explore. Cite the url and the \
                 passage id you quote; mind each article's license.",
            )
    }
}

/// Keep the vector index fresh while serving (it is swapped when rebuilt).
pub fn spawn_refresh(lore: Arc<Lore>) {
    if !lore.semantic_enabled() {
        return;
    }
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(300)).await;
            let l = lore.clone();
            let _ = tokio::task::spawn_blocking(move || l.refresh()).await;
        }
    });
}

/// Serve MCP on stdin/stdout until the client hangs up. Opens `db`
/// read-only in the background so the handshake is not held up by it.
pub async fn serve_stdio(db: String) -> Result<()> {
    let server = LoreMcp::new(db);
    {
        let s = server.clone();
        tokio::spawn(async move {
            match s.lore().await {
                Ok(l) => spawn_refresh(l),
                Err(e) => tracing::error!("failed to open lore: {e}"),
            }
        });
    }
    let svc = server.serve(rmcp::transport::stdio()).await?;
    svc.waiting().await?;
    Ok(())
}

/// Hosts `/mcp` answers to (DNS-rebinding guard): loopback plus the host of
/// `LORE_PUBLIC_URL`, plus `LORE_MCP_ALLOWED_HOSTS` (comma-separated
/// hostnames or host:port). `*` turns the check off (None).
fn allowed_hosts(extra: Option<&str>, public_url: &str) -> Option<Vec<String>> {
    let mut h: Vec<String> = vec!["localhost".into(), "127.0.0.1".into(), "::1".into()];
    let authority = public_url.split("://").nth(1).unwrap_or("").split('/').next().unwrap_or("");
    if !authority.is_empty() {
        h.push(authority.to_string());
        if let Some((host, _)) = authority.rsplit_once(':') {
            h.push(host.to_string());
        }
    }
    for x in extra.unwrap_or("").split(',').map(str::trim).filter(|x| !x.is_empty()) {
        if x == "*" {
            return None;
        }
        h.push(x.to_string());
    }
    h.dedup();
    Some(h)
}

/// Streamable-HTTP MCP at `/mcp`, over a shared corpus. Merge into a router.
pub fn router<S: Clone + Send + Sync + 'static>(lore: Arc<Lore>) -> axum::Router<S> {
    use rmcp::transport::streamable_http_server::{
        session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
    };
    let server = LoreMcp::with_lore(lore);
    let hosts = allowed_hosts(
        std::env::var("LORE_MCP_ALLOWED_HOSTS").ok().as_deref(),
        &lore_query::cite::public_url(),
    );
    let config = match hosts {
        None => StreamableHttpServerConfig::default().disable_allowed_hosts(),
        Some(h) => StreamableHttpServerConfig::default().with_allowed_hosts(h),
    };
    let svc: StreamableHttpService<LoreMcp, LocalSessionManager> =
        StreamableHttpService::new(move || Ok(server.clone()), Default::default(), config);
    axum::Router::new().route_service("/mcp", svc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lore_query::cite::outline;

    fn cited(body: &str) -> Cited {
        let a = lore_core::Article {
            slug: "entropy".into(),
            title: "Entropy".into(),
            body: body.into(),
            stage: lore_core::Stage::Raw,
            source: lore_core::Source::Wikipedia,
            parent_slug: None,
            parent2_slug: None,
            complexity: None,
            domains: vec![],
            quality: None,
            tokens: None,
            created_at: Default::default(),
        };
        Cited {
            slug: "entropy".into(),
            base: "entropy".into(),
            title: "Entropy".into(),
            source: "wikipedia".into(),
            license: "CC-BY-SA-4.0".into(),
            qid: Some("Q45003".into()),
            url: "https://x/article/entropy".into(),
            source_url: None,
            level: "original".into(),
            levels: vec![],
            rev: lore_query::cite::body_rev(body),
            chars: body.chars().count(),
            sections: outline(body, &[(2, "History".into())]),
            article: a,
        }
    }

    fn body() -> String {
        format!("{}\n\nHistory\n\n{}\n\n{}", "Lead text about entropy. ".repeat(10), "Clausius named it. ".repeat(12), "Boltzmann counted states. ".repeat(10))
    }

    #[test]
    fn article_is_cited_and_tagged() {
        let c = cited(&body());
        let s = render_article(&c, None, 0, 100_000, &[]).unwrap();
        assert!(s.contains("license: CC-BY-SA-4.0 · wikidata: Q45003"), "{s}");
        assert!(s.contains("sections:\nlead ("), "{s}");
        assert!(s.contains("\n[lead.p1] Lead text"), "{s}");
        assert!(s.contains("\n## History\n"), "{s}");
        assert!(s.contains("[history.p2] Boltzmann"), "{s}");
        assert!(!s.contains("truncated"));
    }

    #[test]
    fn section_selection_and_paging() {
        let c = cited(&body());
        let s = render_article(&c, Some("history.p2"), 0, 100_000, &[]).unwrap();
        assert!(s.contains("showing history.p2"));
        assert!(!s.contains("Clausius") && s.contains("Boltzmann"));
        assert!(!s.contains("sections:"));
        let s = render_article(&c, Some("history"), 0, 120, &[]).unwrap();
        assert!(s.contains("call again with offset=120 section=history"), "{s}");
        let s2 = render_article(&c, Some("history"), 120, 120, &[]).unwrap();
        assert!(s2.contains("[history.p1] …"), "{s2}");
        let e = render_article(&c, Some("nope"), 0, 100, &[]).unwrap_err();
        assert!(e.contains("sections: lead, history"), "{e}");
    }

    #[test]
    fn output_is_bounded() {
        let big = "word ".repeat(40_000);
        let c = cited(&big);
        let s = render_article(&c, None, 0, ARTICLE_MAX, &[]).unwrap();
        assert!(s.chars().count() < ARTICLE_MAX + 1000, "{}", s.len());
    }

    #[test]
    fn facts_are_capped() {
        let fact = |i: usize| lore_query::facts::Fact {
            pid: format!("P{i}"),
            property: format!("prop {i}"),
            values: (0..20)
                .map(|j| lore_query::facts::FactValue { text: format!("v{j}"), qid: None, slug: None, raw: String::new() })
                .collect(),
        };
        let f = lore_query::facts::Facts {
            qid: "Q1".into(),
            label: Some("Thing".into()),
            description: Some("a thing".into()),
            aliases: vec![],
            enwiki: None,
            facts: (0..50).map(fact).collect(),
        };
        let s = fmt_facts(&f, 3);
        assert!(s.contains("prop 2 [P2]: v0; v1"));
        assert!(s.contains("(+12)"));
        assert!(s.contains("(+47 more properties"));
        assert!(!s.contains("prop 3 "));
    }

    #[test]
    fn hits_are_cited() {
        let h = lore_query::Hit {
            slug: "entropy".into(),
            title: "Entropy (intro)".into(),
            source: "wikipedia".into(),
            domains: vec![],
            snippet: "a \u{2}measure\u{3} of\n disorder".into(),
        };
        let out = fmt_hits("entropy", &[h], true, 240);
        assert!(out.contains("1. Entropy [wikipedia]"));
        assert!(out.contains("/article/entropy"));
        assert!(out.contains("a measure of disorder"));
        assert!(fmt_hits("x", &[], false, 10).starts_with("No results"));
    }

    #[test]
    fn hosts() {
        let h = allowed_hosts(None, "http://192.168.2.12:8097").unwrap();
        assert!(h.contains(&"192.168.2.12:8097".to_string()) && h.contains(&"192.168.2.12".to_string()));
        let h = allowed_hosts(Some("lore.lan, x:1"), "https://wiki.example.org").unwrap();
        assert!(h.iter().any(|x| x == "wiki.example.org") && h.iter().any(|x| x == "lore.lan"));
        assert!(allowed_hosts(Some("*"), "").is_none());
    }

    #[test]
    fn cap_is_char_safe() {
        let s = "héllo wörld ".repeat(50);
        let (c, cut) = cap(&s, 101);
        assert!(cut);
        assert!(c.chars().count() <= 102);
        assert_eq!(cap("short", 10), ("short".into(), false));
        let (c, _) = cap("ééééééééééé", 3);
        assert_eq!(c, "ééé…");
    }

    #[test]
    fn wikilinks_format() {
        let outl = vec![("heat".into(), "heat".into()), ("Heat".into(), "heat".into()), ("t".into(), "temperature".into())];
        let back = vec![("heat".into(), "Heat".into())];
        let s = fmt_wikilinks(&outl, &back, 3);
        assert!(s.contains("Links from this article (2): heat, temperature"));
        assert!(s.contains("Linked from (3):\n- Heat · slug: heat"));
        assert!(s.contains("(+2 more)"));
    }
}
