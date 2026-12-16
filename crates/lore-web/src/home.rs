//! Landing page. With an atlas: a statement and the map of the corpus, today's
//! article marked on it. Without one: a statement, one real leveled article
//! shown at each reading level in turn, and one article of the day. Also the title suggestions the
//! header search shows on every page.

use anyhow::Result;
use rusqlite::{params, OptionalExtension};
use serde::Serialize;

/// Built once at startup from the (small, indexed) leveled stage.
pub struct HomeIndex {
    /// Parent slugs that have an `-intro` version, wikipedia only (their
    /// titles are readable; stackexchange titles are numeric ids).
    candidates: Vec<String>,
    pub compressed: u64,
    pub leveled: u64,
}

#[derive(Serialize)]
struct Demo {
    title: String,
    slug: String,
    levels: Vec<(String, String)>, // (label, lead)
}

struct Daily {
    slug: String,
    title: String,
    lead: String,
    levels: Vec<(&'static str, String)>, // (label, slug)
}

#[derive(Serialize)]
pub struct Suggestion {
    slug: String,
    title: String,
    source: String,
    lead: String,
}

impl HomeIndex {
    pub fn load(db: &lore_db::LoreDb) -> Result<Self> {
        let conn = db.conn();
        let mut stmt =
            conn.prepare("SELECT slug, source FROM articles WHERE stage = 'leveled'")?;
        let mut candidates = Vec::new();
        let mut leveled = 0u64;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            leveled += 1;
            let slug: String = r.get(0)?;
            let source: String = r.get(1)?;
            if source == "wikipedia" {
                if let Some(parent) = slug.strip_suffix("-intro") {
                    candidates.push(parent.to_string());
                }
            }
        }
        candidates.sort();
        let compressed: i64 = conn.query_row(
            "SELECT COUNT(*) FROM articles WHERE stage = 'compressed'",
            [],
            |r| r.get(0),
        )?;
        Ok(Self {
            candidates,
            compressed: compressed as u64,
            leveled,
        })
    }

    /// Deterministic pick for a given day and slot.
    fn pick(&self, day: u64, slot: u64) -> Option<&str> {
        if self.candidates.is_empty() {
            return None;
        }
        let mut x = day.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ slot.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x ^= x >> 31;
        x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^= x >> 29;
        Some(&self.candidates[(x % self.candidates.len() as u64) as usize])
    }
}

/// First paragraph of a markdown/plaintext body as plain text, cut at a word.
pub(crate) fn lead(body: &str, max: usize) -> String {
    let para = body
        .split("\n\n")
        .map(str::trim)
        // a real paragraph: not a heading, and it contains a full sentence
        .find(|p| !p.starts_with('#') && p.len() > 40 && (p.contains(". ") || p.ends_with('.')))
        .unwrap_or("");
    let mut plain = String::with_capacity(para.len());
    for c in para.chars() {
        match c {
            '*' | '_' | '`' => {}
            '\n' => plain.push(' '),
            _ => plain.push(c),
        }
    }
    // wikipedia plaintext leaves empty brackets where templates were
    for junk in [" ( )", " ()", "( )", "()", " [ ]"] {
        plain = plain.replace(junk, "");
    }
    if plain.chars().count() <= max {
        return plain;
    }
    // No ellipses: stop at the last whole sentence that fits, else at a clause, else at a word.
    let cut: String = plain.chars().take(max).collect();
    if let Some(end) = cut.rfind(". ").filter(|e| *e >= 40) {
        return cut[..=end].to_string();
    }
    let end = cut
        .rfind([',', ';', ':'])
        .filter(|e| *e >= max / 2)
        .or_else(|| cut.rfind(' '))
        .unwrap_or(cut.len());
    cut[..end].trim_end_matches([',', ';', ':', ' ']).to_string()
}

