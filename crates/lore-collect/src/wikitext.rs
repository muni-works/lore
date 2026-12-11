//! Wikitext -> plain text, the one implementation behind both the importer
//! (`wikipedia::strip_wikitext`) and the link recovery
//! (`wikilinks::strip_with_links`).
//!
//! Compared with the original stripper this:
//! - keeps lone apostrophes (`Napoleon's`, `don't`); only `''`/`'''`/`'''''`
//!   runs are markup,
//! - renders common inline templates instead of dropping them (`{{convert}}`,
//!   `{{val}}`, `{{lang}}`, `{{nowrap}}`, `{{circa}}`, birth/death dates, ...),
//! - keeps `<math>` LaTeX as markdown math (`$…$`, `$$…$$` for display=block),
//! - drops `<ref>` contents and whole `<!-- -->` comments,
//! - flattens tables to their cell text, turns `*`/`#` lists into `- ` bullets,
//! - decodes common HTML entities and tidies the `()` / `( , )` shells that
//!   pronunciation templates leave behind.

use crate::wikilinks::{normalize_title, RawLink};

/// Strip wikitext, also returning the links whose display text reached the output.
pub fn strip_with_links(text: &str) -> (String, Vec<RawLink>) {
    let pre = flatten_tables_and_lists(text);
    let mut st = Stripper { out: String::with_capacity(pre.len()), links: Vec::new() };
    st.run(&pre, true);
    let out = promote_display_math(&tidy(&st.out));
    (out, st.links)
}

/// Strip wikitext to plain text.
pub fn strip(text: &str) -> String {
    strip_with_links(text).0
}

struct Stripper {
    out: String,
    links: Vec<RawLink>,
}

/// Tags whose contents never reach the body.
const DROP_CONTENT_TAGS: &[&str] = &[
    "ref", "gallery", "timeline", "graph", "mapframe", "score", "imagemap", "templatedata",
    "syntaxhighlight", "source", "references",
];

impl Stripper {
    fn run(&mut self, text: &str, emit_links: bool) {
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '<' => {
                    // Comments: drop through the closing -->.
                    if chars.clone().take(3).collect::<String>() == "!--" {
                        let mut prev2 = ['\0', '\0'];
                        for c in chars.by_ref() {
                            if c == '>' && prev2 == ['-', '-'] {
                                break;
                            }
                            prev2 = [prev2[1], c];
                        }
                        continue;
                    }
                    // Only treat as a tag if it looks like one; "a < b" stays.
                    let look: String = chars.clone().take(1).collect();
                    let is_tag = look.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '/');
                    if !is_tag {
                        self.out.push('<');
                        continue;
                    }
                    let mut tag = String::new();
                    for c in chars.by_ref() {
                        if c == '>' {
                            break;
                        }
                        tag.push(c);
                    }
                    let lower = tag.to_lowercase();
                    let name: String =
                        lower.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
                    let self_closing = lower.trim_end().ends_with('/');
                    if lower.starts_with('/') {
                        continue;
                    }
                    if name == "br" {
                        self.out.push(' ');
                        continue;
                    }
                    if DROP_CONTENT_TAGS.contains(&name.as_str()) && !self_closing {
                        skip_until_close(&mut chars, &name);
                        continue;
                    }
                    if name == "nowiki" && !self_closing {
                        // Literal text up to </nowiki>.
                        let inner = take_until_close(&mut chars, "nowiki");
                        self.out.push_str(&decode_entities(&inner));
                        continue;
                    }
                    if name == "math" && !self_closing {
                        // Keep LaTeX as markdown math: `$…$` inline, `$$…$$` as its own
                        // block for display="block". lore-web renders it with KaTeX;
                        // embedding input drops it (lore-embed).
                        let inner = take_until_close(&mut chars, "math");
                        let tex = decode_entities(inner.trim())
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .replace('$', "\\$");
                        if !tex.is_empty() {
                            if lower.contains("display=\"block\"") || lower.contains("display=block") || lower.contains("display='block'") {
                                self.out.push_str("\n\n$$");
                                self.out.push_str(&tex);
                                self.out.push_str("$$\n\n");
                            } else {
                                self.out.push('$');
                                self.out.push_str(&tex);
                                self.out.push('$');
                            }
                        }
                        continue;
                    }
                    // Any other tag (sub, sup, small, span, div, ...): drop the tag, keep contents.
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
                    let lower = link.trim_start_matches(':').to_lowercase();
                    let skipped = ["category:", "file:", "image:", "media:"].iter().any(|p| lower.starts_with(p))
                        || is_interwiki(&lower);
                    if skipped {
                        continue;
                    }
                    // Target is before the first top-level '|'; display may itself hold
                    // pipes inside templates ([[nth root|{{mvar|n}}th root]]).
                    let display_raw = match split_link(&link) {
                        Some((_, d)) if !d.is_empty() => d.to_string(),
                        Some((t, _)) => pipe_trick(t),
                        None => link.clone(),
                    };
                    // Display text may carry quotes, tags, templates.
                    let display = if display_raw.contains(['\'', '<', '{', '&']) {
                        strip_inline(&display_raw)
                    } else {
                        display_raw
                    };
                    self.out.push_str(&display);
                    if emit_links {
                        let trail: String = chars.clone().take_while(|c| c.is_ascii_lowercase()).collect();
                        let target_raw = link.split('|').next().unwrap_or("");
                        let anchor = format!("{display}{trail}");
                        let anchor = anchor.split_whitespace().collect::<Vec<_>>().join(" ");
                        if !anchor.is_empty() && !display.contains('\n') {
                            self.links.push(RawLink { target: normalize_title(target_raw), anchor });
                        }
                    }
                }
                '[' => {
                    // External link only if it starts with a URL scheme; else a literal bracket.
                    let rest: String = chars.clone().take(8).collect();
                    let is_url = rest.starts_with("http://")
                        || rest.starts_with("https://")
                        || rest.starts_with("//")
                        || rest.starts_with("ftp://");
                    if !is_url {
                        self.out.push('[');
                        continue;
                    }
                    let mut content = String::new();
                    for c in chars.by_ref() {
                        if c == ']' {
                            break;
                        }
                        content.push(c);
                    }
                    if let Some((_url, text)) = content.split_once(' ') {
                        self.out.push_str(&strip_inline(text));
                    }
                }
                '{' if chars.peek() == Some(&'{') => {
                    chars.next();
                    let mut inner = String::new();
                    let mut depth = 2;
                    for c in chars.by_ref() {
                        match c {
                            '{' => depth += 1,
                            '}' => depth -= 1,
                            _ => {}
                        }
                        if depth == 0 {
                            break;
                        }
                        inner.push(c);
                    }
                    let inner = inner.strip_suffix('}').unwrap_or(&inner);
                    if let Some(r) = render_template(inner) {
                        self.out.push_str(&r);
                    }
                }
                '\'' => {
                    let mut n = 1;
                    while chars.peek() == Some(&'\'') {
                        chars.next();
                        n += 1;
                    }
                    match n {
                        1 => self.out.push('\''),
                        4 => self.out.push('\''), // apostrophe + bold
                        n if n > 5 => (0..n - 5).for_each(|_| self.out.push('\'')),
                        _ => {}
                    }
                }
                '=' if self.out.ends_with('\n') || self.out.is_empty() => {
                    while chars.peek() == Some(&'=') {
                        chars.next();
                    }
                    // Whole line, minus the closing ='s; the title itself may hold
                    // tags or templates with = in them.
                    let mut line = String::new();
                    for c in chars.by_ref() {
                        if c == '\n' {
                            break;
                        }
                        line.push(c);
                    }
                    let header = strip_inline(line.trim_end().trim_end_matches('='));
                    if !header.is_empty() {
                        self.out.push_str(header.trim());
                    }
                    self.out.push('\n');
                }
                '_' if chars.clone().take(1).collect::<String>() == "_" => {
                    // Behaviour switches: __TOC__, __NOTOC__, ...
                    let word: String = chars.clone().skip(1).take_while(|c| c.is_ascii_uppercase()).collect();
                    let tail: String = chars.clone().skip(1 + word.len()).take(2).collect();
                    if !word.is_empty() && tail == "__" {
                        for _ in 0..(1 + word.len() + 2) {
                            chars.next();
                        }
                    } else {
                        self.out.push('_');
                    }
                }
                _ => self.out.push(ch),
            }
        }
    }
}

