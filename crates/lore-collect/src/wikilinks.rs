//! Recover wikilinks from the Wikipedia dump without touching article bodies.
//!
//! The importer (`wikipedia.rs`) flattened `[[Target|anchor]]` to `anchor` and
//! threw the target away. This module re-reads the dump and, for every page
//! lore imported, records `(src slug, anchor, dst slug)` where the anchor is
//! the exact text `strip_wikitext` left in the body, so a reader can find it.
//!
//! [`strip_with_links`] is a copy of `strip_wikitext`'s state machine that also
//! reports each link at the point it pushes the display text; a test pins its
//! text output to `strip_wikitext` so the two can't drift.
//!
//! Output is a standalone SQLite file (`links.db`), built into `<out>.tmp` and
//! renamed into place only after the whole dump was read. Restart-from-scratch:
//! an interrupted run leaves no output and the next run starts over.

use std::collections::{HashMap, HashSet};
use std::io::BufRead;
use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::{params, Connection};

/// A link as found in one page, before resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawLink {
    /// Normalised target title (no section, first letter upper-cased).
    /// Empty for section-only links.
    pub target: String,
    /// Anchor text as it lands in the stripped body (whitespace collapsed).
    pub anchor: String,
}

/// `strip_wikitext` plus the links whose display text it emitted.
/// Links inside templates, file/category links, and links swallowed by other
/// constructs are not returned, because their text never reaches the body.
pub fn strip_with_links(text: &str) -> (String, Vec<RawLink>) {
    let mut out = String::with_capacity(text.len());
    let mut links = Vec::new();
    let mut chars = text.chars().peekable();
    // The stored bodies have <ref> contents removed (the import evidently ran
    // a stricter stripper than this one), so links inside refs are not emitted.
    let mut in_ref = false;

    while let Some(ch) = chars.next() {
        match ch {
            '<' => {
                let mut tag = String::new();
                for c in chars.by_ref() {
                    if c == '>' {
                        break;
                    }
                    tag.push(c);
                }
                let tag_lower = tag.to_lowercase();
                if tag_lower.starts_with("ref") && !tag_lower.trim_end().ends_with('/') {
                    in_ref = true;
                } else if tag_lower.starts_with("/ref") {
                    in_ref = false;
                }
                if tag_lower.starts_with("ref") || tag_lower.starts_with("/ref")
                    || tag_lower.starts_with("nowiki") || tag_lower.starts_with("/nowiki")
                    || tag_lower.starts_with("!--")
                    || tag_lower.starts_with("gallery") || tag_lower.starts_with("/gallery")
                {
                    if tag_lower.starts_with("!--") {
                        let rest: String = chars.by_ref().take_while(|&c| c != '-').collect();
                        let _ = rest;
                        while let Some(&c) = chars.peek() {
                            chars.next();
                            if c == '>' { break; }
                        }
                    }
                    continue;
                }
            }
            '[' if chars.peek() == Some(&'[') => {
                chars.next();
                let mut link = String::new();
                let mut depth = 2;
                while depth > 0 {
                    match chars.next() {
                        Some('[') => depth += 1,
                        Some(']') => depth -= 1,
                        Some(c) => {
                            if depth == 2 {
                                link.push(c);
                            }
                        }
                        None => break,
                    }
                }
                let skipped = link.starts_with("Category:") || link.starts_with("File:")
                    || link.starts_with("Image:");
                if skipped {
                    continue;
                }
                let display = match link.rsplit_once('|') {
                    Some((_, d)) => d,
                    None => link.as_str(),
                };
                out.push_str(display);
                // Trailing-letter blend: [[atom]]s -> "atoms". Those letters
                // are pushed by the default arm below, so only peek here.
                let trail: String = chars.clone().take_while(|c| c.is_ascii_lowercase()).collect();
                let target_raw = link.split('|').next().unwrap_or("");
                let anchor = format!("{display}{trail}");
                let anchor = anchor.split_whitespace().collect::<Vec<_>>().join(" ");
                if !in_ref && !anchor.is_empty() && !display.contains('\n') {
                    links.push(RawLink { target: normalize_title(target_raw), anchor });
                }
            }
            '[' => {
                let mut content = String::new();
                for c in chars.by_ref() {
                    if c == ']' { break; }
                    content.push(c);
                }
                if let Some((_url, text)) = content.split_once(' ') {
                    out.push_str(text);
                }
            }
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                let mut depth = 2;
                while depth > 0 {
                    match chars.next() {
                        Some('{') => depth += 1,
                        Some('}') => depth -= 1,
                        None => break,
                        _ => {}
                    }
                }
            }
            '\'' => {
                while chars.peek() == Some(&'\'') {
                    chars.next();
                }
            }
            '=' if out.ends_with('\n') || out.is_empty() => {
                while chars.peek() == Some(&'=') {
                    chars.next();
                }
                let mut header = String::new();
                for c in chars.by_ref() {
                    if c == '=' { break; }
                    header.push(c);
                }
                while chars.peek() == Some(&'=') { chars.next(); }
                let header = header.trim();
                if !header.is_empty() {
                    out.push_str(header);
                    out.push('\n');
                }
            }
            _ => out.push(ch),
        }
    }

    (out, links)
}

