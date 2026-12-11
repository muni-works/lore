//! OpenStax books from their GitHub CNXML repos (`openstax/osbooks-*`):
//! `collections/*.collection.xml` gives the book tree, `modules/*/index.cnxml`
//! the sections. One article per module, math kept as LaTeX.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use roxmltree::{Document, Node};

use super::{mathml, BuildStats, Section};

/// Hand-curated (subject, level) per collection slug. Level is the intended
/// reader: intro = first-year / general audience, intermediate = later
/// undergraduate, advanced = upper-division.
const BOOKS: &[(&str, &str, &str)] = &[
    ("additive-manufacturing-essentials", "engineering", "intro"),
    ("algebra-and-trigonometry-2e", "mathematics", "intro"),
    ("american-government-4e", "political science", "intro"),
    ("anatomy-and-physiology-2e", "biology", "intro"),
    ("astronomy-2e", "astronomy", "intro"),
    ("biology-2e", "biology", "intro"),
    ("biology-ap-courses-2e", "biology", "intro"),
    ("business-ethics", "business", "intro"),
    ("business-law-i-essentials-2e", "business", "intro"),
    ("calculus-volume-1", "mathematics", "intro"),
    ("calculus-volume-2", "mathematics", "intermediate"),
    ("calculus-volume-3", "mathematics", "intermediate"),
    ("chemistry-2e", "chemistry", "intro"),
    ("chemistry-atoms-first-2e", "chemistry", "intro"),
    ("college-algebra-2e", "mathematics", "intro"),
    ("college-algebra-corequisite-support-2e", "mathematics", "intro"),
    ("college-physics-2e", "physics", "intro"),
    ("college-physics-ap-courses-2e", "physics", "intro"),
    ("college-success-2e", "study skills", "intro"),
    ("college-success-concise", "study skills", "intro"),
    ("concepts-biology", "biology", "intro"),
    ("contemporary-mathematics", "mathematics", "intro"),
    ("elementary-algebra-2e", "mathematics", "intro"),
    ("entrepreneurship", "business", "intro"),
    ("foundations-information-systems", "computer science", "intro"),
    ("healthcare-foundations", "health", "intro"),
    ("intermediate-algebra-2e", "mathematics", "intro"),
    ("introduction-anthropology", "anthropology", "intro"),
    ("introduction-behavioral-neuroscience", "neuroscience", "intermediate"),
    ("introduction-business-2e", "business", "intro"),
    ("introduction-intellectual-property", "law", "intro"),
    ("introduction-philosophy-2e", "philosophy", "intro"),
    ("introduction-political-science", "political science", "intro"),
    ("introduction-python-programming", "computer science", "intro"),
    ("introduction-sociology-3e", "sociology", "intro"),
    ("introductory-business-statistics-2e", "statistics", "intro"),
    ("introductory-statistics-2e", "statistics", "intro"),
    ("life-liberty-and-pursuit-happiness", "history", "intro"),
    ("lifespan-development", "psychology", "intro"),
    ("microbiology", "biology", "intermediate"),
    ("nutrition", "health", "intro"),
    ("organic-chemistry", "chemistry", "intermediate"),
    ("organizational-behavior", "business", "intermediate"),
    ("pharmacology", "health", "intermediate"),
    ("physics", "physics", "intro"),
    ("population-health", "health", "intermediate"),
    ("prealgebra-2e", "mathematics", "intro"),
    ("precalculus-2e", "mathematics", "intro"),
    ("preparing-for-college-success", "study skills", "intro"),
    ("principles-data-science", "data science", "intro"),
    ("principles-economics-3e", "economics", "intro"),
    ("principles-finance-2e", "finance", "intro"),
    ("principles-financial-accounting", "accounting", "intro"),
    ("principles-macroeconomics-3e", "economics", "intro"),
    ("principles-macroeconomics-ap-courses-2e", "economics", "intro"),
    ("principles-management", "business", "intro"),
    ("principles-managerial-accounting", "accounting", "intermediate"),
    ("principles-marketing", "business", "intro"),
    ("principles-microeconomics-3e", "economics", "intro"),
    ("principles-microeconomics-ap-courses-2e", "economics", "intro"),
    ("psychology-2e", "psychology", "intro"),
    ("statistics", "statistics", "intro"),
    ("university-physics-volume-1", "physics", "intermediate"),
    ("university-physics-volume-2", "physics", "intermediate"),
    ("university-physics-volume-3", "physics", "intermediate"),
    ("us-history", "history", "intro"),
    ("workplace-software-skills", "computer science", "intro"),
    ("world-history-volume-1", "history", "intro"),
    ("world-history-volume-2", "history", "intro"),
    ("writing-guide", "writing", "intro"),
];