fn split_link(link: &str) -> Option<(&str, &str)> {
    let b = link.as_bytes();
    let mut depth = 0i32;
    for i in 0..b.len() {
        match b[i] {
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth -= 1,
            b'|' if depth <= 0 => return Some((&link[..i], &link[i + 1..])),
            _ => {}
        }
    }
    None
}

fn is_interwiki(lower: &str) -> bool {
    // Language interwikis like [[de:Foo]] and wiktionary/wikt prefixes.
    let Some((p, _)) = lower.split_once(':') else { return false };
    (p.len() == 2 || p.len() == 3) && p.chars().all(|c| c.is_ascii_lowercase()) && !matches!(p, "the")
        || matches!(p, "wikt" | "wiktionary" | "s" | "wikisource" | "commons" | "simple" | "d" | "species")
}

/// `[[Foo (bar)|]]` -> `Foo`.
fn pipe_trick(t: &str) -> String {
    let t = t.rsplit(':').next().unwrap_or(t);
    match t.find(" (") {
        Some(i) => t[..i].to_string(),
        None => t.split(',').next().unwrap_or(t).to_string(),
    }
}

fn skip_until_close(chars: &mut std::iter::Peekable<std::str::Chars>, name: &str) {
    let _ = take_until_close(chars, name);
}

fn take_until_close(chars: &mut std::iter::Peekable<std::str::Chars>, name: &str) -> String {
    // ASCII case-insensitive match on `buf` itself (to_lowercase can change byte lengths).
    let close = format!("</{name}");
    let mut buf = String::new();
    for c in chars.by_ref() {
        buf.push(c);
        if c == '>' {
            if let Some(i) = buf.rfind('<') {
                let tail = &buf.as_bytes()[i..];
                if tail.len() > close.len() && tail[..close.len()].eq_ignore_ascii_case(close.as_bytes()) {
                    buf.truncate(i);
                    return buf;
                }
            }
        }
    }
    buf
}

/// Line pass before the state machine: flatten `{| ... |}` tables to their
/// cell text (one row per line) and drop list/indent markers.
fn flatten_tables_and_lists(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut table_depth = 0usize;
    let mut row: Vec<String> = Vec::new();
    let flush = |row: &mut Vec<String>, out: &mut String| {
        let cells: Vec<&str> = row.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
        if !cells.is_empty() {
            out.push_str(&cells.join(" | "));
            out.push('\n');
        }
        row.clear();
    };
    for line in text.lines() {
        let t = line.trim_start();
        if t.starts_with("{|") {
            table_depth += 1;
            continue;
        }
        if table_depth > 0 {
            if t.starts_with("|}") {
                flush(&mut row, &mut out);
                table_depth -= 1;
                if table_depth == 0 {
                    out.push('\n');
                }
                continue;
            }
            if t.starts_with("|-") {
                flush(&mut row, &mut out);
                continue;
            }
            if t.starts_with("|+") {
                // Caption.
                out.push_str(cell_text(&t[2..]));
                out.push('\n');
                continue;
            }
            if let Some(rest) = t.strip_prefix('!').or_else(|| t.strip_prefix('|')) {
                let sep = if t.starts_with('!') { "!!" } else { "||" };
                for cell in split_cells(rest, sep) {
                    row.push(cell_text(cell).to_string());
                }
                continue;
            }
            // Continuation of the previous cell.
            if let Some(last) = row.last_mut() {
                last.push(' ');
                last.push_str(t);
            } else if !t.is_empty() {
                out.push_str(t);
                out.push('\n');
            }
            continue;
        }
        // Table-row syntax outside a {| table (succession boxes open theirs in a template).
        if t.starts_with("|-") || t.starts_with("|}") || t.starts_with("|+")
            || (t.starts_with('!') && (t.contains("colspan") || t.contains("style=") || t.contains("rowspan")))
        {
            out.push('\n');
            continue;
        }
        // List and indent markers: "* foo" / "# foo" become markdown "- foo"
        // (lore-web renders bodies as markdown; a leading '#' would read as a
        // heading); ":" indents and ";" terms just lose the marker.
        let stripped = t.trim_start_matches(['*', '#', ':', ';']);
        if stripped.len() != t.len() && !t.starts_with("#REDIRECT") {
            let marks = &t[..t.len() - stripped.len()];
            let text = stripped.trim_start();
            if marks.ends_with(['*', '#']) && !text.is_empty() {
                out.push_str("- ");
            }
            out.push_str(text);
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    if !text.ends_with('\n') {
        out.pop();
    }
    out
}

/// Split a row line on `||`/`!!` without splitting inside `[[...]]`/`{{...}}`.
fn split_cells<'a>(s: &'a str, sep: &str) -> Vec<&'a str> {
    let b = s.as_bytes();
    let sb = sep.as_bytes();
    let (mut depth, mut start, mut i) = (0i32, 0usize, 0usize);
    let mut cells = Vec::new();
    while i < b.len() {
        match b[i] {
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth -= 1,
            _ => {}
        }
        if depth <= 0 && b[i..].starts_with(sb) {
            cells.push(&s[start..i]);
            i += 2;
            start = i;
            continue;
        }
        i += 1;
    }
    cells.push(&s[start..]);
    cells
}