/// Normalise a link target or page title the way MediaWiki does for lookup:
/// drop the section, `_` -> space, collapse whitespace, upper-case the first
/// letter. Section-only targets (`#Foo`) become "".
pub fn normalize_title(raw: &str) -> String {
    let raw = raw.trim().trim_start_matches(':');
    let raw = raw.split('#').next().unwrap_or("");
    let raw = raw.replace('_', " ");
    let joined = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut cs = joined.chars();
    match cs.next() {
        None => String::new(),
        Some(f) => f.to_uppercase().chain(cs).collect(),
    }
}

/// Namespaces and interwiki prefixes we skip (for counting only: they'd fall
/// out anyway because no lore article has such a title).
fn is_namespaced(t: &str) -> bool {
    const NS: &[&str] = &[
        "category", "file", "image", "media", "template", "wikipedia", "wp", "help",
        "portal", "user", "talk", "special", "draft", "module", "mos", "wikt",
        "wiktionary", "commons", "meta", "species", "s", "b", "q", "n", "v", "voy",
        "d", "mw", "wikisource", "wikiquote", "wikibooks", "wikinews", "wikiversity",
        "wikivoyage", "wikidata", "arxiv", "doi",
    ];
    let Some((pre, _)) = t.split_once(':') else { return false };
    let pre = pre.trim().to_ascii_lowercase();
    NS.contains(&pre.as_str())
        || (pre.len() <= 3 && pre.len() >= 2 && pre.chars().all(|c| c.is_ascii_lowercase()))
        || pre.ends_with(" talk")
}

/// Lead image and infobox flag, from the raw wikitext. Cheap string scans.
pub fn page_meta(text: &str) -> (Option<String>, bool) {
    let head = &text[..text.floor_char_boundary(text.len().min(20_000))];
    // ASCII-only so byte offsets line up with `text`.
    let lower_head = head.to_ascii_lowercase();
    let infobox = lower_head.contains("{{infobox");
    // `| image = Foo.jpg` inside the lead template.
    let mut image = None;
    for line in lower_head.lines().zip(text.lines()) {
        let (l, orig) = line;
        let l = l.trim_start();
        if let Some(rest) = l.strip_prefix('|') {
            let rest = rest.trim_start();
            if let Some(v) = rest.strip_prefix("image") {
                let v = v.trim_start();
                if let Some(v) = v.strip_prefix('=') {
                    let off = orig.len() - v.len();
                    let val = clean_image(&orig[off.min(orig.len())..]);
                    if val.is_some() {
                        image = val;
                        break;
                    }
                }
            }
        }
    }
    if image.is_none() {
        for pre in ["[[file:", "[[image:"] {
            if let Some(i) = lower_head.find(pre) {
                let s = &text[i + pre.len()..];
                let end = s.find(['|', ']']).unwrap_or(s.len());
                image = clean_image(&s[..end]);
                if image.is_some() {
                    break;
                }
            }
        }
    }
    (image, infobox)
}

