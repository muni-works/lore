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

/// One citation from a `<ref>`. Cite-template fields are pulled out when present;
/// `text` is always a readable one-line rendering.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Ref {
    pub name: Option<String>,
    pub title: Option<String>,
    pub url: Option<String>,
    pub author: Option<String>,
    pub date: Option<String>,
    pub work: Option<String>,
    pub text: String,
}

/// Citations in document order. A named ref reused as `<ref name=x/>` counts once.
pub fn extract_refs(text: &str) -> Vec<Ref> {
    let lower = text.to_ascii_lowercase();
    let mut out: Vec<Ref> = Vec::new();
    let mut names: HashSet<String> = HashSet::new();
    let mut i = 0;
    while let Some(off) = lower[i..].find("<ref") {
        let start = i + off;
        let Some(gt) = lower[start..].find('>') else { break };
        let open = &text[start + 4..start + gt];
        i = start + gt + 1;
        // `<references/>` and the like
        if !(open.is_empty() || open.starts_with(char::is_whitespace)) {
            continue;
        }
        if open.trim_end().ends_with('/') {
            continue;
        }
        let Some(close) = lower[i..].find("</ref") else { break };
        let body = &text[i..i + close];
        i += close;
        let name = ref_name(open);
        if let Some(n) = &name {
            if !names.insert(n.clone()) {
                continue;
            }
        }
        let mut r = parse_cite(body);
        r.name = name;
        if !r.text.is_empty() {
            out.push(r);
        }
    }
    out
}

fn ref_name(open: &str) -> Option<String> {
    let l = open.to_ascii_lowercase();
    let p = l.find("name")?;
    let rest = open[p + 4..].trim_start().strip_prefix('=')?.trim_start();
    let v = if let Some(q) = rest.strip_prefix('"') {
        q.split('"').next()?
    } else if let Some(q) = rest.strip_prefix('\'') {
        q.split('\'').next()?
    } else {
        rest.split(|c: char| c.is_whitespace() || c == '/').next()?
    };
    (!v.is_empty()).then(|| v.to_string())
}

/// Top-level `|` split of a template body, ignoring pipes inside [[..]] / {{..}}.
fn split_params(s: &str) -> Vec<&str> {
    let (mut depth, mut last, mut out) = (0i32, 0usize, Vec::new());
    let b = s.as_bytes();
    let mut k = 0;
    while k < b.len() {
        match b[k] {
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth -= 1,
            b'|' if depth == 0 => {
                out.push(&s[last..k]);
                last = k + 1;
            }
            _ => {}
        }
        k += 1;
    }
    out.push(&s[last..]);
    out
}

