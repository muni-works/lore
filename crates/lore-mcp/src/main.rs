//! lore-mcp: an MCP server over the lore corpus, for local agents.
//!
//! Tools: `search`, `get_article`, `related`, `random`. Results are short and
//! cited (title, slug, source, a wiki.pedersen.garden URL).
//!
//! Transports: stdio (default) or streamable HTTP (`--http 127.0.0.1:8095`).
//! Logs go to stderr; stdout belongs to the protocol.

use std::sync::Arc;

use anyhow::Result;
use clap::Parser;
use lore_query::{clean_title, Level, Lore};
use rmcp::{
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{Implementation, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router, ServerHandler, ServiceExt,
};
use schemars::JsonSchema;
use serde::Deserialize;
use tokio::sync::OnceCell;

const SITE: &str = "https://wiki.pedersen.garden/article/";

#[derive(Parser)]
#[command(about = "MCP server over the lore corpus")]
struct Args {
    /// Path to lore.db (opened read-only).
    #[arg(long, env = "LORE_DB", default_value = "data/lore.db")]
    db: String,
    /// Serve streamable HTTP on this address instead of stdio (e.g. 127.0.0.1:8095).
    #[arg(long)]
    http: Option<String>,
}

// ------------------------------------------------------------------
// Formatting (pure, tested)
// ------------------------------------------------------------------

fn url(slug: &str) -> String {
    format!("{SITE}{slug}")
}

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
            url(&h.slug),
            snip
        ));
    }
    out
}