fn clean_image(v: &str) -> Option<String> {
    let v = v.trim();
    let v = v.strip_prefix("File:").or_else(|| v.strip_prefix("Image:")).unwrap_or(v);
    let v = v.split(['|', '<', '{', '}']).next().unwrap_or("").trim();
    let v = v.trim_start_matches("[[").trim_end_matches("]]").trim();
    let lower = v.to_ascii_lowercase();
    let is_img = [".jpg", ".jpeg", ".png", ".svg", ".gif", ".tif", ".tiff", ".webp"]
        .iter()
        .any(|e| lower.ends_with(e));
    is_img.then(|| v.replace('_', " "))
}

/// Counters reported at the end of a build.
#[derive(Debug, Default, Clone)]
pub struct LinkStats {
    pub pages_scanned: u64,
    pub main_pages: u64,
    pub redirects: u64,
    pub sources_matched: u64,
    /// Lore wikipedia titles never seen as a non-redirect dump page.
    pub sources_missing: u64,
    pub links_seen: u64,
    pub dropped_namespace: u64,
    pub dropped_section_only: u64,
    pub dropped_not_in_lore: u64,
    pub dropped_self: u64,
    pub resolved_via_redirect: u64,
    pub duplicates: u64,
    pub links_kept: u64,
    pub with_infobox: u64,
    pub with_image: u64,
    pub complete: bool,
}

/// Map of lore wikipedia titles to slugs, read from `lore.db` read-only.
///
/// Walks `idx_articles_source`, which yields rows in rowid order (mostly
/// sequential reads), and reads only `title`/`slug`: they precede `body`, so no
/// overflow pages are touched. Synth rewrites copy `source` but come later in
/// rowid order, so on a title clash the original (first) row wins.
pub fn load_titles(db_path: &str) -> Result<HashMap<String, String>> {
    let db = lore_db::LoreDb::open_readonly(db_path)?;
    let mut stmt = db.conn().prepare(
        "SELECT title, slug FROM articles INDEXED BY idx_articles_source WHERE source = 'wikipedia'",
    )?;
    let mut rows = stmt.query([])?;
    let mut m = HashMap::new();
    let t0 = std::time::Instant::now();
    while let Some(r) = rows.next()? {
        let t: String = r.get(0)?;
        let s: String = r.get(1)?;
        m.entry(t).or_insert(s);
        if m.len() % 1_000_000 == 0 {
            eprintln!("  {} titles ({:.0}s)", m.len(), t0.elapsed().as_secs_f64());
        }
    }
    Ok(m)
}

const SCHEMA: &str = "
    PRAGMA journal_mode = OFF;
    PRAGMA synchronous = OFF;
    CREATE TABLE stage (src TEXT NOT NULL, ord INTEGER NOT NULL, anchor TEXT NOT NULL, dst TEXT NOT NULL);
    CREATE TABLE pending (src TEXT NOT NULL, ord INTEGER NOT NULL, anchor TEXT NOT NULL, target TEXT NOT NULL);
    CREATE TABLE page_meta (slug TEXT PRIMARY KEY, image TEXT, infobox INTEGER NOT NULL) WITHOUT ROWID;
    CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT) WITHOUT ROWID;
";