/// Collections that are not real books.
const SKIP: &[&str] = &["playground"];

pub fn license_id(url: &str) -> &'static str {
    use lore_core::license::*;
    let u = url.to_ascii_lowercase();
    if u.contains("by-nc-sa") {
        CC_BY_NC_SA_4
    } else if u.contains("/by/") {
        CC_BY_4
    } else {
        UNKNOWN
    }
}

struct Ctx<'s> {
    stats: &'s mut BuildStats,
}

/// Walk every `osbooks-*` repo under `dir`, calling `emit` per section.
pub fn build(dir: &Path, stats: &mut BuildStats, mut emit: impl FnMut(Section) -> Result<()>) -> Result<()> {
    let mut repos: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.join("collections").is_dir())
        .collect();
    repos.sort();
    for repo in repos {
        let mut cols: Vec<PathBuf> = std::fs::read_dir(repo.join("collections"))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.to_string_lossy().ends_with(".collection.xml"))
            .collect();
        cols.sort();
        for col in cols {
            book(&repo, &col, stats, &mut emit).with_context(|| format!("{}", col.display()))?;
        }
    }
    Ok(())
}

fn child<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| c.is_element() && c.tag_name().name() == name)
}

fn child_text(n: Node, name: &str) -> String {
    child(n, name).and_then(|c| c.text()).unwrap_or("").trim().to_string()
}

/// A module's place in the book.
struct Entry {
    module: String,
    chapter: Option<String>,
    chapter_no: Option<usize>,
}

fn book(repo: &Path, col: &Path, stats: &mut BuildStats, emit: &mut impl FnMut(Section) -> Result<()>) -> Result<()> {
    let xml = std::fs::read_to_string(col)?;
    let doc = Document::parse(&xml)?;
    let root = doc.root_element();
    let meta = child(root, "metadata").context("no metadata")?;
    let title = child_text(meta, "title");
    let slug = child_text(meta, "slug");
    let lang = child_text(meta, "language");
    if SKIP.contains(&slug.as_str()) {
        return Ok(());
    }
    if !lang.is_empty() && lang != "en" {
        stats.skipped_books.push(format!("{title} ({lang})"));
        return Ok(());
    }
    let license = child(meta, "license").and_then(|l| l.attribute("url")).map(license_id).unwrap_or(lore_core::license::UNKNOWN);
    let (subject, level) = BOOKS
        .iter()
        .find(|(s, _, _)| *s == slug)
        .map(|(_, s, l)| (s.to_string(), l.to_string()))
        .unwrap_or_else(|| {
            stats.uncurated.push(slug.clone());
            ("general".into(), "intro".into())
        });

    // Flatten the tree: chapters are subcollections holding modules directly;
    // units (subcollections of subcollections) only group chapters.
    let mut entries = Vec::new();
    let mut chapter_no = 0usize;
    if let Some(content) = child(root, "content") {
        walk(content, None, &mut chapter_no, &mut entries);
    }

    stats.books += 1;
    let mut per_chapter_idx: HashMap<usize, usize> = HashMap::new();
    for (ord, e) in entries.iter().enumerate() {
        let path = repo.join("modules").join(&e.module).join("index.cnxml");
        let Ok(src) = std::fs::read_to_string(&path) else {
            stats.missing_modules += 1;
            continue;
        };
        let mdoc = match Document::parse(&src) {
            Ok(d) => d,
            Err(_) => {
                stats.parse_errors += 1;
                continue;
            }
        };
        let mroot = mdoc.root_element();
        let sec_title = child_text(mroot, "title");
        let is_intro = mroot.attribute("class") == Some("introduction");
        let Some(content) = child(mroot, "content") else { continue };
        let mut ctx = Ctx { stats };
        let mut body = String::new();
        block(&mut ctx, content, &mut body, 2);
        let body = tidy_md(&body);

        let page = match e.chapter_no {
            Some(n) if is_intro => format!("{n}-introduction"),
            Some(n) => {
                let k = per_chapter_idx.entry(n).or_insert(0);
                *k += 1;
                format!("{n}-{k}-{}", lore_core::Article::slugify(&sec_title))
            }
            None => lore_core::Article::slugify(&sec_title),
        };
        emit(Section {
            source: "openstax",
            book: title.clone(),
            chapter: e.chapter.clone().unwrap_or_else(|| sec_title.clone()),
            section: sec_title,
            ord: ord as i64,
            subject: subject.clone(),
            level: level.clone(),
            license: license.to_string(),
            url: format!("https://openstax.org/books/{slug}/pages/{page}"),
            key: format!("{slug}/{}", e.module),
            body,
        })?;
    }
    Ok(())
}