/// Drop the `style="..." |` attribute prefix from a cell.
fn cell_text(cell: &str) -> &str {
    let b = cell.as_bytes();
    let mut depth = 0i32;
    for i in 0..b.len() {
        match b[i] {
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth -= 1,
            b'|' if depth <= 0 => {
                let attrs = &cell[..i];
                if attrs.contains('=') && !attrs.contains("[[") {
                    return &cell[i + 1..];
                }
                return cell;
            }
            _ => {}
        }
    }
    cell
}

/// A line holding nothing but one `$…$` formula (Wikipedia's `:<math>…</math>`
/// indented-equation idiom) is display math: rewrite it as `$$…$$`.
fn promote_display_math(s: &str) -> String {
    if !s.contains('$') {
        return s.to_string();
    }
    s.split('\n')
        .map(|l| {
            let t = l.trim();
            let inner = t.strip_prefix('$').and_then(|r| r.strip_suffix('$'));
            match inner {
                Some(i) if !i.is_empty() && !t.starts_with("$$") && !i.replace("\\$", "").contains('$') => {
                    format!("$${i}$$")
                }
                _ => l.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Clean-up after stripping: entities, empty bracket shells, spaces before punctuation.
fn tidy(s: &str) -> String {
    let s = decode_entities(s);
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '(' {
            // "()", "( )", "(, )", "(; )", "(;)" -> drop, with one preceding space.
            let mut j = i + 1;
            while j < chars.len() && matches!(chars[j], ' ' | ',' | ';' | '\u{a0}') {
                j += 1;
            }
            if j < chars.len() && chars[j] == ')' {
                if out.ends_with(' ') {
                    out.pop();
                }
                i = j + 1;
                continue;
            }
            // "(, foo)" -> "(foo)" when a dropped template led the parens.
            if j > i + 1 && chars[i + 1..j].iter().any(|&c| c == ',' || c == ';') {
                out.push('(');
                i = j;
                continue;
            }
        }
        if matches!(c, ',' | ';') {
            let mut j = i + 1;
            while j < chars.len() && chars[j] == ' ' {
                j += 1;
            }
            if j < chars.len() && chars[j] == ')' {
                i = j;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

pub(crate) fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    const ENT: &[(&str, &str)] = &[
        ("&nbsp;", " "), ("&thinsp;", " "), ("&ensp;", " "), ("&emsp;", " "), ("&ndash;", "–"),
        ("&mdash;", "—"), ("&minus;", "−"), ("&times;", "×"), ("&plusmn;", "±"), ("&deg;", "°"),
        ("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&apos;", "'"), ("&hellip;", "…"),
        ("&middot;", "·"), ("&prime;", "′"), ("&Prime;", "″"), ("&frac12;", "½"), ("&zwj;", ""),
        ("&zwnj;", ""), ("&shy;", ""), ("&lrm;", ""), ("&rlm;", ""), ("&amp;", "&"),
    ];
    let mut out = s.to_string();
    for (k, v) in ENT {
        if out.contains(k) {
            out = out.replace(k, v);
        }
    }
    // Numeric entities.
    if out.contains("&#") {
        let mut res = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(p) = rest.find("&#") {
            res.push_str(&rest[..p]);
            let tail = &rest[p + 2..];
            let semi = tail.find(';').filter(|&e| e <= 8);
            let parsed = semi.and_then(|e| {
                let n = &tail[..e];
                let v = if let Some(h) = n.strip_prefix(['x', 'X']) {
                    u32::from_str_radix(h, 16).ok()
                } else {
                    n.parse().ok()
                };
                v.and_then(char::from_u32).map(|c| (c, e))
            });
            match parsed {
                Some((c, e)) => {
                    res.push(c);
                    rest = &tail[e + 1..];
                }
                None => {
                    res.push_str("&#");
                    rest = tail;
                }
            }
        }
        res.push_str(rest);
        out = res;
    }
    out
}

// ---------------------------------------------------------------- templates

/// Template arguments: positional (in order) and named.
struct Args {
    pos: Vec<String>,
    named: Vec<(String, String)>,
}

impl Args {
    fn get(&self, k: &str) -> Option<&str> {
        self.named.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
    }
    fn p(&self, i: usize) -> Option<&str> {
        self.pos.get(i).map(|s| s.as_str()).filter(|s| !s.is_empty())
    }
}

/// Split `name|a|b=c` at top-level pipes.
fn split_args(inner: &str) -> (String, Args) {
    let b = inner.as_bytes();
    let (mut depth, mut start) = (0i32, 0usize);
    let mut parts = Vec::new();
    for i in 0..b.len() {
        match b[i] {
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth -= 1,
            b'|' if depth <= 0 => {
                parts.push(&inner[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&inner[start..]);
    let name = parts[0].trim().replace('_', " ");
    let mut args = Args { pos: Vec::new(), named: Vec::new() };
    for p in &parts[1..] {
        // Named if "key=" precedes any markup.
        let eq = p.find('=');
        let markup = p.find(['[', '{', '<']).unwrap_or(usize::MAX);
        match eq {
            Some(e) if e < markup && p[..e].trim().chars().all(|c| c.is_alphanumeric() || c == ' ' || c == '-' || c == '_') => {
                let k = p[..e].trim().to_lowercase();
                let v = p[e + 1..].trim().to_string();
                // Explicit positional "1=foo".
                // Capped: a stray "=" after a long number (a catalogue no.) once
                // padded pos to 76M entries and OOM-killed the import.
                if let Ok(n) = k.parse::<usize>() {
                    if (1..=50).contains(&n) {
                        while args.pos.len() < n {
                            args.pos.push(String::new());
                        }
                        args.pos[n - 1] = v;
                        continue;
                    }
                }
                args.named.push((k, v));
            }
            _ => args.pos.push(p.trim().to_string()),
        }
    }
    (name, args)
}

/// Render a template body (between `{{` and `}}`) to text, or None to drop it.
fn render_template(inner: &str) -> Option<String> {
    let inner = inner.trim();
    // Parser functions and magic words: drop.
    if inner.starts_with('#') || inner.starts_with('!') && inner.len() == 1 {
        return if inner == "!" { Some("|".into()) } else { None };
    }
    let (name, a) = split_args(inner);
    let lname = name.to_lowercase();
    let lname = lname.trim_start_matches("template:").trim();
    let s = |v: &str| strip_inline(v);

    let r = match lname {
        // Units and numbers.
        "convert" | "cvt" => convert(&a),
        "val" => val(&a),
        "nowrap" | "nobr" | "nowrap begin" | "small" | "smaller" | "big" | "larger" | "resize"
        | "noitalic" | "em" | "strong" | "dfn" | "var" | "mvar" | "math" | "linktext"
        | "nobold" | "nowiki" | "vr" | "serif" | "sans-serif" | "monospace" | "code" | "tt"
        | "kbd" | "samp" | "abbr" | "abbrlink" | "keypress" | "lang-rtl" | "notatypo" | "proper name"
        | "not a typo" | "typo" | "sic" | "text" | "lit" | "literal translation" | "gloss" | "smallcaps"
        | "sc" | "small caps" | "allcaps" | "angle bracket" | "ill" | "interlanguage link" | "illm"
        | "visible anchor" | "vanchor" | "highlight" | "mono" | "chem name" | "uline"
        | "underline" | "overline" | "strikethrough" | "s" | "del" | "bracket" | "qi"
        | "nihongo" | "nihongo2" | "zh" | "korean" | "transl" | "transliteration" | "ipa" | "unichar"
        | "script" | "lang-x" | "wikt-lang" | "plainlink" | "plain link" | "ship" | "sclass" | "sortname"
        | "hs" | "nts" | "ntsh" | "sort" | "sortkey" | "dts" | "flagcountry" | "flag" | "flagu"
        | "flagdeco" | "country" | "player" => generic(lname, &a),
        "anchor" | "anchors" | "visible anchors" => None,
        "annotated link" | "anl" | "tmath" | "slink" | "section link" | "lang2" => a.p(0).map(s),
        "isbn" => a.p(0).map(|v| format!("ISBN {}", s(v))),
        "oclc" => a.p(0).map(|v| format!("OCLC {}", s(v))),
        "harvtxt" | "harvt" => a.p(0).map(|au| match a.p(1) {
            Some(y) => format!("{} ({})", s(au), s(y)),
            None => s(au),
        }),
        "color" | "colour" | "font color" => a.p(1).map(s),
        "angbr" | "angle brackets" => a.p(0).map(|v| format!("⟨{}⟩", s(v))),
        "spaces" => Some(" ".into()),
        "bibleverse" | "bible verse" => {
            let parts: Vec<String> = a.pos.iter().take(2).filter(|x| !x.is_empty()).map(|x| s(x)).collect();
            (!parts.is_empty()).then(|| parts.join(" "))
        }
        "coord" | "coor" | "coor d" | "location" => coord(&a),
        "lang" => a.p(1).map(s),
        "langx" => a.p(1).map(s),
        n if n.starts_with("lang-") => a.p(0).map(s),
        "'" => Some("'".into()),
        "'s" => Some("'s".into()),
        "\"" | "\" '" | "' \"" => Some("\"".into()),
        "ndash" | "–" | "en dash" => Some("–".into()),
        "mdash" | "—" | "em dash" => Some("—".into()),
        "snd" | "spaced ndash" | "spnd" | "sndash" => Some(" – ".into()),
        "spaced en dash" => Some(" – ".into()),
        "nbsp" | "space" | "thinsp" | "sp" | "nbhyph" => Some(if lname == "nbhyph" { "-".into() } else { " ".into() }),
        "-" | "·" | "dot" | "middot" | "dot-sep" | "•" | "bull" | "bullet" => Some(" · ".into()),
        "pipe" => Some("|".into()),
        "=" => Some("=".into()),
        "en" => None,
        "frac" | "sfrac" | "fraction" => frac(&a),
        "circa" | "c." | "ca" | "ca." => Some(match a.p(0) {
            Some(y) => format!("c. {}", s(y)),
            None => "c.".into(),
        }),
        "floruit" | "fl." | "fl" => a.p(0).map(|y| format!("fl. {}", s(y))),
        "reign" | "r." => Some(match a.p(0) {
            Some(y) => format!("r. {}{}", s(y), a.p(1).map(|e| format!("–{}", s(e))).unwrap_or_default()),
            None => "r.".into(),
        }),
        "born" | "b." => a.p(0).map(|y| format!("b. {}", s(y))),
        "died" | "d." => a.p(0).map(|y| format!("d. {}", s(y))),
        "as of" => as_of(&a),
        "birth date" | "start date" | "end date" | "death date" | "film date" | "release date"
        | "birth-date" | "death-date" | "dob" | "date" => date_tpl(&a, false),
        "birth date and age" | "bda" | "start date and age" | "birth date and age2" => date_tpl(&a, false),
        "death date and age" | "dda" => {
            let d = date_tpl(&a, false)?;
            let k = 3.min(a.pos.len());
            let age = age_between(&a.pos[..k], &a.pos[k..]);
            Some(match age {
                Some(n) => format!("{d} (aged {n})"),
                None => d,
            })
        }
        "birth year and age" | "birth year" => a.p(0).map(s),
        "death year and age" => a.p(0).map(s),
        "age" | "age in years" | "age in years and days" | "years ago" | "time ago" => None,
        "us$" | "usd" => a.p(0).map(|v| format!("US${}", s(v))),
        "a$" | "aud" => a.p(0).map(|v| format!("A${}", s(v))),
        "£" | "gbp" => a.p(0).map(|v| format!("£{}", s(v))),
        "€" | "eur" => a.p(0).map(|v| format!("€{}", s(v))),
        "¥" | "jpy" => a.p(0).map(|v| format!("¥{}", s(v))),
        "inr" | "₹" => a.p(0).map(|v| format!("₹{}", s(v))),
        "currency" => a.p(0).map(|v| format!("{} {}", s(v), a.p(1).unwrap_or(""))).map(|x| x.trim().to_string()),
        "formatnum" | "format price" | "fmtn" | "ntsp" => a.p(0).map(s),
        "e" | "ee" | "x10" => a.p(0).map(|e| format!("×10^{}", s(e))),
        "sup" | "su" => a.p(0).map(s),
        "sub" => a.p(0).map(s),
        "chem" | "chem2" | "ce" => a.p(0).map(|v| s(v).replace(['^', '_'], "")),
        "hlist" | "flatlist" | "ubl" | "unbulleted list" | "plainlist" | "bulleted list" | "ublist" | "cslist" => {
            let items: Vec<String> = a.pos.iter().filter(|x| !x.is_empty()).map(|x| s(x)).collect();
            (!items.is_empty()).then(|| items.join(", "))
        }
        "quote" | "blockquote" | "quotation" | "cquote" | "quote box" | "poem quote" => {
            a.get("text").or_else(|| a.get("quote")).or(a.p(0)).map(|q| format!("\"{}\"", s(q)))
        }
        "lang name" => a.p(0).map(s),
        "uss" | "hms" | "hmas" | "hmcs" | "hmnzs" | "ins" | "sms" | "hnlms" | "rms" | "ss" | "usns" | "usat" | "usc&gs" => {
            a.p(0).map(|n| format!("{} {}", lname.to_uppercase(), s(n)))
        }
        "mvar2" => a.p(0).map(s),
        _ => None,
    };
    r.map(|t| t.trim_matches('\n').to_string())
}

/// Strip a template argument (it may contain links, nested templates, quotes).
fn strip_inline(v: &str) -> String {
    let mut st = Stripper { out: String::with_capacity(v.len()), links: Vec::new() };
    st.run(v, false);
    decode_entities(st.out.trim())
}

fn generic(lname: &str, a: &Args) -> Option<String> {
    let s = |v: &str| strip_inline(v);
    match lname {
        // Text is the last positional for these.
        "transl" | "transliteration" | "sic" | "lang-x" | "wikt-lang" | "script" | "hs" => {
            a.pos.iter().rev().find(|x| !x.is_empty()).map(|x| s(x))
        }
        "ship" | "sclass" => {
            let parts: Vec<String> = a.pos.iter().take(2).filter(|x| !x.is_empty()).map(|x| s(x)).collect();
            (!parts.is_empty()).then(|| parts.join(" "))
        }
        "sortname" => {
            let parts: Vec<String> = a.pos.iter().take(2).filter(|x| !x.is_empty()).map(|x| s(x)).collect();
            (!parts.is_empty()).then(|| parts.join(" "))
        }
        "nts" | "ntsh" | "sort" | "sortkey" => a.pos.iter().rev().find(|x| !x.is_empty()).map(|x| s(x)),
        "dts" => date_tpl(a, false).or_else(|| a.p(0).map(s)),
        "flagdeco" => None,
        "flag" | "flagcountry" | "flagu" | "country" => a.p(0).map(s),
        "ill" | "interlanguage link" | "illm" => a.get("lt").map(s).or_else(|| a.p(0).map(s)),
        "unichar" => a.p(0).and_then(|h| u32::from_str_radix(h.trim_start_matches("U+"), 16).ok())
            .and_then(char::from_u32).map(|c| c.to_string()),
        "ipa" => a.pos.iter().rev().find(|x| !x.is_empty()).map(|x| s(x)),
        "nihongo" | "nihongo2" => a.p(0).map(s),
        "zh" | "korean" => None,
        _ => a.p(0).map(s),
    }
}

/// Unit code -> display text.
fn unit_name(u: &str) -> String {
    let (mult, base) = match u.get(..2) {
        Some("e3") => ("thousand ", &u[2..]),
        Some("e6") => ("million ", &u[2..]),
        Some("e9") => ("billion ", &u[2..]),
        Some("e1") if u.starts_with("e12") => ("trillion ", &u[3..]),
        _ => ("", u),
    };
    let disp = match base {
        "km2" | "sqkm" => "km²",
        "m2" | "sqm" => "m²",
        "cm2" => "cm²",
        "mi2" | "sqmi" => "sq mi",
        "ft2" | "sqft" => "sq ft",
        "in2" | "sqin" => "sq in",
        "m3" | "cum" => "m³",
        "km3" => "km³",
        "cm3" | "cc" => "cm³",
        "ft3" | "cuft" => "cu ft",
        "mi3" | "cumi" => "cu mi",
        "C" | "°C" | "degC" => "°C",
        "F" | "°F" | "degF" => "°F",
        "K" => "K",
        "acre" | "acres" => "acres",
        "ha" => "ha",
        "mph" | "mi/h" => "mph",
        "km/h" | "kph" => "km/h",
        "m/s" => "m/s",
        "km/s" => "km/s",
        "ft/s" => "ft/s",
        "kn" | "knot" | "knots" => "knots",
        "lb" | "lbs" => "lb",
        "ST" | "shortton" => "short tons",
        "LT" | "longton" => "long tons",
        "t" | "tonne" | "tonnes" => "t",
        "nmi" => "nmi",
        "AU" | "au" => "AU",
        "ly" => "ly",
        "pc" => "pc",
        "hp" => "hp",
        "kW" => "kW",
        "MW" => "MW",
        "ftlb" | "ft.lb" | "ftlbf" => "ft⋅lb",
        "Nm" | "N.m" => "N⋅m",
        "lb/sqin" | "psi" => "psi",
        "USgal" | "U.S.gal" => "US gal",
        "impgal" => "imp gal",
        "l" | "L" => "L",
        "e6m3" => "million m³",
        "PD/sqkm" | "/km2" => "/km²",
        "PD/sqmi" | "/sqmi" => "/sq mi",
        "foot" | "feet" => "ft",
        "metre" | "meter" | "metres" | "meters" => "m",
        "mile" | "miles" => "mi",
        "inch" | "inches" => "in",
        "kilometre" | "kilometer" | "kilometres" | "kilometers" => "km",
        "ftin" => "ft",
        other => other,
    };
    format!("{mult}{disp}")
}

const RANGE_SEPS: &[&str] = &["-", "–", "to", "and", "or", "by", "x", "×", "+/-", "±", "to(-)", "and(-)", "or(-)", "+", "&", "-to-"];

fn convert(a: &Args) -> Option<String> {
    let p: Vec<String> = a.pos.iter().map(|x| strip_inline(x)).collect();
    let n0 = p.first()?.clone();
    if n0.is_empty() {
        return None;
    }
    // Ranges: 1|to|3|km, 1|x|2|x|3|m
    let mut nums = vec![n0];
    let mut seps = Vec::new();
    let mut i = 1;
    while i + 1 < p.len() && RANGE_SEPS.contains(&p[i].as_str()) {
        seps.push(match p[i].as_str() {
            "-" | "–" => "–".to_string(),
            "x" | "×" | "by" => " × ".to_string(),
            "+/-" | "±" => " ± ".to_string(),
            "-to-" => " to ".to_string(),
            o => format!(" {} ", o.trim_end_matches("(-)")),
        });
        nums.push(p[i + 1].clone());
        i += 2;
    }
    let unit = p.get(i).cloned().unwrap_or_default();
    // Feet-and-inches: 5|ft|11|in
    if unit == "ft" && p.get(i + 2).map(|u| u == "in").unwrap_or(false) {
        return Some(format!("{} ft {} in", nums[0], p[i + 1]));
    }
    let mut s = String::new();
    for (k, n) in nums.iter().enumerate() {
        if k > 0 {
            s.push_str(&seps[k - 1]);
        }
        s.push_str(&fmt_num(n));
    }
    if !unit.is_empty() {
        let u = unit_name(&unit);
        let glue = if u.starts_with('°') || u.starts_with('/') { "" } else { " " };
        s.push_str(glue);
        s.push_str(&u);
    }
    Some(s)
}

/// Add thousands separators to a plain integer part ("778500000" -> "778,500,000").
fn fmt_num(n: &str) -> String {
    let (sign, body) = match n.strip_prefix(['-', '−']) {
        Some(b) => ("−", b),
        None => ("", n),
    };
    let (int, frac) = match body.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (body, None),
    };
    if int.len() <= 4 || !int.chars().all(|c| c.is_ascii_digit()) {
        return n.replace('-', "−").replacen("−", if sign.is_empty() { "-" } else { "−" }, 1);
    }
    let mut out = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    format!("{sign}{out}{}", frac.map(|f| format!(".{f}")).unwrap_or_default())
}

fn val(a: &Args) -> Option<String> {
    let num = a.p(0).map(strip_inline)?;
    let mut s = fmt_num(&num);
    if let Some(u) = a.p(1) {
        // {{val|1.2|0.3}} -> ±; {{val|1.2|+0.3|-0.2}}
        if let Some(lo) = a.p(2) {
            s.push_str(&format!(" {}/{}", u, lo));
        } else {
            s.push_str(&format!(" ± {}", u.trim_start_matches('+')));
        }
    }
    if let Some(e) = a.get("e") {
        s.push_str(&format!("×10^{e}"));
    }
    if let Some(u) = a.get("u").or_else(|| a.get("ul")) {
        let u = strip_inline(u).replace('^', "");
        let glue = if u.starts_with('°') || u.starts_with('%') { "" } else { " " };
        s.push_str(glue);
        s.push_str(&u);
    }
    if let Some(u) = a.get("up").or_else(|| a.get("upl")) {
        s.push('/');
        s.push_str(&strip_inline(u));
    }
    Some(s)
}

/// {{coord|36|7|N|88|59|W}} -> "36°7′N 88°59′W"; {{coord|36.12|-88.98}} -> "36.12°N 88.98°W".
fn coord(a: &Args) -> Option<String> {
    // Title-only coordinates sit in the page chrome, not the prose.
    if a.get("display").is_some_and(|d| d.contains("title") && !d.contains("inline")) {
        return None;
    }
    let p: Vec<&str> = a.pos.iter().map(|s| s.trim()).filter(|s| !s.is_empty() && !s.contains(':')).collect();
    let hemi = |s: &str| matches!(s, "N" | "S" | "E" | "W");
    let marks = ["°", "′", "″"];
    if let Some(ns) = p.iter().position(|s| matches!(*s, "N" | "S")) {
        let ew = p[ns + 1..].iter().position(|s| matches!(*s, "E" | "W"))? + ns + 1;
        let part = |xs: &[&str], h: &str| {
            let mut s = String::new();
            for (i, x) in xs.iter().enumerate().take(3) {
                s.push_str(x);
                s.push_str(marks[i]);
            }
            s.push_str(h);
            s
        };
        return Some(format!("{} {}", part(&p[..ns], p[ns]), part(&p[ns + 1..ew], p[ew])));
    }
    let (lat, lon) = (p.first()?.parse::<f64>().ok()?, p.get(1)?.parse::<f64>().ok()?);
    if p.iter().any(|s| hemi(s)) {
        return None;
    }
    let f = |v: f64, pos: &str, neg: &str| format!("{}°{}", v.abs(), if v < 0.0 { neg } else { pos });
    Some(format!("{} {}", f(lat, "N", "S"), f(lon, "E", "W")))
}

fn frac(a: &Args) -> Option<String> {
    match a.pos.len() {
        0 => None,
        1 => Some(format!("1/{}", a.pos[0])),
        2 => Some(format!("{}/{}", a.pos[0], a.pos[1])),
        _ => Some(format!("{} {}/{}", a.pos[0], a.pos[1], a.pos[2])),
    }
}

fn as_of(a: &Args) -> Option<String> {
    let y = a.p(0)?;
    let month = a.p(1).and_then(|m| m.parse::<usize>().ok()).and_then(month_name);
    let lead = if a.get("lc").is_some_and(|v| !v.is_empty()) { "as of" } else { "As of" };
    Some(match (month, a.p(2)) {
        (Some(m), Some(d)) => format!("{lead} {d} {m} {y}"),
        (Some(m), None) => format!("{lead} {m} {y}"),
        _ => format!("{lead} {y}"),
    })
}

const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October",
    "November", "December",
];

fn month_name(m: usize) -> Option<&'static str> {
    (1..=12).contains(&m).then(|| MONTHS[m - 1])
}

/// {{birth date|1769|8|15}} -> "15 August 1769"; mf=yes -> "August 15, 1769".
fn date_tpl(a: &Args, _: bool) -> Option<String> {
    let y = a.p(0)?.trim();
    if !y.chars().all(|c| c.is_ascii_digit() || c == '-') {
        // Already a written date ("15 August 1769"): pass through.
        return Some(strip_inline(y));
    }
    let m = a.p(1).and_then(|m| m.trim().parse::<usize>().ok().and_then(month_name).or_else(|| {
        MONTHS.iter().find(|n| n.eq_ignore_ascii_case(m.trim())).copied()
    }));
    let d = a.p(2).and_then(|d| d.trim().parse::<u32>().ok());
    let mf = a.get("mf").is_some_and(|v| v.starts_with('y')) || a.p(3) == Some("mf=yes");
    Some(match (m, d) {
        (Some(m), Some(d)) if mf => format!("{m} {d}, {y}"),
        (Some(m), Some(d)) => format!("{d} {m} {y}"),
        (Some(m), None) => format!("{m} {y}"),
        _ => y.to_string(),
    })
}

/// Whole years between two (y, m, d) prefixes.
fn age_between(later: &[String], earlier: &[String]) -> Option<i32> {
    let num = |v: &[String], i: usize| v.get(i).and_then(|x| x.trim().parse::<i32>().ok());
    let (y2, y1) = (num(later, 0)?, num(earlier, 0)?);
    let (m2, d2) = (num(later, 1).unwrap_or(1), num(later, 2).unwrap_or(1));
    let (m1, d1) = (num(earlier, 1).unwrap_or(1), num(earlier, 2).unwrap_or(1));
    let mut age = y2 - y1;
    if (m2, d2) < (m1, d1) {
        age -= 1;
    }
    (0..150).contains(&age).then_some(age)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> String {
        crate::clean::clean_text(&strip(s))
    }

    #[test]
    fn apostrophes_survive() {
        assert_eq!(t("Napoleon's army didn't stop"), "Napoleon's army didn't stop");
        assert_eq!(t("'''Jupiter''' is ''big''"), "Jupiter is big");
        assert_eq!(t("[[Jupiter]]'s moons"), "Jupiter's moons");
        assert_eq!(t("'''''both'''''"), "both");
        assert_eq!(t("''''bold with apostrophe'''"), "'bold with apostrophe");
        assert_eq!(t("rock 'n' roll"), "rock 'n' roll");
    }

    #[test]
    fn convert_renders() {
        assert_eq!(t("a distance of {{convert|778.5|e6km|e6mi|abbr=on}}, with"), "a distance of 778.5 million km, with");
        assert_eq!(t("{{convert|5.2|AU}}"), "5.2 AU");
        assert_eq!(t("{{convert|10|to|20|km|mi}}"), "10 to 20 km");
        assert_eq!(t("{{convert|10|-|20|km}}"), "10–20 km");
        assert_eq!(t("{{cvt|30|C|F}}"), "30°C");
        assert_eq!(t("{{convert|6|ft|2|in|m}}"), "6 ft 2 in");
        assert_eq!(t("area of {{convert|1234567|km2|sqmi}}"), "area of 1,234,567 km²");
        assert_eq!(t("{{convert|2|by|3|m}}"), "2 × 3 m");
    }

    #[test]
    fn val_renders() {
        assert_eq!(t("{{val|11.862|u=years}}"), "11.862 years");
        assert_eq!(t("{{val|1.898|e=27|u=kg}}"), "1.898×10^27 kg");
        assert_eq!(t("{{val|1.2|0.3}}"), "1.2 ± 0.3");
        assert_eq!(t("{{val|6.02214076|e=23|u=mol-1}}"), "6.02214076×10^23 mol-1");
    }

    #[test]
    fn inline_templates() {
        assert_eq!(t("{{lang|fr|Bonaparte}}"), "Bonaparte");
        assert_eq!(t("{{lang-it|Napoleone di Buonaparte}}"), "Napoleone di Buonaparte");
        assert_eq!(t("{{nowrap|5 August}}"), "5 August");
        assert_eq!(t("{{circa|1500}}"), "c. 1500");
        assert_eq!(t("{{c.|1500}}"), "c. 1500");
        assert_eq!(t("{{birth date|1769|8|15}}"), "15 August 1769");
        assert_eq!(t("{{birth date|1769|8|15|mf=yes}}"), "August 15, 1769");
        assert_eq!(t("{{death date and age|1821|5|5|1769|8|15|df=y}}"), "5 May 1821 (aged 51)");
        assert_eq!(t("{{as of|2020}}, it"), "As of 2020, it");
        assert_eq!(t("1990{{ndash}}2000"), "1990–2000");
        assert_eq!(t("{{frac|1|2}}"), "1/2");
        assert_eq!(t("{{US$|500 million}}"), "US$500 million");
        assert_eq!(t("Jupiter{{'}}s"), "Jupiter's");
        assert_eq!(t("{{nowrap|{{convert|5|km}} long}}"), "5 km long");
        assert_eq!(t("{{lang|de|[[Kaiser]]}}"), "Kaiser");
    }

    #[test]
    fn templates_inside_link_text() {
        assert_eq!(t("the [[nth root|{{mvar|n}}th root]] of"), "the nth root of");
        assert_eq!(t("called [[Halushky|{{transl|uk|halushky}}]], or"), "called halushky, or");
    }

    #[test]
    fn stray_table_rows() {
        assert_eq!(t("External links\n{{s-start}}\n|-\n!colspan=\"3\"|Titles\n|-\n{{s-end}}"), "External links");
    }

    #[test]
    fn more_inline_templates() {
        assert_eq!(t("* {{annotated link|Jupiter}}"), "- Jupiter");
        assert_eq!(t("{{tmath|x^2}} grows"), "x^2 grows");
        assert_eq!(t("as {{harvtxt|Smith|2001}} notes"), "as Smith (2001) notes");
        assert_eq!(t("{{ISBN|978-0-00}}"), "ISBN 978-0-00");
        assert_eq!(t("{{color|red|warm}}"), "warm");
        assert_eq!(t("{{angbr|a}}"), "⟨a⟩");
    }

    #[test]
    fn math_kept_as_latex() {
        assert_eq!(t("energy <math>E = mc^2</math>, where"), "energy $E = mc^2$, where");
        assert_eq!(
            t("is\n:<math display=\"block\">F = G \\frac{m_1 m_2}{r^2}</math>\nwhere {{mvar|G}} is"),
            "is\n\n$$F = G \\frac{m_1 m_2}{r^2}$$\n\nwhere G is"
        );
        assert_eq!(t("x <math>a &lt; b\n + c</math>"), "x $a < b + c$");
        assert_eq!(t("x <math>\\text{\\$5}</math>"), "x $\\text{\\\\$5}$");
    }

    #[test]
    fn indented_math_is_display() {
        assert_eq!(
            t("change:\n:<math>\\Gamma = -\\frac{dT}{dz}</math>\nwhere <math>\\Gamma</math> is"),
            "change:\n$$\\Gamma = -\\frac{dT}{dz}$$\nwhere $\\Gamma$ is"
        );
        assert_eq!(t("costs $5"), "costs $5");
    }

    #[test]
    fn coords() {
        assert_eq!(t("{{coord|41.7593|-72.6736|display=title}}The Oak"), "The Oak");
        assert_eq!(t("located at {{coord|36|7|N|88|59|W|display=inline}}."), "located at 36°7′N 88°59′W.");
        assert_eq!(t("{{coord|36.12|-88.98|type:city}}"), "36.12°N 88.98°W");
    }

    #[test]
    fn junk_templates_dropped() {
        assert_eq!(t("x{{cite web|url=http://a|title=T}} y"), "x y");
        assert_eq!(t("x{{sfn|Smith|2001|p=4}} y"), "x y");
        assert_eq!(t("{{Infobox planet\n| name = Jupiter\n| mass = {{val|1|e=27}}\n}}Jupiter is"), "Jupiter is");
        assert_eq!(t("{{#if:x|y|z}}ok"), "ok");
    }

    #[test]
    fn pronunciation_shells_removed() {
        assert_eq!(t("Lake Omodeo ({{lang-it|Lago Omodeo}}, {{IPA-it|ˈlaːɡo|}}) is"), "Lake Omodeo (Lago Omodeo) is");
        assert_eq!(t("Olli Mäki ({{lang-fi|}}) is"), "Olli Mäki is");
        assert_eq!(t("Podolian dialect ({{IPA|x}}) is"), "Podolian dialect (x) is");
        assert_eq!(t("Foo ({{IPAc-en|f|u}}; {{respell|FOO}}) is"), "Foo is");
    }

    #[test]
    fn refs_comments_tags() {
        assert_eq!(t("a<ref>{{cite|x}} [[Atom]]</ref> b"), "a b");
        assert_eq!(t("a<ref name=\"n\" /> b"), "a b");
        assert_eq!(t("a<!-- note - with - dashes --> b"), "a b");
        assert_eq!(t("H<sub>2</sub>O"), "H2O");
        assert_eq!(t("x<br/>y"), "x y");
        assert_eq!(t("a &lt; b &amp; c&nbsp;d"), "a < b & c d");
        assert_eq!(t("if a < b then"), "if a < b then");
        assert_eq!(t("<nowiki>[[x]]</nowiki>"), "[[x]]");
        assert_eq!(t("__NOTOC__Text"), "Text");
    }

    #[test]
    fn markup_inside_links_and_headers() {
        assert_eq!(t("the coenzyme [[NADP+|NADP<sup>+</sup>]] to"), "the coenzyme NADP+ to");
        assert_eq!(t("[[Great Hall|National<br>Great Hall]]"), "National Great Hall");
        assert_eq!(t("[[Titanic|''RMS Titanic'']]"), "RMS Titanic");
        assert_eq!(
            t("intro\n=== Section 1: Power<span class=\"anchor\" id=\"S1\"></span> ===\nbody"),
            "intro\nSection 1: Power\nbody"
        );
        assert_eq!(t("x\n== History{{anchor|Hist}} ==\ny"), "x\nHistory\ny");
    }

    #[test]
    fn huge_positional_index_is_ignored() {
        // Minimised from "The Best of Sharon O'Neill" (unclosed {{flat list| in a table).
        let _ = t("{{|76727862\n|}\n=");
        let _ = t("{{x|99999999999=a}}");
    }

    #[test]
    fn odd_case_tags_dont_panic() {
        assert_eq!(t("a<ref>KÅẞ x</REF> b"), "a b");
        assert_eq!(t("a<ref>KÅẞ never closed"), "a");
        assert_eq!(t("<math>x^2</Math> y"), "$x^2$ y");
    }

    #[test]
    fn tables_and_lists() {
        assert_eq!(
            t("{| class=\"wikitable\"\n|-\n! Name !! Mass\n|-\n| style=\"x\" | [[Io]] || {{val|8.9|e=22|u=kg}}\n|}\nAfter"),
            "Name | Mass\nIo | 8.9×10^22 kg\n\nAfter"
        );
        assert_eq!(t("* one\n** two\n# three\n: indented\n#: sub"), "- one\n- two\n- three\nindented\nsub");
    }

    #[test]
    fn links() {
        assert_eq!(t("[[Hydrogen|hydrogen]] and [[Physics]]"), "hydrogen and Physics");
        assert_eq!(t("[[Category:X]] [[File:a.png|thumb|cap [[B]]]] text"), "text");
        assert_eq!(t("[[de:Jupiter]]text"), "text");
        assert_eq!(t("[[Paris, Texas|]]"), "Paris");
        assert_eq!(t("[http://x.org Site ''name'']"), "Site name");
        assert_eq!(t("[citation needed] [1]"), "[citation needed] [1]");
    }

    #[test]
    fn napoleon_lead() {
        let src = "'''Napoleon Bonaparte'''{{efn|...}} (born '''Napoleone di Buonaparte''';{{efn|x}} 15 August 1769{{snd}}5 May 1821), later known by his [[regnal name]] '''Napoleon&nbsp;I''', was a French general. Napoleon's legacy";
        assert_eq!(
            t(src),
            "Napoleon Bonaparte (born Napoleone di Buonaparte; 15 August 1769 – 5 May 1821), later known by his regnal name Napoleon I, was a French general. Napoleon's legacy"
        );
    }
}