/// Stream a MediaWiki XML dump and write `links.db` to `out`.
/// `titles` is lore's wikipedia title -> slug map ([`load_titles`]).
/// `limit_pages` stops early (for dry runs); the result is then marked incomplete.
pub fn build_links(
    reader: impl BufRead,
    titles: &HashMap<String, String>,
    out: &Path,
    limit_pages: Option<u64>,
) -> Result<LinkStats> {
    use quick_xml::events::Event;
    use quick_xml::Reader;

    let tmp = out.with_extension("db.tmp");
    let _ = std::fs::remove_file(&tmp);
    let conn = Connection::open(&tmp).with_context(|| format!("open {}", tmp.display()))?;
    conn.execute_batch(SCHEMA)?;
    conn.execute_batch("BEGIN")?;

    let mut st = LinkStats::default();
    let mut redirects: HashMap<String, String> = HashMap::new();
    let mut seen_src: HashSet<String> = HashSet::new();

    let mut xml = Reader::from_reader(reader);
    let mut buf = Vec::with_capacity(1 << 16);
    let (mut in_page, mut in_title, mut in_ns, mut in_text) = (false, false, false, false);
    let mut title = String::new();
    let mut ns = String::new();
    let mut text = String::new();
    let mut redirect: Option<String> = None;
    let mut want_text = false;
    let t0 = std::time::Instant::now();

    {
        let mut ins_stage = conn.prepare("INSERT INTO stage VALUES (?1, ?2, ?3, ?4)")?;
        let mut ins_pend = conn.prepare("INSERT INTO pending VALUES (?1, ?2, ?3, ?4)")?;
        let mut ins_meta = conn.prepare("INSERT OR REPLACE INTO page_meta VALUES (?1, ?2, ?3)")?;

        loop {
            match xml.read_event_into(&mut buf) {
                Ok(Event::Start(e)) => match e.name().as_ref() {
                    b"page" => {
                        in_page = true;
                        title.clear();
                        ns.clear();
                        text.clear();
                        redirect = None;
                        want_text = false;
                    }
                    b"title" if in_page => in_title = true,
                    b"ns" if in_page => in_ns = true,
                    b"text" if in_page => {
                        in_text = true;
                        want_text = ns == "0" && redirect.is_none() && titles.contains_key(&title)
                            && !seen_src.contains(&title);
                    }
                    _ => {}
                },
                Ok(Event::Empty(e)) if in_page && e.name().as_ref() == b"redirect" => {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == b"title" {
                            if let Ok(v) = a.unescape_value() {
                                redirect = Some(v.into_owned());
                            }
                        }
                    }
                }
                Ok(Event::End(e)) => match e.name().as_ref() {
                    b"title" => in_title = false,
                    b"ns" => in_ns = false,
                    b"text" => in_text = false,
                    b"mediawiki" => st.complete = true,
                    b"page" if in_page => {
                        in_page = false;
                        st.pages_scanned += 1;
                        if st.pages_scanned % 500_000 == 0 {
                            eprintln!(
                                "  {} pages | {} sources | {} links seen | {} redirects | {:.0}/s",
                                st.pages_scanned, st.sources_matched, st.links_seen, st.redirects,
                                st.pages_scanned as f64 / t0.elapsed().as_secs_f64(),
                            );
                        }
                        if ns == "0" {
                            st.main_pages += 1;
                            if let Some(r) = redirect.take() {
                                st.redirects += 1;
                                let to = normalize_title(&r);
                                if !to.is_empty() {
                                    redirects.insert(title.clone(), to);
                                }
                            } else if want_text {
                                let slug = titles[&title].clone();
                                seen_src.insert(title.clone());
                                st.sources_matched += 1;
                                process_page(&slug, &text, titles, &mut st, &mut ins_stage, &mut ins_pend, &mut ins_meta)?;
                                if st.sources_matched % 20_000 == 0 {
                                    conn.execute_batch("COMMIT; BEGIN")?;
                                }
                            }
                        }
                        if limit_pages.is_some_and(|m| st.pages_scanned >= m) {
                            break;
                        }
                    }
                    _ => {}
                },
                Ok(Event::Text(e)) => {
                    if in_title {
                        if let Ok(t) = e.unescape() {
                            title.push_str(&t);
                        }
                    } else if in_ns {
                        if let Ok(t) = e.unescape() {
                            ns.push_str(&t);
                        }
                    } else if in_text && want_text {
                        if let Ok(t) = e.unescape() {
                            text.push_str(&t);
                        }
                    }
                }
                Ok(Event::CData(e)) => {
                    if in_text && want_text {
                        if let Ok(t) = std::str::from_utf8(e.as_ref()) {
                            text.push_str(t);
                        }
                    }
                }
                Ok(Event::Eof) => break,
                Err(e) => {
                    tracing::warn!("XML parse error at {}: {e}", xml.error_position());
                }
                _ => {}
            }
            buf.clear();
        }

        // Resolve deferred targets through redirects.
        eprintln!("  resolving redirects ({} in dump)", redirects.len());
        let mut q = conn.prepare("SELECT src, ord, anchor, target FROM pending")?;
        let mut rows = q.query([])?;
        let mut resolved: Vec<(String, i64, String, String)> = Vec::new();
        while let Some(r) = rows.next()? {
            let (src, ord, anchor, target): (String, i64, String, String) =
                (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
            match resolve_redirect(&target, &redirects, titles) {
                Some(dst) if dst == src => st.dropped_self += 1,
                Some(dst) => {
                    st.resolved_via_redirect += 1;
                    resolved.push((src, ord, anchor, dst.to_string()));
                }
                None => st.dropped_not_in_lore += 1,
            }
            if resolved.len() >= 100_000 {
                for (s, o, a, d) in resolved.drain(..) {
                    ins_stage.execute(params![s, o, a, d])?;
                }
            }
        }
        for (s, o, a, d) in resolved.drain(..) {
            ins_stage.execute(params![s, o, a, d])?;
        }
    }
    conn.execute_batch("COMMIT")?;

    st.sources_missing = titles.len() as u64 - st.sources_matched;
    eprintln!("  deduplicating and indexing");
    conn.execute_batch(
        "DROP TABLE pending;
         CREATE TABLE links (src TEXT NOT NULL, ord INTEGER NOT NULL, anchor TEXT NOT NULL, dst TEXT NOT NULL,
                             PRIMARY KEY (src, ord)) WITHOUT ROWID;
         INSERT INTO links SELECT src, MIN(ord), anchor, dst FROM stage GROUP BY src, anchor, dst;
         DROP TABLE stage;
         CREATE INDEX links_dst ON links (dst, src);",
    )?;
    let kept: i64 = conn.query_row("SELECT COUNT(*) FROM links", [], |r| r.get(0))?;
    st.links_kept = kept as u64;
    let staged = st.links_seen - st.dropped_namespace - st.dropped_section_only
        - st.dropped_not_in_lore - st.dropped_self;
    st.duplicates = staged.saturating_sub(st.links_kept);

    let mut put = conn.prepare("INSERT INTO meta VALUES (?1, ?2)")?;
    for (k, v) in [
        ("pages_scanned", st.pages_scanned.to_string()),
        ("sources_matched", st.sources_matched.to_string()),
        ("links_kept", st.links_kept.to_string()),
        ("dropped_not_in_lore", st.dropped_not_in_lore.to_string()),
        ("complete", st.complete.to_string()),
        ("built_at", chrono::Utc::now().to_rfc3339()),
    ] {
        put.execute(params![k, v])?;
    }
    drop(put);
    conn.execute_batch("VACUUM")?;
    drop(conn);
    Ok(st)
}