fn walk(content: Node, chapter: Option<&str>, chapter_no: &mut usize, out: &mut Vec<Entry>) {
    // Is this content a chapter (holds modules) — numbered when it has a title.
    for c in content.children().filter(|c| c.is_element()) {
        match c.tag_name().name() {
            "module" => {
                if let Some(doc) = c.attribute("document") {
                    out.push(Entry {
                        module: doc.to_string(),
                        chapter: chapter.map(str::to_string),
                        chapter_no: chapter.map(|_| *chapter_no),
                    });
                }
            }
            "subcollection" => {
                let t = child_text(c, "title");
                let Some(inner) = child(c, "content") else { continue };
                let holds_modules = inner.children().any(|k| k.is_element() && k.tag_name().name() == "module");
                if holds_modules {
                    *chapter_no += 1;
                    walk(inner, Some(&t), chapter_no, out);
                } else {
                    walk(inner, chapter, chapter_no, out);
                }
            }
            _ => {}
        }
    }
}

fn inline(ctx: &mut Ctx, n: Node, out: &mut String) {
    for c in n.children() {
        if c.is_text() {
            out.push_str(c.text().unwrap_or(""));
        } else if c.is_element() {
            inline_el(ctx, c, out);
        }
    }
}

fn inline_el(ctx: &mut Ctx, c: Node, out: &mut String) {
    {
        match c.tag_name().name() {
            "math" => math(ctx, c, out, false),
            "footnote" | "media" | "image" | "label" | "metadata" => {}
            "newline" => out.push(' '),
            "emphasis" => {
                let mut s = String::new();
                inline(ctx, c, &mut s);
                let s = s.trim();
                if s.is_empty() {
                    return;
                }
                match c.attribute("effect") {
                    Some("italics") => out.push_str(&format!("*{s}*")),
                    Some("underline") => out.push_str(s),
                    _ => out.push_str(&format!("**{s}**")),
                }
            }
            "term" => {
                let mut s = String::new();
                inline(ctx, c, &mut s);
                let s = s.trim();
                if !s.is_empty() {
                    out.push_str(&format!("**{s}**"));
                }
            }
            "code" => {
                let t: String = c.descendants().filter(|d| d.is_text()).filter_map(|d| d.text()).collect();
                out.push_str(&format!("`{}`", t.trim()));
            }
            "sup" => {
                out.push('^');
                inline(ctx, c, out);
            }
            "sub" => {
                out.push('_');
                inline(ctx, c, out);
            }
            _ => inline(ctx, c, out),
        }
    }
}

