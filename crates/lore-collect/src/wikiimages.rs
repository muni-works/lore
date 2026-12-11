//! Article images from the Wikipedia dump (`lore images-build` -> `images.db`).
//!
//! The import stripped every `[[File:…]]`, `<gallery>` and infobox image, and
//! `links.db` keeps only the lead image. This module re-reads the dump, matches
//! pages to lore slugs with the same claim rule as [`crate::wikilinks::build_links`],
//! and records each content image with its caption and where it sat: the
//! section (as the reader's heading id, see [`lore_core::section_id`]) and the
//! index of the paragraph it precedes in that section.
//!
//! Images are hotlinked from Wikimedia at render time; nothing is downloaded.

use std::collections::{HashMap, HashSet};
use std::io::BufRead;
use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::{params, Connection};

/// Most images kept per article.
pub const MAX_PER_ARTICLE: usize = 40;

/// One image in an article.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    /// File name without namespace, spaces not underscores, first letter upper-cased.
    pub file: String,
    /// Plain-text caption ("" when none).
    pub caption: String,
    /// Heading id of the section it sits under ("" = lead, before the first heading).
    pub section: String,
    /// Paragraphs of that section before it (it precedes paragraph `para`).
    pub para: u32,
    /// `thumb` (inline file link), `gallery` (`<gallery>` / multiple-image) or `infobox`.
    pub kind: &'static str,
}

/// Normalise a file reference to its bare name, or `None` if it isn't a picture.
/// Accepts `File:Foo_bar.jpg`, `[[Image:foo.png|…]]`, `foo.svg`.
pub fn normalize_file(v: &str) -> Option<String> {
    let v = v.trim().trim_start_matches("[[").trim();
    let v = v.split(['|', ']', '<', '{', '}', '\n']).next().unwrap_or("").trim();
    let lower = v.to_ascii_lowercase();
    let v = if lower.starts_with("file:") {
        &v[5..]
    } else if lower.starts_with("image:") {
        &v[6..]
    } else {
        v
    };
    let v = v.replace('_', " ");
    let v = v.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = v.to_ascii_lowercase();
    let ok = [".jpg", ".jpeg", ".png", ".svg", ".gif", ".tif", ".tiff", ".webp"]
        .iter()
        .any(|e| lower.ends_with(e) && lower.len() > e.len());
    if !ok || v.contains(':') && !v.contains(' ') && v.starts_with("http") {
        return None;
    }
    let mut cs = v.chars();
    let f = cs.next()?;
    Some(f.to_uppercase().chain(cs).collect())
}

/// Icons, flags, wiki-project logos and other decoration, by name.
fn decorative_name(file: &str) -> bool {
    const PAT: &[&str] = &[
        "flag of", "flag_of", "commons-logo", "wiktionary", "wikiquote", "wikisource", "wikibooks",
        "wikinews", "wikiversity", "wikivoyage", "wikispecies", "wikidata", "wikimedia", "wikipedia-logo",
        "edit-clear", "question book", "ambox", "crystal clear", "nuvola", "disambig", "portal-puzzle",
        "padlock", "folder hexagonal", "speaker icon", "loudspeaker", "sound-icon", "audio a",
        "increase2", "decrease2", "increase", "decrease", "steady", "red pog", "blue pog", "green pog",
        "yes check", "x mark", "check mark", "featured article star", "star full", "star empty",
        "star half", "gnome-", "office-book", "p vip", "red x", "green tick", "symbol ", "symbol_",
        "icon", "emblem-", "searchtool", "lock-", "cscr-featured", "wiki letter", "text document",
        "mergefrom", "split-arrows", "pictogram", "magnifying glass", "info sign", "rpo ", "osm ",
        "blank.png", "blank.gif", "transparent.", "spacer.", "pixel.", "1x1.",
    ];
    let l = file.to_lowercase();
    l.starts_with("symbol") || PAT.iter().any(|p| l.contains(p))
}