/// Rename the finished temp file into place.
pub fn install(out: &Path) -> Result<()> {
    std::fs::rename(out.with_extension("db.tmp"), out)?;
    Ok(())
}

fn resolve_redirect<'a>(
    target: &str,
    redirects: &HashMap<String, String>,
    titles: &'a HashMap<String, String>,
) -> Option<&'a str> {
    let mut cur = target;
    for _ in 0..5 {
        cur = redirects.get(cur)?;
        if let Some(s) = titles.get(cur) {
            return Some(s);
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn process_page(
    slug: &str,
    text: &str,
    titles: &HashMap<String, String>,
    st: &mut LinkStats,
    ins_stage: &mut rusqlite::Statement,
    ins_pend: &mut rusqlite::Statement,
    ins_meta: &mut rusqlite::Statement,
) -> Result<()> {
    let (image, infobox) = page_meta(text);
    st.with_infobox += infobox as u64;
    st.with_image += image.is_some() as u64;
    ins_meta.execute(params![slug, image, infobox as i64])?;

    let (_body, links) = strip_with_links(text);
    for (ord, l) in links.iter().enumerate() {
        st.links_seen += 1;
        if l.target.is_empty() {
            st.dropped_section_only += 1;
            continue;
        }
        if let Some(dst) = titles.get(&l.target) {
            if dst == slug {
                st.dropped_self += 1;
                continue;
            }
            ins_stage.execute(params![slug, ord as i64, l.anchor, dst])?;
            continue;
        }
        if is_namespaced(&l.target) {
            st.dropped_namespace += 1;
            continue;
        }
        ins_pend.execute(params![slug, ord as i64, l.anchor, l.target])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