fn math(ctx: &mut Ctx, m: Node, out: &mut String, display: bool) {
    let (tex, ok) = mathml::to_latex(m);
    if ok {
        ctx.stats.math_ok += 1;
    } else {
        ctx.stats.math_failed += 1;
    }
    if tex.trim().is_empty() {
        out.push_str("[formula]");
        return;
    }
    let display = display || m.attribute("display") == Some("block");
    if display {
        out.push_str(&format!("\n\n$${tex}$$\n\n"));
    } else {
        out.push_str(&format!("${tex}$"));
    }
}

fn heading_text(ctx: &mut Ctx, n: Node) -> String {
    child(n, "title")
        .map(|t| {
            let mut s = String::new();
            inline(ctx, t, &mut s);
            s.split_whitespace().collect::<Vec<_>>().join(" ")
        })
        .unwrap_or_default()
}

/// Block-level CNXML → markdown.
fn block(ctx: &mut Ctx, n: Node, out: &mut String, depth: usize) {
    for c in n.children().filter(|c| c.is_element()) {
        block_node(ctx, c, out, depth);
    }
}

fn block_node(ctx: &mut Ctx, c: Node, out: &mut String, depth: usize) {
    {
        let name = c.tag_name().name();
        match name {
            "title" | "metadata" | "media" | "image" | "label" => {}
            "para" => {
                let t = heading_text(ctx, c);
                if !t.is_empty() {
                    out.push_str(&format!("\n\n**{t}**"));
                }
                let mut s = String::new();
                para_inline(ctx, c, &mut s);
                let s = s.trim();
                if !s.is_empty() {
                    out.push_str("\n\n");
                    out.push_str(s);
                }
            }
            "section" | "example" | "exercise" | "note" | "problem" | "glossary" | "definition-list" => {
                let mut t = heading_text(ctx, c);
                if t.is_empty() {
                    t = match name {
                        "example" => "Example".into(),
                        "exercise" => "Exercise".into(),
                        "glossary" => "Glossary".into(),
                        _ => String::new(),
                    };
                }
                if !t.is_empty() {
                    let h = "#".repeat(depth.min(6));
                    out.push_str(&format!("\n\n{h} {t}"));
                }
                block(ctx, c, out, depth + 1);
            }
            "solution" | "commentary" => {
                out.push_str("\n\n*Solution:*");
                block(ctx, c, out, depth + 1);
            }
            "definition" => {
                let mut term = String::new();
                if let Some(t) = child(c, "term") {
                    inline(ctx, t, &mut term);
                }
                let mut meaning = String::new();
                for m in c.children().filter(|k| k.is_element() && k.tag_name().name() == "meaning") {
                    inline(ctx, m, &mut meaning);
                    meaning.push(' ');
                }
                out.push_str(&format!("\n\n**{}**: {}", term.trim(), meaning.split_whitespace().collect::<Vec<_>>().join(" ")));
            }
            "list" => {
                let numbered = c.attribute("list-type") == Some("enumerated");
                out.push('\n');
                for (i, item) in c.children().filter(|k| k.is_element() && k.tag_name().name() == "item").enumerate() {
                    let mut s = String::new();
                    para_inline(ctx, item, &mut s);
                    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
                    if numbered {
                        out.push_str(&format!("\n{}. {s}", i + 1));
                    } else {
                        out.push_str(&format!("\n- {s}"));
                    }
                }
            }
            "equation" => {
                if let Some(m) = c.descendants().find(|d| d.is_element() && d.tag_name().name() == "math") {
                    math(ctx, m, out, true);
                } else {
                    let mut s = String::new();
                    inline(ctx, c, &mut s);
                    out.push_str(&format!("\n\n{}", s.trim()));
                }
            }
            "figure" => {
                if let Some(cap) = child(c, "caption") {
                    let mut s = String::new();
                    inline(ctx, cap, &mut s);
                    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
                    if !s.is_empty() {
                        out.push_str(&format!("\n\n*Figure: {s}*"));
                    }
                }
            }
            "table" => table(ctx, c, out),
            "code" | "preformat" => {
                let t: String = c.descendants().filter(|d| d.is_text()).filter_map(|d| d.text()).collect();
                out.push_str(&format!("\n\n```\n{}\n```", t.trim_matches('\n')));
            }
            "quote" => {
                let mut s = String::new();
                block(ctx, c, &mut s, depth);
                if s.trim().is_empty() {
                    inline(ctx, c, &mut s);
                }
                out.push_str(&format!("\n\n> {}", s.split_whitespace().collect::<Vec<_>>().join(" ")));
            }
            "math" => math(ctx, c, out, true),
            _ => {
                // Unknown wrapper (div-like): recurse; if it holds only inline
                // content, render it as a paragraph.
                let has_block = c.children().any(|k| k.is_element() && is_block(k.tag_name().name()));
                if has_block {
                    block(ctx, c, out, depth);
                } else {
                    let mut s = String::new();
                    inline(ctx, c, &mut s);
                    let s = s.trim();
                    if !s.is_empty() {
                        out.push_str("\n\n");
                        out.push_str(s);
                    }
                }
            }
        }
    }
}