fn title_body(db: &lore_db::LoreDb, slug: &str) -> Result<Option<(String, String)>> {
    Ok(db
        .conn()
        .query_row(
            "SELECT title, substr(body, 1, 1600) FROM articles WHERE slug = ?1",
            params![slug],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

fn demo(db: &lore_db::LoreDb, parent: &str) -> Result<Option<Demo>> {
    let Some((title, original)) = title_body(db, parent)? else {
        return Ok(None);
    };
    let mut levels = Vec::new();
    for (label, slug) in [
        ("Intro", format!("{parent}-intro")),
        ("Core", format!("{parent}-compressed")),
    ] {
        if let Some((_, body)) = title_body(db, &slug)? {
            let l = lead(&body, 210);
            if !l.is_empty() {
                levels.push((label.to_string(), l));
            }
        }
    }
    let l = lead(&original, 210);
    if !l.is_empty() {
        levels.push(("Original".to_string(), l));
    }
    if levels.len() < 2 {
        return Ok(None);
    }
    Ok(Some(Demo {
        title,
        slug: parent.to_string(),
        levels,
    }))
}

fn daily(db: &lore_db::LoreDb, parent: &str) -> Result<Option<Daily>> {
    let Some((title, body)) = title_body(db, parent)? else {
        return Ok(None);
    };
    let mut levels = vec![("Original", parent.to_string())];
    for (label, slug) in [
        ("Core", format!("{parent}-compressed")),
        ("Intro", format!("{parent}-intro")),
    ] {
        if db.article_exists(&slug)? {
            levels.push((label, slug));
        }
    }
    Ok(Some(Daily {
        slug: parent.to_string(),
        title,
        lead: lead(&body, 260),
        levels,
    }))
}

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
    } else if n >= 10_000 {
        format!("{:.0}k", n as f64 / 1e3)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}


/// Today's article: the same pick for everyone, all day.
pub struct Today {
    pub slug: String,
    pub title: String,
    pub lead: String,
}

pub fn today(db: &lore_db::LoreDb, idx: &HomeIndex) -> Result<Option<Today>> {
    let day = (chrono::Utc::now().timestamp() / 86_400) as u64;
    let Some(slug) = idx.pick(day, 0) else { return Ok(None) };
    Ok(title_body(db, slug)?.map(|(title, body)| Today {
        slug: slug.to_string(),
        title: lore_query::clean_title(&title).to_string(),
        lead: lead(&body, 260),
    }))
}

/// What the landing page needs to know about the atlas.
pub struct AtlasView {
    pub built_at: u64,
    pub placed: usize,
    /// Today's article and, when it can be put on the map, where.
    pub today: Option<(Today, Option<[f32; 3]>)>,
}

/// The `<main>` for the landing page when there is an atlas: the statement,
/// then the map edge to edge. The page script draws it; without scripts the
/// line under it still links today's article.
pub fn render_atlas_main(view: &AtlasView, total: u64) -> String {
    let (marker, today_html) = match &view.today {
        None => (String::new(), String::new()),
        Some((t, pos)) => {
            let marker = match pos {
                Some([x, y, z]) => format!(
                    r#" data-pos="{x:.4},{y:.4},{z:.4}" data-title="{}" data-slug="{}""#,
                    esc(&t.title),
                    esc(&t.slug)
                ),
                None => String::new(),
            };
            let link = format!(
                r#"<span>{} <a href="/article/{}">{}</a></span>"#,
                chrono::Utc::now().format("%-d %B"),
                esc(&t.slug),
                esc(&t.title)
            );
            (marker, link)
        }
    };
    format!(
        r#"<main class="home-atlas">
<h1 class="display">Everything worth knowing.<br><span class="dim">At the level you need it.</span></h1>
<noscript><style>.atlas {{ display: none; }}</style></noscript>
<section class="atlas" id="atlas" data-built="{built}"{marker}>
<canvas id="atlas-canvas" role="img" aria-label="Map of {placed} articles, placed by meaning"></canvas>
</section>
<p class="atlas-foot">{today_html}<span>{placed} of {total} articles mapped <a href="/open-source">open source</a></span></p>
</main>"#,
        built = view.built_at,
        placed = fmt_count(view.placed as u64),
        total = fmt_count(total),
    )
}

/// The `<main>` for the landing page when there is no atlas.
pub fn render_main(db: &lore_db::LoreDb, idx: &HomeIndex, total: u64) -> Result<String> {
    let now = chrono::Utc::now();
    let day = (now.timestamp() / 86_400) as u64;

    let mut demos = Vec::new();
    let mut slot = 1;
    while demos.len() < 4 && slot < 16 {
        if let Some(p) = idx.pick(day, slot) {
            if !demos.iter().any(|d: &Demo| d.slug == p) {
                if let Some(d) = demo(db, p)? {
                    demos.push(d);
                }
            }
        }
        slot += 1;
    }
    let today = match idx.pick(day, 0) {
        Some(p) => daily(db, p)?,
        None => None,
    };

    let demo_json = serde_json::to_string(&demos)?.replace("</", "<\\/");
    let demo_html = match demos.first() {
        None => String::new(),
        Some(d) => {
            let levels: String = d
                .levels
                .iter()
                .enumerate()
                .map(|(i, (label, _))| {
                    let tag = if i == 0 { "b" } else { "span" };
                    format!(" · <{tag}>{}</{tag}>", esc(&label.to_lowercase()))
                })
                .collect();
            format!(
                r#"<a class="demo" id="demo" href="/article/{slug}">
<span class="demo-head" id="demo-head">{title}{levels}</span>
<span class="demo-text" id="demo-text">{lead}</span>
</a>"#,
                slug = esc(&d.slug),
                title = esc(&d.title),
                lead = esc(&d.levels[0].1),
            )
        }
    };

    let daily_html = match today {
        Some(d) => {
            let links: Vec<String> = d
                .levels
                .iter()
                .map(|(label, slug)| {
                    format!(r#"<a class="ulink" href="/article/{}">{}</a>"#, esc(slug), label.to_lowercase())
                })
                .collect();
            // "original, core or intro"
            let levels = match links.split_last() {
                Some((last, rest)) if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
                _ => links.concat(),
            };
            format!(
                r#"<section class="daily">
<p class="meta">Today, {date}</p>
<h2 class="daily-title"><a href="/article/{slug}">{title}</a></h2>
<p class="daily-lead">{lead}</p>
<p class="daily-levels">Read at {levels}</p>
</section>"#,
                date = now.format("%-d %B"),
                slug = esc(&d.slug),
                title = esc(&d.title),
                lead = esc(&d.lead),
            )
        }
        None => String::new(),
    };

    Ok(format!(
        r#"<main class="page home"><div class="col">
<h1 class="display">Everything worth knowing.<br><span class="dim">At the level you need it.</span></h1>
{demo_html}
{daily_html}
<p class="chips"><span class="chip">{total} articles</span><span class="chip">{compressed} distilled</span><span class="chip">{leveled} leveled</span></p>
<p class="meta home-open"><a class="ulink" href="/open-source">Open source</a>: run it yourself.</p>
<script type="application/json" id="demo-data">{demo_json}</script>
</div></main>"#,
        total = fmt_count(total),
        compressed = fmt_count(idx.compressed),
        leveled = fmt_count(idx.leveled),
    ))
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
    out
}

fn is_derived(title: &str) -> bool {
    [" (compressed)", " (intro)", " (intermediate)", " (expert)"]
        .iter()
        .any(|s| title.ends_with(s))
}

/// Live suggestions while typing: titles starting with the query (a range
/// scan on the slug primary key, so it is instant on 10M rows), topped up
/// with title-word matches from FTS when the prefix finds little.
pub fn suggest(db: &lore_db::LoreDb, q: &str, limit: usize) -> Result<Vec<Suggestion>> {
    let prefix = slugify(q);
    if prefix.chars().count() < 2 {
        return Ok(vec![]);
    }
    let conn = db.conn();
    let mut out: Vec<Suggestion> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let row = |r: &rusqlite::Row| -> rusqlite::Result<Suggestion> {
        let title: String = r.get(1)?;
        let lead: String = r.get(3)?;
        Ok(Suggestion {
            slug: r.get(0)?,
            title: lore_core::title_from_body(&title, &lead).unwrap_or(title),
            source: r.get(2)?,
            lead,
        })
    };

    let upper = format!("{prefix}\u{10FFFF}");
    let mut stmt = conn.prepare_cached(
        "SELECT slug, title, source, substr(body, 1, 400), length(CAST(body AS BLOB))
         FROM articles WHERE slug >= ?1 AND slug < ?2 LIMIT 400",
    )?;
    let base = prefix.trim_end_matches('-').to_string();
    let mut hits: Vec<(Suggestion, i64)> = stmt
        .query_map(params![base, upper], |r| Ok((row(r)?, r.get(4)?)))?
        .collect::<rusqlite::Result<_>>()?;
    hits.retain(|(h, _)| !is_derived(&h.title));
    // no popularity signal in the corpus yet: an exact title first, then the
    // longest (most developed) articles
    hits.sort_by_key(|(h, len)| (h.slug != base, std::cmp::Reverse(*len)));
    let mut titles = std::collections::HashSet::new();
    for (h, _) in hits {
        if out.len() >= limit {
            break;
        }
        if titles.insert(h.title.to_lowercase()) {
            seen.insert(h.slug.clone());
            out.push(h);
        }
    }

    let toks: Vec<&str> = q
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .take(8)
        .collect();
    if out.is_empty() && toks.last().is_some_and(|t| t.chars().count() >= 3) {
        let n = toks.len();
        let fq = toks
            .iter()
            .enumerate()
            .map(|(i, t)| if i + 1 == n { format!("\"{t}\"*") } else { format!("\"{t}\"") })
            .collect::<Vec<_>>()
            .join(" ");
        let mut stmt = conn.prepare_cached(
            "SELECT a.slug, a.title, a.source, substr(a.body, 1, 400)
             FROM articles_fts JOIN articles a ON a.rowid = articles_fts.rowid
             WHERE articles_fts MATCH ?1 ORDER BY rank LIMIT 12",
        )?;
        let more: Vec<Suggestion> = stmt
            .query_map(params![format!("{{title}} : {fq}")], row)?
            .collect::<rusqlite::Result<_>>()?;
        for h in more {
            if out.len() >= limit {
                break;
            }
            if !is_derived(&h.title) && seen.insert(h.slug.clone()) && titles.insert(h.title.to_lowercase()) {
                out.push(h);
            }
        }
    }
    for h in &mut out {
        h.lead = lead(&h.lead, 90);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lead_skips_headings_and_markup() {
        let body = "## Title\n\nWhen *Joey* released it, he was still a teenager living in Brooklyn and uploading music.\n\nMore.";
        let l = lead(body, 60);
        assert!(l.starts_with("When Joey released"));
        assert!(!l.contains('…'));
        assert!(l.chars().count() <= 60);
        let two = "The first sentence is here and it is long enough. The second one runs on past the limit for sure.";
        assert_eq!(lead(two, 70), "The first sentence is here and it is long enough.");
    }

    #[test]
    fn pick_is_stable_per_day() {
        let idx = HomeIndex {
            candidates: (0..50).map(|i| format!("a{i}")).collect(),
            compressed: 0,
            leveled: 0,
        };
        assert_eq!(idx.pick(7, 0), idx.pick(7, 0));
        assert!((0..30).any(|d| idx.pick(d, 0) != idx.pick(d + 1, 0)));
    }
}