fn plain(s: &str) -> String {
    let (body, _) = strip_with_links(s);
    body.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_cite(body: &str) -> Ref {
    let mut r = Ref::default();
    let t = body.trim();
    let lt = t.to_ascii_lowercase();
    if let Some(p) = lt.find("{{cite").or_else(|| lt.find("{{citation")) {
        // matching close braces
        let inner_start = p + 2;
        let mut depth = 0i32;
        let mut end = t.len();
        for (k, c) in t[p..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = p + k - 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        let inner = &t[inner_start..end.max(inner_start)];
        let mut authors: Vec<String> = Vec::new();
        let (mut last, mut first) = (None::<String>, None::<String>);
        for param in split_params(inner).into_iter().skip(1) {
            let Some((k, v)) = param.split_once('=') else { continue };
            let k = k.trim().to_ascii_lowercase();
            let v = plain(v.trim());
            if v.is_empty() {
                continue;
            }
            match k.as_str() {
                "title" => r.title = Some(v),
                "url" | "chapter-url" if r.url.is_none() => r.url = Some(v),
                "author" | "author1" | "authors" => authors.push(v),
                "last" | "last1" => last = Some(v),
                "first" | "first1" => first = Some(v),
                "date" | "year" if r.date.is_none() => r.date = Some(v),
                "journal" | "work" | "website" | "newspaper" | "magazine" | "publisher" | "periodical"
                    if r.work.is_none() => r.work = Some(v),
                "doi" if r.url.is_none() => r.url = Some(format!("https://doi.org/{v}")),
                _ => {}
            }
        }
        if let Some(l) = last {
            authors.insert(0, match first { Some(f) => format!("{l}, {f}"), None => l });
        }
        if !authors.is_empty() {
            r.author = Some(authors.join("; "));
        }
        let parts: Vec<&str> = [&r.author, &r.date, &r.title, &r.work]
            .into_iter()
            .filter_map(|x| x.as_deref())
            .map(|x| x.trim_end_matches('.'))
            .collect();
        r.text = parts.join(". ");
    }
    if r.text.is_empty() {
        r.text = plain(t);
        if r.url.is_none() {
            r.url = first_url(t);
        }
    }
    r
}

fn first_url(s: &str) -> Option<String> {
    let p = s.find("http://").or_else(|| s.find("https://"))?;
    let u: String = s[p..].chars().take_while(|c| !c.is_whitespace() && !"]|<>{}\"".contains(*c)).collect();
    Some(u)
}

/// `[[Category:Name|sortkey]]` names in order, deduplicated.
pub fn extract_categories(text: &str) -> Vec<String> {
    let lower = text.to_ascii_lowercase();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while let Some(off) = lower[i..].find("[[category:") {
        let start = i + off + "[[category:".len();
        let end = lower[start..].find("]]").map(|e| start + e).unwrap_or(lower.len());
        i = end;
        let name = text[start..end].split('|').next().unwrap_or("");
        let name = normalize_title(name);
        if !name.is_empty() && !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// `== Heading ==` lines: (level, plain title), level 2 = top-level section.
pub fn extract_sections(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let l = line.trim();
        if !l.starts_with("==") || !l.ends_with("==") || l.len() < 5 {
            continue;
        }
        let lead = l.chars().take_while(|&c| c == '=').count();
        let trail = l.chars().rev().take_while(|&c| c == '=').count();
        let level = lead.min(trail);
        if 2 * level >= l.len() {
            continue; // a line of only '='
        }
        let inner = &l[level..l.len() - level];
        let title = plain(inner.trim());
        if !title.is_empty() {
            out.push((level, title));
        }
    }
    out
}

/// `[http://url text]` links outside refs and templates (mostly the
/// "External links" section), in order: (url, text).
pub fn extract_external(text: &str) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    let lower = text.to_ascii_lowercase();
    let b = text.as_bytes();
    let (mut depth, mut in_ref) = (0i32, false);
    let mut k = 0;
    while k < b.len() {
        if b[k] == b'{' && b.get(k + 1) == Some(&b'{') {
            depth += 1;
            k += 2;
            continue;
        }
        if b[k] == b'}' && b.get(k + 1) == Some(&b'}') {
            depth = (depth - 1).max(0);
            k += 2;
            continue;
        }
        if b[k] == b'<' {
            if lower[k..].starts_with("<ref") {
                let gt = lower[k..].find('>').map(|g| k + g).unwrap_or(b.len());
                in_ref = !text[k..gt].trim_end().ends_with('/');
            } else if lower[k..].starts_with("</ref") {
                in_ref = false;
            }
        }
        if depth == 0 && !in_ref && b[k] == b'[' && b.get(k + 1) != Some(&b'[')
            && (lower[k + 1..].starts_with("http://") || lower[k + 1..].starts_with("https://"))
        {
            if let Some(end) = text[k..].find(']') {
                let inner = &text[k + 1..k + end];
                let (u, t) = match inner.split_once(' ') {
                    Some((u, t)) => (u, Some(plain(t)).filter(|t| !t.is_empty())),
                    None => (inner, None),
                };
                out.push((u.to_string(), t));
                k += end;
            }
        }
        k += 1;
    }
    out
}

/// Counters reported at the end of a build.
#[derive(Debug, Default, Clone)]
pub struct LinkStats {
    pub pages_scanned: u64,
    pub main_pages: u64,
    pub redirects: u64,
    pub sources_matched: u64,
    /// Of those, matched by slug because the stored title differs (re-cased).
    pub sources_by_slug: u64,
    /// Pages whose slug is in lore but too short to have been imported.
    pub sources_rejected: u64,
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
    pub refs: u64,
    pub ext_links: u64,
    pub categories: u64,
    pub sections: u64,
    /// Pages whose extras (refs/ext/categories/sections) panicked; links still kept.
    pub extras_failed: u64,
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
    CREATE TABLE refs (src TEXT NOT NULL, ord INTEGER NOT NULL, name TEXT, title TEXT, url TEXT, author TEXT,
                       date TEXT, work TEXT, text TEXT NOT NULL, PRIMARY KEY (src, ord)) WITHOUT ROWID;
    CREATE TABLE categories (src TEXT NOT NULL, ord INTEGER NOT NULL, name TEXT NOT NULL,
                             PRIMARY KEY (src, ord)) WITHOUT ROWID;
    CREATE TABLE sections (src TEXT NOT NULL, ord INTEGER NOT NULL, level INTEGER NOT NULL, title TEXT NOT NULL,
                           PRIMARY KEY (src, ord)) WITHOUT ROWID;
    CREATE TABLE ext_links (src TEXT NOT NULL, ord INTEGER NOT NULL, url TEXT NOT NULL, text TEXT,
                            PRIMARY KEY (src, ord)) WITHOUT ROWID;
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
    // Match sources by slug, not title: many stored titles were re-cased after
    // import, but slugs never changed. Claim rule mirrors the importer: the
    // first page whose slug is free wins, if its body clears the 200-byte floor.
    let slugs: HashSet<&str> = titles.values().map(String::as_str).collect();
    let mut claimed: HashMap<String, String> = HashMap::new(); // dump title -> slug
    let mut claimed_slugs: HashSet<String> = HashSet::new();
    let mut page_slug = String::new();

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
        let mut ins_ref = conn.prepare("INSERT INTO refs VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)")?;
        let mut ins_ext = conn.prepare("INSERT INTO ext_links VALUES (?1, ?2, ?3, ?4)")?;
        let mut ins_cat = conn.prepare("INSERT INTO categories VALUES (?1, ?2, ?3)")?;
        let mut ins_sec = conn.prepare("INSERT INTO sections VALUES (?1, ?2, ?3, ?4)")?;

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
                        want_text = false;
                        if ns == "0" && redirect.is_none() {
                            page_slug = crate::clean::make_slug(&title, 80);
                            want_text = !page_slug.is_empty() && slugs.contains(page_slug.as_str())
                                && !claimed_slugs.contains(&page_slug);
                        }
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
                                let slug = page_slug.clone();
                                let exact = titles.get(&title) == Some(&slug);
                                // The import that actually ran kept non-STEM pages too (its
                                // stripper also differs from the one in git), so only the
                                // body-length floor is applied to slug-only matches.
                                let passes = exact
                                    || crate::clean::clean_text(&crate::wikipedia::strip_wikitext(&text)).len() >= 200;
                                if !passes {
                                    st.sources_rejected += 1;
                                    continue;
                                }
                                claimed_slugs.insert(slug.clone());
                                claimed.insert(title.clone(), slug.clone());
                                st.sources_matched += 1;
                                st.sources_by_slug += (!exact) as u64;
                                process_page(&slug, &text, &mut st, &mut ins_pend, &mut ins_meta)?;
                                let extras = std::panic::catch_unwind(|| {
                                    (extract_refs(&text), extract_categories(&text), extract_sections(&text), extract_external(&text))
                                });
                                match extras {
                                    Ok((refs, cats, secs, exts)) => {
                                        for (i, r) in refs.into_iter().enumerate() {
                                            st.refs += 1;
                                            ins_ref.execute(params![slug, i as i64, r.name, r.title, r.url, r.author, r.date, r.work, r.text])?;
                                        }
                                        for (i, c) in cats.into_iter().enumerate() {
                                            st.categories += 1;
                                            ins_cat.execute(params![slug, i as i64, c])?;
                                        }
                                        for (i, (lv, t)) in secs.into_iter().enumerate() {
                                            st.sections += 1;
                                            ins_sec.execute(params![slug, i as i64, lv as i64, t])?;
                                        }
                                        for (i, (u, t)) in exts.into_iter().enumerate() {
                                            st.ext_links += 1;
                                            ins_ext.execute(params![slug, i as i64, u, t])?;
                                        }
                                    }
                                    Err(_) => {
                                        st.extras_failed += 1;
                                        eprintln!("  extras failed on {slug}");
                                    }
                                }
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
            match resolve(&target, &redirects, &claimed) {
                Some((dst, _)) if dst == src => st.dropped_self += 1,
                Some((dst, via)) => {
                    st.resolved_via_redirect += via as u64;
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

    st.sources_missing = slugs.len() as u64 - st.sources_matched;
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

/// Counters reported at the end of an aliases build.
#[derive(Debug, Default, Clone)]
pub struct AliasStats {
    pub pages_scanned: u64,
    pub redirects: u64,
    /// Redirect chains that end at a lore article.
    pub resolved: u64,
    /// Of those, through more than one hop.
    pub chained: u64,
    /// Ends outside lore (target not imported, or a loop / over 5 hops).
    pub unresolved: u64,
    /// The alias slug is itself a lore article: the article wins, row skipped.
    pub shadowed: u64,
    /// Same alias slug from two redirects with different targets: first kept.
    pub conflicts: u64,
    pub aliases_kept: u64,
    pub complete: bool,
}

/// Follow `title` through `redirects` (up to 5 hops) to a lore slug.
/// Returns the slug and the hop count.
pub fn resolve_alias(
    title: &str,
    redirects: &HashMap<String, String>,
    slugs: &HashSet<&str>,
) -> Option<(String, usize)> {
    let mut cur = redirects.get(title)?;
    for hop in 1..=5 {
        let s = crate::clean::make_slug(cur, 80);
        if !s.is_empty() && slugs.contains(s.as_str()) {
            return Some((s, hop));
        }
        cur = redirects.get(cur)?;
    }
    None
}

/// Which of several redirect titles sharing one alias slug wins (lower is
/// better): an all-caps title (`GDP` over `GdP`, `USA` over `Usa`), then the
/// shorter, then alphabetical, so builds are deterministic.
pub fn alias_pref(title: &str) -> (bool, usize, String) {
    (title.chars().any(char::is_lowercase), title.chars().count(), title.to_string())
}

/// Stream a MediaWiki XML dump for redirects only (no wikitext is kept) and
/// write `aliases(alias_slug, slug)` to `<out>.tmp`: each main-namespace
/// redirect, keyed by [`lore_core::query_slug`] of its title, resolved through
/// chains to the lore slug it lands on. `titles` is [`load_titles`].
pub fn build_aliases(
    reader: impl BufRead,
    titles: &HashMap<String, String>,
    out: &Path,
    limit_pages: Option<u64>,
) -> Result<AliasStats> {
    use quick_xml::events::Event;
    use quick_xml::Reader;

    let mut st = AliasStats::default();
    let mut redirects: HashMap<String, String> = HashMap::new();
    let mut xml = Reader::from_reader(reader);
    let mut buf = Vec::with_capacity(1 << 16);
    let (mut in_page, mut in_title, mut in_ns) = (false, false, false);
    let (mut title, mut ns) = (String::new(), String::new());
    let mut redirect: Option<String> = None;
    let t0 = std::time::Instant::now();
    loop {
        match xml.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.name().as_ref() {
                b"page" => {
                    in_page = true;
                    title.clear();
                    ns.clear();
                    redirect = None;
                }
                b"title" if in_page => in_title = true,
                b"ns" if in_page => in_ns = true,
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
                b"mediawiki" => st.complete = true,
                b"page" if in_page => {
                    in_page = false;
                    st.pages_scanned += 1;
                    if st.pages_scanned % 1_000_000 == 0 {
                        eprintln!(
                            "  {} pages | {} redirects | {:.0}/s",
                            st.pages_scanned,
                            st.redirects,
                            st.pages_scanned as f64 / t0.elapsed().as_secs_f64(),
                        );
                    }
                    if ns == "0" {
                        if let Some(r) = redirect.take() {
                            st.redirects += 1;
                            let to = normalize_title(&r);
                            if !to.is_empty() {
                                redirects.insert(std::mem::take(&mut title), to);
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
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => tracing::warn!("XML parse error at {}: {e}", xml.error_position()),
            _ => {}
        }
        buf.clear();
    }

    eprintln!("  resolving {} redirects", redirects.len());
    let slugs: HashSet<&str> = titles.values().map(String::as_str).collect();
    // alias slug -> (preference, target); see [`alias_pref`]
    let mut rows: HashMap<String, ((bool, usize, String), String)> = HashMap::new();
    for from in redirects.keys() {
        let Some((to, hops)) = resolve_alias(from, &redirects, &slugs) else {
            st.unresolved += 1;
            continue;
        };
        st.resolved += 1;
        st.chained += (hops > 1) as u64;
        let key = lore_core::query_slug(from);
        if key.is_empty() || key == to {
            continue;
        }
        if slugs.contains(key.as_str()) {
            st.shadowed += 1;
            continue;
        }
        let pref = alias_pref(from);
        match rows.get_mut(&key) {
            Some((p, t)) => {
                if *t != to {
                    st.conflicts += 1;
                    if pref < *p {
                        *p = pref;
                        *t = to;
                    }
                }
            }
            None => {
                rows.insert(key, (pref, to));
            }
        }
    }
    let rows: HashMap<String, String> = rows.into_iter().map(|(k, (_, t))| (k, t)).collect();

    let tmp = out.with_extension("db.tmp");
    let _ = std::fs::remove_file(&tmp);
    let conn = Connection::open(&tmp).with_context(|| format!("open {}", tmp.display()))?;
    conn.execute_batch(
        "PRAGMA journal_mode = OFF; PRAGMA synchronous = OFF;
         CREATE TABLE aliases (alias_slug TEXT PRIMARY KEY, slug TEXT NOT NULL) WITHOUT ROWID;
         CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT) WITHOUT ROWID;
         BEGIN;",
    )?;
    {
        let mut sorted: Vec<_> = rows.into_iter().collect();
        sorted.sort_unstable();
        let mut ins = conn.prepare("INSERT INTO aliases VALUES (?1, ?2)")?;
        for (k, v) in &sorted {
            ins.execute(params![k, v])?;
        }
        st.aliases_kept = sorted.len() as u64;
        let mut put = conn.prepare("INSERT INTO meta VALUES (?1, ?2)")?;
        for (k, v) in [
            ("pages_scanned", st.pages_scanned.to_string()),
            ("redirects", st.redirects.to_string()),
            ("resolved", st.resolved.to_string()),
            ("aliases_kept", st.aliases_kept.to_string()),
            ("complete", st.complete.to_string()),
            ("built_at", chrono::Utc::now().to_rfc3339()),
        ] {
            put.execute(params![k, v])?;
        }
    }
    conn.execute_batch("COMMIT")?;
    drop(conn);
    Ok(st)
}

/// Rename the finished temp file into place.
pub fn install(out: &Path) -> Result<()> {
    std::fs::rename(out.with_extension("db.tmp"), out)?;
    Ok(())
}

/// Target title -> claimed slug, directly or through up to 5 redirect hops.
/// The bool says whether a redirect was followed.
fn resolve<'a>(
    target: &str,
    redirects: &HashMap<String, String>,
    claimed: &'a HashMap<String, String>,
) -> Option<(&'a str, bool)> {
    if let Some(s) = claimed.get(target) {
        return Some((s, false));
    }
    let mut cur = target;
    for _ in 0..5 {
        cur = redirects.get(cur)?;
        if let Some(s) = claimed.get(cur) {
            return Some((s, true));
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn process_page(
    slug: &str,
    text: &str,
    st: &mut LinkStats,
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