fn is_block(name: &str) -> bool {
    matches!(
        name,
        "para" | "section" | "list" | "figure" | "table" | "equation" | "note" | "example" | "exercise" | "problem"
            | "solution" | "glossary" | "definition" | "quote" | "preformat"
    )
}

/// Paragraph content; block children nested in a para (lists, equations) are rendered as blocks.
fn para_inline(ctx: &mut Ctx, n: Node, out: &mut String) {
    let is_blk = |k: &Node| k.is_element() && matches!(k.tag_name().name(), "list" | "equation" | "figure" | "table" | "para");
    if !n.children().any(|k| is_blk(&k)) {
        inline(ctx, n, out);
        return;
    }
    // Render runs of inline children through inline() by collecting them into
    // a string piecewise; block children go through block_node().
    for c in n.children() {
        if c.is_text() {
            out.push_str(c.text().unwrap_or(""));
        } else if is_blk(&c) {
            block_node(ctx, c, out, 3);
            out.push_str("\n\n");
        } else if c.is_element() {
            inline_el(ctx, c, out);
        }
    }
}

fn table(ctx: &mut Ctx, t: Node, out: &mut String) {
    let rows: Vec<Node> = t.descendants().filter(|d| d.is_element() && d.tag_name().name() == "row").collect();
    if rows.is_empty() {
        return;
    }
    out.push_str("\n");
    if let Some(cap) = t.descendants().find(|d| d.is_element() && matches!(d.tag_name().name(), "caption" | "title")) {
        let mut s = String::new();
        inline(ctx, cap, &mut s);
        let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
        if !s.is_empty() {
            out.push_str(&format!("\n*Table: {s}*\n"));
        }
    }
    for (i, r) in rows.iter().enumerate() {
        let cells: Vec<String> = r
            .children()
            .filter(|k| k.is_element() && k.tag_name().name() == "entry")
            .map(|e| {
                let mut s = String::new();
                inline(ctx, e, &mut s);
                s.split_whitespace().collect::<Vec<_>>().join(" ").replace('|', "\\|")
            })
            .collect();
        out.push_str(&format!("\n| {} |", cells.join(" | ")));
        if i == 0 {
            out.push_str(&format!("\n|{}", "---|".repeat(cells.len().max(1))));
        }
    }
}

/// Collapse runs of blank lines and trailing whitespace.
pub fn tidy_md(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut blank = 0;
    for line in s.lines() {
        let l = line.trim_end();
        let l = if l.starts_with("| ") || l.starts_with("```") { l.to_string() } else { collapse_spaces(l) };
        if l.trim().is_empty() {
            blank += 1;
            continue;
        }
        if !out.is_empty() {
            out.push_str(if blank > 0 { "\n\n" } else { "\n" });
        }
        blank = 0;
        out.push_str(&l);
    }
    out
}

fn collapse_spaces(l: &str) -> String {
    let lead = l.len() - l.trim_start().len();
    let mut s: String = l[..lead.min(l.len())].chars().filter(|c| *c == ' ').collect();
    s.push_str(&l.split_whitespace().collect::<Vec<_>>().join(" "));
    s
}