/// File-link options, i.e. any param that is not the caption.
fn is_option(p: &str) -> bool {
    let p = p.trim();
    let l = p.to_ascii_lowercase();
    const WORDS: &[&str] = &[
        "thumb", "thumbnail", "frame", "framed", "frameless", "border", "left", "right", "center",
        "centre", "none", "baseline", "middle", "sub", "super", "top", "text-top", "bottom",
        "text-bottom", "upright",
    ];
    const KEYS: &[&str] = &[
        "alt", "link", "class", "lang", "page", "thumbtime", "start", "end", "upright", "thumb",
        "thumbnail", "loop", "muted", "border",
    ];
    if WORDS.contains(&l.as_str()) || px_size(&l).is_some() {
        return true;
    }
    if let Some((k, _)) = l.split_once('=') {
        return KEYS.contains(&k.trim());
    }
    l.starts_with("upright ")
}

/// `220px`, `x40px`, `100x80px` -> (width, height).
fn px_size(l: &str) -> Option<(Option<u32>, Option<u32>)> {
    let n = l.trim().strip_suffix("px")?.trim();
    let (w, h) = match n.split_once('x') {
        Some((w, h)) => (w.trim(), h.trim()),
        None => (n, ""),
    };
    let w = if w.is_empty() { None } else { Some(w.parse().ok()?) };
    let h = if h.is_empty() { None } else { Some(h.parse().ok()?) };
    (w.is_some() || h.is_some()).then_some((w, h))
}

/// True when the options make it an icon: a size of 50px or less, or a tiny `upright`.
fn tiny(params: &[&str]) -> bool {
    params.iter().any(|p| {
        let l = p.trim().to_ascii_lowercase();
        if let Some((w, h)) = px_size(&l) {
            return w.is_some_and(|w| w <= 50) || h.is_some_and(|h| h <= 50);
        }
        let up = l.strip_prefix("upright").map(|r| r.trim_start_matches(['=', ' ']).trim());
        matches!(up.and_then(|v| v.parse::<f32>().ok()), Some(f) if f < 0.3)
    })
}

/// Drop `<ref>…</ref>` and `<ref …/>` from a fragment.
fn drop_refs(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    loop {
        let lower = rest.to_ascii_lowercase();
        let Some(i) = lower.find("<ref") else { break };
        out.push_str(&rest[..i]);
        let after = &lower[i..];
        let Some(gt) = after.find('>') else { rest = ""; break };
        if after[..gt].ends_with('/') {
            rest = &rest[i + gt + 1..];
            continue;
        }
        match after.find("</ref>") {
            Some(e) => rest = &rest[i + e + 6..],
            None => { rest = ""; break; }
        }
    }
    out.push_str(rest);
    out
}

/// Wikitext caption to plain text. Unlike the body stripper this keeps real
/// apostrophes (it removes only `''` / `'''` markup).
pub fn plain_caption(s: &str) -> String {
    const APOS: char = '\u{E000}';
    let s = drop_refs(s).replace("'''", "").replace("''", "").replace('\'', &APOS.to_string());
    let s = s.replace("<br>", " ").replace("<br/>", " ").replace("<br />", " ");
    let (body, _) = crate::wikilinks::strip_with_links(&s);
    let body = body.replace(APOS, "'").replace("&nbsp;", " ");
    let t = body.split_whitespace().collect::<Vec<_>>().join(" ");
    let t = t.trim().trim_end_matches([',', ';']).trim();
    t.chars().take(600).collect()
}

/// Top-level `|` split, ignoring pipes inside [[..]] / {{..}}.
fn split_top(s: &str) -> Vec<&str> {
    let (mut depth, mut last, mut out) = (0i32, 0usize, Vec::new());
    for (k, b) in s.bytes().enumerate() {
        match b {
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth -= 1,
            b'|' if depth <= 0 => {
                out.push(&s[last..k]);
                last = k + 1;
            }
            _ => {}
        }
    }
    out.push(&s[last..]);
    out
}

/// Byte offset just past the `close` that balances the opener at `start`
/// (`start` points at the first char of a `{{` or `[[`).
fn balanced(b: &[u8], start: usize, open: u8, close: u8) -> usize {
    let mut depth = 0i32;
    let mut k = start;
    while k < b.len() {
        if b[k] == open && b.get(k + 1) == Some(&open) {
            depth += 1;
            k += 2;
            continue;
        }
        if b[k] == close && b.get(k + 1) == Some(&close) {
            depth -= 1;
            k += 2;
            if depth == 0 {
                return k;
            }
            continue;
        }
        k += 1;
    }
    b.len()
}