fn source_name(s: &lore_core::Source) -> String {
    serde_json::to_value(s)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn fmt_article(v: &lore_query::ArticleView, max_chars: usize) -> String {
    let a = &v.article;
    let mut out = format!(
        "# {}\nslug: {} · source: {} · level: {}\nurl: {}\n",
        v.display_title,
        a.slug,
        source_name(&a.source),
        v.current.label().to_lowercase(),
        url(&a.slug)
    );
    if !a.domains.is_empty() {
        out.push_str(&format!("domains: {}\n", a.domains.join(", ")));
    }
    if v.levels.len() > 1 {
        let lv: Vec<String> = v
            .levels
            .iter()
            .map(|(l, s)| format!("{} ({s})", l.label().to_lowercase()))
            .collect();
        out.push_str(&format!("levels: {}\n", lv.join(", ")));
    }
    let total = a.body.chars().count();
    let (body, cut) = cap(a.body.trim(), max_chars);
    out.push('\n');
    out.push_str(&body);
    if cut {
        out.push_str(&format!(
            "\n\n[truncated at {max_chars} of {total} chars; raise max_chars for more]"
        ));
    }
    out
}

fn fmt_related(slug: &str, r: &lore_query::Related) -> String {
    if r.items.is_empty() {
        return format!("Nothing related to {slug}.");
    }
    let mut out = format!("Related to {slug}:\n");
    for (s, t) in &r.items {
        let t = if t.is_empty() { s.as_str() } else { clean_title(t) };
        out.push_str(&format!("- {t} · slug: {s} · {}\n", url(s)));
    }
    let more = r.total.saturating_sub(r.items.len());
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

/// Sources appended to `get_article`.
fn fmt_refs(refs: &[lore_query::Citation]) -> String {
    if refs.is_empty() {
        return String::new();
    }
    let mut out = format!("\n\nSources ({}):\n", refs.len());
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

const REFS_SHOWN: usize = 8;
const LINKS_SHOWN: usize = 40;
const BACKLINKS_SHOWN: usize = 10;

// ------------------------------------------------------------------
// Server
// ------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
struct SearchArgs {
    /// Free-text query.
    query: String,
    /// Max results (default 8, max 30).
    limit: Option<usize>,
    /// Max chars per snippet (default 240).
    max_chars: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
struct ArticleArgs {
    /// Article slug, e.g. "entropy" (from search results).
    slug: String,
    /// Reading level: original, core, intro, intermediate or expert. Omit for the slug as given.
    level: Option<String>,
    /// Max chars of body to return (default 4000).
    max_chars: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
struct SlugArgs {
    /// Article slug.
    slug: String,
}

#[derive(Deserialize, JsonSchema)]
struct RandomArgs {
    /// Max chars of body to return (default 1500).
    max_chars: Option<usize>,
}

#[derive(Clone)]
struct LoreMcp {
    lore: Arc<OnceCell<Arc<Lore>>>,
    db: Arc<String>,
    tool_router: ToolRouter<Self>,
}

type ToolResult = Result<String, String>;

impl LoreMcp {
    fn new(db: String) -> Self {
        Self {
            lore: Arc::new(OnceCell::new()),
            db: Arc::new(db),
            tool_router: Self::tool_router(),
        }
    }

    async fn lore(&self) -> Result<Arc<Lore>, String> {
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
    /// Search the lore corpus (10M+ articles: Wikipedia, arXiv, Stack Exchange,
    /// textbooks…) with hybrid keyword + semantic search. Returns titles, slugs,
    /// sources, URLs and snippets; pass a slug to get_article for the text.
    #[tool]
    async fn search(&self, Parameters(a): Parameters<SearchArgs>) -> ToolResult {
        let limit = a.limit.unwrap_or(8).clamp(1, 30);
        let max = a.max_chars.unwrap_or(240).max(40);
        let q = a.query.trim().to_string();
        if q.is_empty() {
            return Err("query is empty".into());
        }
        let q2 = q.clone();
        let r = self.run(move |l| l.search(&q2, limit)).await?;
        Ok(fmt_hits(&q, &r.hits, r.semantic, max))
    }

    /// Get an article's text by slug, optionally at a reading level
    /// (original, core, intro, intermediate, expert). The body is capped by max_chars.
    #[tool]
    async fn get_article(&self, Parameters(a): Parameters<ArticleArgs>) -> ToolResult {
        let level = match a.level.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            None => None,
            Some(s) => Some(Level::parse(s).ok_or_else(|| {
                format!("unknown level {s:?}; use original, core, intro, intermediate or expert")
            })?),
        };
        let max = a.max_chars.unwrap_or(4000).max(100);
        let slug = a.slug.trim().to_string();
        let s2 = slug.clone();
        let got = self
            .run(move |l| {
                let v = l.get_article(&s2, level)?;
                let refs = if v.is_some() { l.refs(&s2)? } else { vec![] };
                Ok(v.map(|v| (v, refs)))
            })
            .await?;
        match got {
            Some((v, refs)) => Ok(format!("{}{}", fmt_article(&v, max), fmt_refs(&refs))),
            None if level.is_some() => Err(format!(
                "no {} version of {slug} (or no such article)",
                level.map(|l| l.label().to_lowercase()).unwrap_or_default()
            )),
            None => Err(format!("no article with slug {slug}; try search")),
        }
    }

    /// Articles related to a slug: explicit links first, then semantic neighbours,
    /// plus the article's Wikipedia links (outgoing slugs and "linked from").
    #[tool]
    async fn related(&self, Parameters(a): Parameters<SlugArgs>) -> ToolResult {
        let slug = a.slug.trim().to_string();
        let s2 = slug.clone();
        let (r, outl, (back, total)) = self
            .run(move |l| Ok((l.related(&s2)?, l.links(&s2)?, l.backlinks(&s2, BACKLINKS_SHOWN)?)))
            .await?;
        Ok(format!("{}{}", fmt_related(&slug, &r), fmt_wikilinks(&outl, &back, total)))
    }

    /// A random article with some substance.
    #[tool]
    async fn random(&self, Parameters(a): Parameters<RandomArgs>) -> ToolResult {
        let max = a.max_chars.unwrap_or(1500).max(100);
        let v = self
            .run(|l| match l.random()? {
                Some(s) => l.get_article(&s, None),
                None => Ok(None),
            })
            .await?;
        v.map(|v| fmt_article(&v, max)).ok_or_else(|| "corpus is empty".into())
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for LoreMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("lore", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "lore is a 10M-article knowledge corpus with reading-level rewrites. \
                 Use search to find articles, get_article to read one (cite its url), \
                 related to explore around it.",
            )
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();
    let args = Args::parse();
    let server = LoreMcp::new(args.db);

    // Open the db (level index, vector mmap) in the background so the MCP
    // handshake isn't held up by it; the first tool call waits if needed.
    {
        let s = server.clone();
        tokio::spawn(async move {
            match s.lore().await {
                Ok(l) => {
                    if l.semantic_enabled() {
                        loop {
                            tokio::time::sleep(std::time::Duration::from_secs(300)).await;
                            let l = l.clone();
                            let _ = tokio::task::spawn_blocking(move || l.refresh()).await;
                        }
                    }
                }
                Err(e) => tracing::error!("failed to open lore: {e}"),
            }
        });
    }

    match args.http {
        None => {
            let svc = server.serve(rmcp::transport::stdio()).await?;
            svc.waiting().await?;
        }
        Some(addr) => {
            use rmcp::transport::streamable_http_server::{
                session::local::LocalSessionManager, StreamableHttpServerConfig,
                StreamableHttpService,
            };
            let svc: StreamableHttpService<LoreMcp, LocalSessionManager> = StreamableHttpService::new(
                move || Ok(server.clone()),
                Default::default(),
                StreamableHttpServerConfig::default(),
            );
            let app = axum::Router::new().route_service("/mcp", svc);
            let listener = tokio::net::TcpListener::bind(&addr).await?;
            tracing::info!("lore-mcp on http://{addr}/mcp");
            axum::serve(listener, app).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs_format() {
        let c = |t: &str, u: Option<&str>| lore_query::Citation { text: t.into(), url: u.map(Into::into), ..Default::default() };
        let s = fmt_refs(&[c("Wehrl 1978", Some("https://doi.org/x")), c("Plain", None)]);
        assert_eq!(s, "\n\nSources (2):\n- Wehrl 1978 <https://doi.org/x>\n- Plain\n");
        assert_eq!(fmt_refs(&[]), "");
    }

    #[test]
    fn wikilinks_format() {
        let outl = vec![("heat".into(), "heat".into()), ("Heat".into(), "heat".into()), ("t".into(), "temperature".into())];
        let back = vec![("heat".into(), "Heat".into())];
        let s = fmt_wikilinks(&outl, &back, 3);
        assert!(s.contains("Links from this article (2): heat, temperature"));
        assert!(s.contains("Linked from (3):\n- Heat · slug: heat"));
        assert!(s.contains("(+2 more)"));
        assert_eq!(fmt_wikilinks(&[], &[], 0), "");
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
        assert!(out.contains("https://wiki.pedersen.garden/article/entropy"));
        assert!(out.contains("a measure of disorder"));
        assert!(fmt_hits("x", &[], false, 10).starts_with("No results"));
    }
}
