//! Wikibooks from the `enwikibooks-*-pages-articles.xml` dump. Pages in the
//! main namespace are grouped into books by their `Book/Chapter/...` title
//! path. Wikitext goes through lore's stripper; `<math>` is kept as LaTeX
//! (`$…$`, `$$…$$` for display) by rewriting it to `<nowiki>` first, which the
//! stripper passes through verbatim.

use std::collections::HashMap;
use std::io::BufRead;

use anyhow::Result;
use quick_xml::events::Event;
use quick_xml::Reader;

use super::{BuildStats, Section};
use crate::wikitext;

/// One page of the dump that passed the filters.
pub struct Page {
    pub title: String,
    pub text: String,
}

/// Stream main-namespace, non-redirect pages from a dump.
pub fn for_each_page(reader: impl BufRead, mut f: impl FnMut(Page) -> Result<()>) -> Result<()> {
    let mut xml = Reader::from_reader(reader);
    let mut buf = Vec::new();
    let (mut title, mut ns, mut text, mut redirect) = (String::new(), String::new(), String::new(), false);
    let mut field: Option<&'static str> = None;
    loop {
        match xml.read_event_into(&mut buf)? {
            Event::Start(e) => match e.name().as_ref() {
                b"page" => {
                    title.clear();
                    ns.clear();
                    text.clear();
                    redirect = false;
                }
                b"title" => field = Some("title"),
                b"ns" => field = Some("ns"),
                b"text" => field = Some("text"),
                _ => {}
            },
            Event::Empty(e) => {
                if e.name().as_ref() == b"redirect" {
                    redirect = true;
                }
            }
            Event::Text(t) => {
                if let Some(fl) = field {
                    let s = t.unescape()?;
                    match fl {
                        "title" => title.push_str(&s),
                        "ns" => ns.push_str(&s),
                        _ => text.push_str(&s),
                    }
                }
            }
            Event::End(e) => {
                match e.name().as_ref() {
                    b"page" => {
                        if ns.trim() == "0" && !redirect && !text.trim_start().to_ascii_lowercase().starts_with("#redirect") {
                            f(Page { title: std::mem::take(&mut title), text: std::mem::take(&mut text) })?;
                        }
                    }
                    _ => {}
                }
                field = None;
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

/// Rewrite `<math>…</math>` to `<nowiki>$…$</nowiki>` (display → `$$…$$` on
/// its own line). Returns (text, converted, failed). An unclosed `<math>` is
/// counted as failed and left for the stripper.
pub fn protect_math(src: &str) -> (String, u64, u64) {
    let mut out = String::with_capacity(src.len());
    let (mut ok, mut failed) = (0u64, 0u64);
    let lower = src.to_ascii_lowercase();
    let mut i = 0;
    while let Some(off) = lower[i..].find("<math") {
        let start = i + off;
        // must be `<math>` or `<math ` (not `<mathx`)
        let after = lower.as_bytes().get(start + 5).copied();
        if !matches!(after, Some(b'>') | Some(b' ') | Some(b'\t') | Some(b'\n')) {
            out.push_str(&src[i..start + 5]);
            i = start + 5;
            continue;
        }
        let Some(gt) = lower[start..].find('>') else { break };
        let open = &lower[start..start + gt + 1];
        let body_start = start + gt + 1;
        let Some(close_off) = lower[body_start..].find("</math") else {
            failed += 1;
            break;
        };
        let body_end = body_start + close_off;
        let close_end = lower[body_end..].find('>').map(|g| body_end + g + 1).unwrap_or(lower.len());
        let tex = src[body_start..body_end].trim();
        // display: explicit attribute, or the formula alone on its line (":<math>…</math>")
        let line_start = src[..start].rfind('\n').map(|p| p + 1).unwrap_or(0);
        let line_end = src[close_end..].find('\n').map(|p| close_end + p).unwrap_or(src.len());
        let before = src[line_start..start].trim_matches(|c: char| c == ':' || c.is_whitespace());
        let after_s = src[close_end..line_end].trim_matches(|c: char| c.is_whitespace() || matches!(c, '.' | ',' | ';'));
        let display = open.contains("block") || (before.is_empty() && after_s.is_empty());
        out.push_str(&src[i..start]);
        if tex.is_empty() {
            failed += 1;
        } else {
            ok += 1;
            // nowiki content is entity-decoded by the stripper; escape '<' etc. stay as-is.
            let tex = tex.replace("</nowiki", "<\\/nowiki").split_whitespace().collect::<Vec<_>>().join(" ");
            if display {
                out.push_str(&format!("\n<nowiki>$${tex}$$</nowiki>\n"));
            } else {
                out.push_str(&format!("<nowiki>${tex}$</nowiki>"));
            }
        }
        i = close_end;
    }
    out.push_str(&src[i..]);
    (out, ok, failed)
}

/// Heuristic subject from the book title (and an optional `{{Subjects|…}}`
/// or `{{Shelves|…}}` template on the book's root page).
pub fn subject_for(book: &str, root_tpl: Option<&str>) -> String {
    if let Some(s) = root_tpl {
        let s = s.trim().to_ascii_lowercase();
        if !s.is_empty() {
            return s;
        }
    }
    let t = book.to_ascii_lowercase();
    const MAP: &[(&[&str], &str)] = &[
        (&["calculus", "algebra", "geometry", "trigonometry", "mathemat", "topology", "number theory", "probability", "linear", "differential equations", "analysis", "logic"], "mathematics"),
        (&["statistic"], "statistics"),
        (&["physics", "mechanics", "electro", "quantum", "relativity", "optics", "thermodynamics"], "physics"),
        (&["chemistry", "chemical"], "chemistry"),
        (&["biology", "anatomy", "genetics", "cell", "botany", "zoology", "microbio", "ecology", "biochem"], "biology"),
        (&["astronomy", "cosmology"], "astronomy"),
        (&["programming", "python", "java", "c++", "c sharp", "haskell", "javascript", "perl", "ruby", "rust", "sql", "linux", "unix", "computer", "algorithm", "software", "fortran", "lisp", "php", "x86", "assembly", "latex", "git", "bash", "ada ", "opengl", "blender"], "computer science"),
        (&["engineering", "electronics", "circuit", "control systems", "signal"], "engineering"),
        (&["history", "war"], "history"),
        (&["economics", "accounting", "finance", "business", "management", "marketing"], "economics & business"),
        (&["philosophy", "ethics"], "philosophy"),
        (&["psycholog"], "psychology"),
        (&["medic", "health", "nursing", "first aid", "pharmac"], "health"),
        (&["german", "french", "spanish", "italian", "latin", "japanese", "chinese", "russian", "korean", "arabic", "hebrew", "greek", "portuguese", "dutch", "swedish", "esperanto", "language", "grammar", "hindi", "irish", "welsh", "turkish", "polish"], "languages"),
        (&["music", "guitar", "piano"], "music"),
        (&["chess", "go ", "game"], "games"),
        (&["law", "legal"], "law"),
        (&["geography", "geology", "climate", "earth"], "earth science"),
    ];
    for (keys, subj) in MAP {
        if keys.iter().any(|k| t.contains(k)) {
            return subj.to_string();
        }
    }
    "general".into()
}

/// Heuristic level from the book title.
pub fn level_for(book: &str) -> &'static str {
    let t = book.to_ascii_lowercase();
    if ["advanced", "graduate", "topology", "abstract algebra", "measure theory", "quantum field", "general relativity", "functional analysis", "category theory", "algebraic"]
        .iter()
        .any(|k| t.contains(k))
    {
        "advanced"
    } else if ["introduct", "beginner", "basic", "elementary", "primer", "for dummies", "101", "fundamentals", "first", "simple", "high school", "for kids", "getting started"]
        .iter()
        .any(|k| t.contains(k))
    {
        "intro"
    } else {
        "intermediate"
    }
}

/// `{{Subjects|A|B}}` / `{{Shelves|A}}` first argument, if any.
fn root_subject(wikitext: &str) -> Option<String> {
    let low = wikitext.to_ascii_lowercase();
    for tag in ["{{subjects|", "{{subject|", "{{shelves|", "{{shelf|"] {
        if let Some(p) = low.find(tag) {
            let rest = &wikitext[p + tag.len()..];
            let end = rest.find(|c| c == '|' || c == '}').unwrap_or(rest.len());
            let s = rest[..end].trim();
            if !s.is_empty() && !s.contains('=') {
                return Some(s.to_string());
            }
        }
    }
    None
}

/// Order of subpages as linked from the book root page.
fn link_order(book: &str, wikitext: &str) -> HashMap<String, usize> {
    let mut order = HashMap::new();
    let mut rest = wikitext;
    let mut n = 0;
    while let Some(p) = rest.find("[[") {
        rest = &rest[p + 2..];
        let end = rest.find("]]").unwrap_or(rest.len());
        let target = rest[..end].split('|').next().unwrap_or("").trim();
        let full = if let Some(rel) = target.strip_prefix('/') {
            format!("{book}/{}", rel.trim_end_matches('/'))
        } else {
            target.replace('_', " ")
        };
        if full.starts_with(&format!("{book}/")) {
            order.entry(full).or_insert_with(|| {
                n += 1;
                n
            });
        }
    }
    order
}

/// Build Wikibooks sections. Two passes over the dump: the first collects
/// root pages (subject template, chapter order) and how many qualifying
/// subpages each book has; the second emits.
pub fn build(
    open: impl Fn() -> Result<Box<dyn BufRead>>,
    min_chars: usize,
    min_pages: usize,
    stats: &mut BuildStats,
    mut emit: impl FnMut(Section) -> Result<()>,
) -> Result<()> {
    // pass 1
    let mut roots: HashMap<String, (Option<String>, HashMap<String, usize>)> = HashMap::new();
    let mut counts: HashMap<String, usize> = HashMap::new();
    for_each_page(open()?, |p| {
        match p.title.split_once('/') {
            None => {
                let subj = root_subject(&p.text);
                let order = link_order(&p.title, &p.text);
                roots.insert(p.title, (subj, order));
            }
            Some((book, _)) => {
                if p.text.len() >= min_chars {
                    *counts.entry(book.to_string()).or_default() += 1;
                }
            }
        }
        Ok(())
    })?;

    // pass 2
    let mut seen_books: HashMap<String, ()> = HashMap::new();
    let mut fallback_ord: HashMap<String, usize> = HashMap::new();
    for_each_page(open()?, |p| {
        let Some((book, rest)) = p.title.split_once('/') else { return Ok(()) };
        if counts.get(book).copied().unwrap_or(0) < min_pages || p.text.len() < min_chars {
            if counts.get(book).copied().unwrap_or(0) > 0 {
                stats.stubs_skipped += 1;
            }
            return Ok(());
        }
        let (text, ok, failed) = protect_math(&p.text);
        let body = wikitext::strip(&text);
        if body.len() < min_chars / 2 {
            stats.stubs_skipped += 1;
            return Ok(());
        }
        stats.math_ok += ok;
        stats.math_failed += failed;
        if seen_books.insert(book.to_string(), ()).is_none() {
            stats.books += 1;
        }
        let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
        let section = parts.last().copied().unwrap_or(rest).to_string();
        let chapter = if parts.len() > 1 { parts[..parts.len() - 1].join(" / ") } else { section.clone() };
        let root = roots.get(book);
        let ord = root
            .and_then(|(_, o)| {
                // order by the first-level path (chapter) if the page itself is not linked
                o.get(&p.title).or_else(|| o.get(&format!("{book}/{}", parts.first().unwrap_or(&""))))
            })
            .map(|n| *n as i64 * 1000)
            .unwrap_or_else(|| {
                let f = fallback_ord.entry(book.to_string()).or_insert(0);
                *f += 1;
                1_000_000 + *f as i64
            });
        emit(Section {
            source: "wikibooks",
            book: book.to_string(),
            chapter,
            section,
            ord,
            subject: subject_for(book, root.and_then(|(s, _)| s.as_deref())),
            level: level_for(book).to_string(),
            license: lore_core::license::CC_BY_SA_4.to_string(),
            url: format!("https://en.wikibooks.org/wiki/{}", p.title.replace(' ', "_")),
            key: p.title.clone(),
            body,
        })
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn math_inline_and_display() {
        let (s, ok, bad) = protect_math("energy <math>E = mc^2</math>, where\n:<math>F=ma</math>\nend");
        assert_eq!((ok, bad), (2, 0));
        assert!(s.contains("<nowiki>$E = mc^2$</nowiki>"), "{s}");
        assert!(s.contains("<nowiki>$$F=ma$$</nowiki>"), "{s}");
        let stripped = wikitext::strip(&s);
        assert!(stripped.contains("$E = mc^2$"), "{stripped}");
        assert!(stripped.contains("$$F=ma$$"), "{stripped}");
    }

    #[test]
    fn math_entities_decoded() {
        let (s, _, _) = protect_math("x <math>a &lt; b</math> y");
        assert!(wikitext::strip(&s).contains("$a < b$"));
    }

    #[test]
    fn unclosed_math_counted() {
        let (_, ok, bad) = protect_math("x <math>a + b");
        assert_eq!((ok, bad), (0, 1));
    }

    #[test]
    fn heuristics() {
        assert_eq!(subject_for("Calculus", None), "mathematics");
        assert_eq!(level_for("Introduction to Chemistry"), "intro");
        assert_eq!(level_for("General Topology"), "advanced");
        let o = link_order("Calculus", "* [[/Limits/]]\n* [[Calculus/Derivatives|Derivatives]]");
        assert_eq!(o.get("Calculus/Limits"), Some(&1));
        assert_eq!(o.get("Calculus/Derivatives"), Some(&2));
    }
}