/// Heading lines with the same rule as [`crate::wikilinks::extract_sections`]:
/// (line start, line end, heading id). Ids are de-duplicated with `-2`, `-3`
/// in order, as the reader does.
pub fn heading_spans(text: &str) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let mut used = HashSet::new();
    let mut off = 0;
    for line in text.split_inclusive('\n') {
        let start = off;
        off += line.len();
        let l = line.trim();
        if !l.starts_with("==") || !l.ends_with("==") || l.len() < 5 {
            continue;
        }
        let lead = l.chars().take_while(|&c| c == '=').count();
        let trail = l.chars().rev().take_while(|&c| c == '=').count();
        let level = lead.min(trail);
        if 2 * level >= l.len() {
            continue;
        }
        let inner = &l[level..l.len() - level];
        let (title, _) = crate::wikilinks::strip_with_links(inner.trim());
        let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
        if title.is_empty() {
            continue;
        }
        out.push((start, off, unique_id(&mut used, &title)));
    }
    out
}

/// [`lore_core::section_id`], suffixed `-2`, `-3`… when already used.
pub fn unique_id(used: &mut HashSet<String>, title: &str) -> String {
    let base = lore_core::section_id(title);
    let mut id = base.clone();
    let mut k = 2;
    while !used.insert(id.clone()) {
        id = format!("{base}-{k}");
        k += 1;
    }
    id
}

/// Paragraphs the stored body would have from this stretch of wikitext.
pub fn count_paras(chunk: &str) -> u32 {
    let chunk = drop_galleries(chunk);
    let s = crate::clean::clean_text(&crate::wikipedia::strip_wikitext(&chunk));
    s.split("\n\n").filter(|p| p.chars().any(char::is_alphanumeric)).count() as u32
}

/// `<gallery>` contents never reached the stored body.
fn drop_galleries(s: &str) -> std::borrow::Cow<'_, str> {
    let lower = s.to_ascii_lowercase();
    if !lower.contains("<gallery") {
        return s.into();
    }
    let mut out = String::with_capacity(s.len());
    let mut at = 0;
    while let Some(i) = lower[at..].find("<gallery").map(|i| at + i) {
        out.push_str(&s[at..i]);
        at = match lower[i..].find("</gallery") {
            Some(e) => lower[i + e..].find('>').map(|g| i + e + g + 1).unwrap_or(s.len()),
            None => s.len(),
        };
    }
    out.push_str(&s[at..]);
    out.into()
}

/// Infobox image params and the param holding each one's caption.
fn caption_key(key: &str) -> Vec<String> {
    let mut v = vec![format!("{key}_caption"), format!("{key} caption")];
    if key.starts_with("image") {
        let n = key.trim_start_matches("image").trim_start_matches(['_', ' ']);
        v.push(format!("caption{n}"));
        v.push(format!("image_caption{n}"));
        v.push(format!("imagecaption{n}"));
    }
    if key == "image" || key == "photo" || key == "image_name" || key == "image_file" {
        v.extend(["caption".into(), "image_caption".into(), "imagecaption".into()]);
    }
    if key.contains("map") {
        v.extend(["map_caption".into(), "mapcaption".into()]);
    }
    v
}

fn is_image_key(k: &str) -> bool {
    let k = k.trim_end_matches(|c: char| c.is_ascii_digit());
    matches!(
        k,
        "image" | "image_name" | "image_file" | "imagefile" | "img" | "photo" | "logo" | "map"
            | "image_map" | "map_image" | "mapimage" | "image_skyline" | "skyline" | "image_logo"
            | "image_seal" | "seal" | "insignia" | "image_photo" | "picture" | "image_plan"
            | "plan" | "diagram" | "structure" | "image_diagram" | "image_alt_name"
    )
}

/// `key = value` pairs of a template body (first part is the name).
fn template_params(body: &str) -> Vec<(String, &str)> {
    split_top(body)
        .into_iter()
        .skip(1)
        .filter_map(|p| {
            let (k, v) = p.split_once('=')?;
            Some((k.trim().to_ascii_lowercase(), v.trim()))
        })
        .collect()
}

/// Every content image of a page, in order, filtered, de-duplicated, capped.
pub fn extract_images(text: &str) -> Vec<Image> {
    let heads = heading_spans(text);
    let b = text.as_bytes();
    let lower = text.to_ascii_lowercase();
    let lb = lower.as_bytes();
    // (byte position, file, caption, kind, tiny)
    let mut raw: Vec<(usize, String, String, &'static str)> = Vec::new();

    let mut k = 0;
    let mut depth = 0i32;
    while k < b.len() {
        // comments
        if lb[k..].starts_with(b"<!--") {
            k = lower[k..].find("-->").map(|e| k + e + 3).unwrap_or(b.len());
            continue;
        }
        if lb[k..].starts_with(b"<gallery") {
            let open_end = lower[k..].find('>').map(|e| k + e + 1).unwrap_or(b.len());
            let end = lower[open_end..].find("</gallery").map(|e| open_end + e).unwrap_or(b.len());
            if depth == 0 {
                for line in text[open_end..end].lines() {
                    let parts = split_top(line);
                    let Some(f) = parts.first().and_then(|f| normalize_file(f)) else { continue };
                    if tiny(&parts[1..]) {
                        continue;
                    }
                    let cap = parts[1..].iter().rev().find(|p| !is_option(p)).map(|c| plain_caption(c)).unwrap_or_default();
                    raw.push((k, f, cap, "gallery"));
                }
            }
            k = end.max(open_end);
            continue;
        }
        if b[k] == b'{' && b.get(k + 1) == Some(&b'{') {
            let name: String = lower[k + 2..].chars().take(40).take_while(|&c| c != '|' && c != '}' && c != '\n').collect();
            let name = name.trim().replace('_', " ");
            let infobox = name.starts_with("infobox") || name.starts_with("taxobox") || name.starts_with("automatic taxobox")
                || name.starts_with("speciesbox");
            let multi = name.starts_with("multiple image") || name.starts_with("double image") || name.starts_with("triple image");
            if depth == 0 && (infobox || multi) {
                let end = balanced(b, k, b'{', b'}');
                let body = &text[k + 2..end.saturating_sub(2).max(k + 2)];
                let ps = template_params(body);
                let get = |key: &str| ps.iter().find(|(kk, _)| kk == key).map(|(_, v)| *v);
                for (key, v) in &ps {
                    let ok = if infobox { is_image_key(key) } else { key.starts_with("image") && key[5..].chars().all(|c| c.is_ascii_digit()) };
                    if !ok {
                        continue;
                    }
                    // a nested [[File:…|…]] value keeps its own size options
                    let inner_params: Vec<&str> = if v.trim_start().starts_with("[[") {
                        split_top(v.trim().trim_start_matches("[[").trim_end_matches("]]")).into_iter().skip(1).collect()
                    } else {
                        vec![]
                    };
                    let Some(f) = normalize_file(v) else { continue };
                    if tiny(&inner_params) {
                        continue;
                    }
                    let cap = if infobox {
                        caption_key(key).iter().find_map(|ck| get(ck)).map(plain_caption).unwrap_or_default()
                    } else {
                        let n = &key[5..];
                        get(&format!("caption{n}")).map(plain_caption).unwrap_or_default()
                    };
                    raw.push((k, f, cap, if infobox { "infobox" } else { "gallery" }));
                }
                k = end;
                continue;
            }
            depth += 1;
            k += 2;
            continue;
        }
        if b[k] == b'}' && b.get(k + 1) == Some(&b'}') {
            depth = (depth - 1).max(0);
            k += 2;
            continue;
        }
        if b[k] == b'[' && b.get(k + 1) == Some(&b'[') {
            let rest = &lb[k + 2..];
            let rest = &rest[rest.iter().take_while(|c| **c == b' ' || **c == b':').count()..];
            if rest.starts_with(b"file:") || rest.starts_with(b"image:") {
                let end = balanced(b, k, b'[', b']');
                if depth == 0 {
                    let inner = &text[k + 2..end.saturating_sub(2).max(k + 2)];
                    let parts = split_top(inner);
                    if let Some(f) = normalize_file(parts[0].trim_start_matches([' ', ':'])) {
                        if !tiny(&parts[1..]) {
                            let cap = parts[1..].iter().rev().find(|p| !is_option(p)).map(|c| plain_caption(c)).unwrap_or_default();
                            raw.push((k, f, cap, "thumb"));
                        }
                    }
                }
                k = end;
                continue;
            }
        }
        k += 1;
    }

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (pos, file, caption, kind) in raw {
        if decorative_name(&file) || !seen.insert(file.clone()) {
            continue;
        }
        let (section, para) = match heads.iter().rposition(|h| h.0 <= pos) {
            Some(i) => (heads[i].2.clone(), count_paras(&text[heads[i].1..pos.max(heads[i].1)])),
            None if kind == "infobox" => (String::new(), 0),
            None => (String::new(), count_paras(&text[..pos])),
        };
        out.push(Image { file, caption, section, para, kind });
        if out.len() >= MAX_PER_ARTICLE {
            break;
        }
    }
    out
}

/// Counters reported at the end of an images build.
#[derive(Debug, Default, Clone)]
pub struct ImageStats {
    pub pages_scanned: u64,
    pub sources_matched: u64,
    pub sources_rejected: u64,
    pub sources_missing: u64,
    pub articles_with_images: u64,
    pub images: u64,
    pub thumb: u64,
    pub gallery: u64,
    pub infobox: u64,
    pub in_lead: u64,
    pub capped: u64,
    pub failed: u64,
    pub complete: bool,
}

/// Stream a dump and call `f(slug, wikitext)` for every page lore imported,
/// claimed by slug exactly as [`crate::wikilinks::build_links`] does.
/// Returns (pages scanned, matched, rejected, dump complete).
pub fn for_each_source(
    reader: impl BufRead,
    titles: &HashMap<String, String>,
    limit_pages: Option<u64>,
    mut f: impl FnMut(&str, &str) -> Result<()>,
) -> Result<(u64, u64, u64, bool)> {
    use quick_xml::events::Event;
    use quick_xml::Reader;

    let slugs: HashSet<&str> = titles.values().map(String::as_str).collect();
    let mut claimed_slugs: HashSet<String> = HashSet::new();
    let (mut scanned, mut matched, mut rejected, mut complete) = (0u64, 0u64, 0u64, false);
    let mut xml = Reader::from_reader(reader);
    let mut buf = Vec::with_capacity(1 << 16);
    let (mut in_page, mut in_title, mut in_ns, mut in_text) = (false, false, false, false);
    let (mut title, mut ns, mut text, mut page_slug) = (String::new(), String::new(), String::new(), String::new());
    let mut redirect = false;
    let mut want_text = false;
    let t0 = std::time::Instant::now();
    loop {
        match xml.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.name().as_ref() {
                b"page" => {
                    in_page = true;
                    title.clear();
                    ns.clear();
                    text.clear();
                    redirect = false;
                    want_text = false;
                }
                b"title" if in_page => in_title = true,
                b"ns" if in_page => in_ns = true,
                b"text" if in_page => {
                    in_text = true;
                    want_text = false;
                    if ns == "0" && !redirect {
                        page_slug = crate::clean::make_slug(&title, 80);
                        want_text = !page_slug.is_empty() && slugs.contains(page_slug.as_str())
                            && !claimed_slugs.contains(&page_slug);
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(e)) if in_page && e.name().as_ref() == b"redirect" => redirect = true,
            Ok(Event::End(e)) => match e.name().as_ref() {
                b"title" => in_title = false,
                b"ns" => in_ns = false,
                b"text" => in_text = false,
                b"mediawiki" => complete = true,
                b"page" if in_page => {
                    in_page = false;
                    scanned += 1;
                    if scanned % 500_000 == 0 {
                        eprintln!("  {scanned} pages | {matched} sources | {:.0}/s", scanned as f64 / t0.elapsed().as_secs_f64());
                    }
                    if ns == "0" && !redirect && want_text {
                        let exact = titles.get(&title) == Some(&page_slug);
                        let passes = exact
                            || crate::clean::clean_text(&crate::wikipedia::strip_wikitext(&text)).len() >= 200;
                        if passes {
                            claimed_slugs.insert(page_slug.clone());
                            matched += 1;
                            f(&page_slug, &text)?;
                        } else {
                            rejected += 1;
                        }
                    }
                    if limit_pages.is_some_and(|m| scanned >= m) {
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
            Err(e) => tracing::warn!("XML parse error at {}: {e}", xml.error_position()),
            _ => {}
        }
        buf.clear();
    }
    Ok((scanned, matched, rejected, complete))
}

/// Stream a MediaWiki XML dump and write `images.db` to `<out>.tmp`
/// (install with [`crate::wikilinks::install`]).
pub fn build_images(
    reader: impl BufRead,
    titles: &HashMap<String, String>,
    out: &Path,
    limit_pages: Option<u64>,
) -> Result<ImageStats> {
    let tmp = out.with_extension("db.tmp");
    let _ = std::fs::remove_file(&tmp);
    let conn = Connection::open(&tmp).with_context(|| format!("open {}", tmp.display()))?;
    conn.execute_batch(
        "PRAGMA journal_mode = OFF; PRAGMA synchronous = OFF;
         CREATE TABLE images (slug TEXT NOT NULL, ord INTEGER NOT NULL, file TEXT NOT NULL, caption TEXT NOT NULL,
                              section TEXT NOT NULL, para INTEGER NOT NULL, kind TEXT NOT NULL,
                              PRIMARY KEY (slug, ord)) WITHOUT ROWID;
         CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT) WITHOUT ROWID;
         BEGIN;",
    )?;
    let mut st = ImageStats::default();
    let started = chrono::Utc::now();
    {
        let mut ins = conn.prepare("INSERT INTO images VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")?;
        let mut n = 0u64;
        let debug = std::env::var_os("LORE_IMAGES_DEBUG").is_some();
        let (scanned, matched, rejected, complete) = for_each_source(reader, titles, limit_pages, |slug, text| {
            n += 1;
            let imgs = match std::panic::catch_unwind(|| extract_images(text)) {
                Ok(v) => v,
                Err(_) => {
                    st.failed += 1;
                    eprintln!("  images failed on {slug}");
                    return Ok(());
                }
            };
            st.articles_with_images += (!imgs.is_empty()) as u64;
            st.capped += (imgs.len() >= MAX_PER_ARTICLE) as u64;
            for (i, im) in imgs.iter().enumerate() {
                st.images += 1;
                match im.kind {
                    "thumb" => st.thumb += 1,
                    "gallery" => st.gallery += 1,
                    _ => st.infobox += 1,
                }
                st.in_lead += im.section.is_empty() as u64;
                ins.execute(params![slug, i as i64, im.file, im.caption, im.section, im.para, im.kind])?;
            }
            if debug {
                let hs = heading_spans(text);
                for (i, h) in hs.iter().enumerate() {
                    let end = hs.get(i + 1).map(|n| n.0).unwrap_or(text.len());
                    eprintln!("PARAS\t{slug}\t{}\t{}", h.2, count_paras(&text[h.1..end]));
                }
            }
            if n % 20_000 == 0 {
                conn.execute_batch("COMMIT; BEGIN")?;
            }
            Ok(())
        })?;
        st.pages_scanned = scanned;
        st.sources_matched = matched;
        st.sources_rejected = rejected;
        st.complete = complete;
    }
    let slugs: HashSet<&str> = titles.values().map(String::as_str).collect();
    st.sources_missing = (slugs.len() as u64).saturating_sub(st.sources_matched);
    let mut put = conn.prepare("INSERT INTO meta VALUES (?1, ?2)")?;
    for (k, v) in [
        ("pages_scanned", st.pages_scanned.to_string()),
        ("sources_matched", st.sources_matched.to_string()),
        ("articles_with_images", st.articles_with_images.to_string()),
        ("images", st.images.to_string()),
        ("thumb", st.thumb.to_string()),
        ("gallery", st.gallery.to_string()),
        ("infobox", st.infobox.to_string()),
        ("complete", st.complete.to_string()),
        ("started_at", started.to_rfc3339()),
        ("built_at", chrono::Utc::now().to_rfc3339()),
    ] {
        put.execute(params![k, v])?;
    }
    drop(put);
    conn.execute_batch("COMMIT")?;
    drop(conn);
    Ok(st)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "{{Infobox planet\n| name = Jupiter\n| image = Jupiter_New_Horizons.jpg\n| caption = Jupiter in '''2019'''\n| symbol = [[File:Jupiter symbol.svg|25px]]\n}}\n\
[[File:Flag of France.svg|thumb|A flag]]\n\
'''Jupiter''' is a planet.\n\nSecond lead paragraph.\n\n\
== Name ==\n[[File:Jupiter_statue.jpg|thumb|upright=0.8|The god [[Jupiter (god)|Jupiter]]'s statue<ref>cite</ref>]]\nFirst para.\n\nSecond para.\n\
[[File:Tiny.png|20px]]\n[[Image:Rings.png|left|x20px|tiny]]\n\nThird para.\n[[File:Mid.jpg|thumb|After two]]\n\n\
=== Name ===\n<gallery>\nFile:A.jpg|Gallery ''A''\nB.png\nFile:Jupiter_statue.jpg|dup\nFile:Commons-logo.svg|logo\n</gallery>\n\
{{multiple image|image1=M1.jpg|caption1=One|image2=M2.jpg}}\n\
<!-- [[File:Hidden.jpg|thumb]] -->\n{{Sidebar|image=[[File:InTemplate.jpg]]}}\n";

    #[test]
    fn extracts_kinds_captions_and_places() {
        let v = extract_images(PAGE);
        let got: Vec<(&str, &str, &str, u32, &str)> =
            v.iter().map(|i| (i.file.as_str(), i.caption.as_str(), i.section.as_str(), i.para, i.kind)).collect();
        assert_eq!(
            got,
            vec![
                ("Jupiter New Horizons.jpg", "Jupiter in 2019", "", 0, "infobox"),
                ("Jupiter statue.jpg", "The god Jupiter's statue", "name", 0, "thumb"),
                ("Mid.jpg", "After two", "name", 3, "thumb"),
                ("A.jpg", "Gallery A", "name-2", 0, "gallery"),
                ("B.png", "", "name-2", 0, "gallery"),
                ("M1.jpg", "One", "name-2", 0, "gallery"),
                ("M2.jpg", "", "name-2", 0, "gallery"),
            ]
        );
    }

    #[test]
    fn normalizes_files() {
        assert_eq!(normalize_file("File:foo_bar.JPG").as_deref(), Some("Foo bar.JPG"));
        assert_eq!(normalize_file("[[image: x.png|thumb]]").as_deref(), Some("X.png"));
        assert_eq!(normalize_file("Foo.ogg"), None);
        assert_eq!(normalize_file(""), None);
    }

    #[test]
    fn filters_icons() {
        assert!(tiny(&["x20px"]));
        assert!(tiny(&["40px"]));
        assert!(tiny(&["upright=0.2"]));
        assert!(!tiny(&["thumb", "220px", "upright=1.2"]));
        assert!(decorative_name("Flag of Germany.svg"));
        assert!(decorative_name("Symbol support vote.svg"));
        assert!(!decorative_name("Eiffel Tower.jpg"));
    }

    #[test]
    fn captions_are_plain() {
        assert_eq!(plain_caption("[[Paris|The city]]'s '''tower''', {{circa}} 1900<ref name=a/>"), "The city's tower, c. 1900");
    }

    #[test]
    fn capped_per_article() {
        let t: String = (0..60).map(|i| format!("[[File:P{i}.jpg|thumb|c]]\n\n")).collect();
        assert_eq!(extract_images(&t).len(), MAX_PER_ARTICLE);
    }

    #[test]
    fn heading_ids_match_section_table() {
        let t = "== A's B ==\nx\n== A's B ==\n=== C ===\n";
        let ids: Vec<String> = heading_spans(t).into_iter().map(|h| h.2).collect();
        assert_eq!(ids, vec!["as-b", "as-b-2", "c"]);
        let secs = crate::wikilinks::extract_sections(t);
        assert_eq!(secs.len(), ids.len());
    }
}
