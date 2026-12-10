//! Search re-ranking on top of reciprocal rank fusion.
//!
//! RRF alone treats every corpus row alike, so a 3M-row patent dump or the
//! OEIS long tail can outrank the encyclopedia article people want. The
//! [`Ranker`] multiplies each fused score by a few priors:
//!
//! - popularity: distinct Wikipedia in-links (`lore links-rank` → rank.db),
//!   `1 + POP · ln(1 + indeg)`
//! - source: wikipedia 1.0, papers ~0.7, patents / sequences / tables ~0.4
//! - title: a big boost for an exact (normalized) title match, and a demotion
//!   for navigation pages (disambiguation, lists, given names) unless the query
//!   asks for one
//!
//! then caps patents in the top 10 unless the query mentions patents.

use std::collections::{HashMap, HashSet};

use crate::{clean_title, Hit};

/// Weight of the popularity prior per nat of in-degree.
pub const POP: f32 = 0.12;
/// Multiplier for an exact normalized title match.
pub const EXACT: f32 = 3.0;
/// Multiplier for navigation pages the query didn't ask for.
pub const NAV: f32 = 0.35;
/// Most patents allowed in the top [`PATENT_WINDOW`] unless asked for.
pub const PATENT_CAP: usize = 2;
pub const PATENT_WINDOW: usize = 10;

/// Prior weight of a source.
pub fn source_weight(source: &str) -> f32 {
    match source {
        "wikipedia" => 1.0,
        "openstax" | "ocw" | "nasa" => 0.85,
        "openalex" | "arxiv" | "s2orc" | "stackexchange" | "fineweb-edu" => 0.7,
        "patent" | "oeis" | "nist" | "gutenberg" | "materials-project" => 0.4,
        _ => 0.7,
    }
}

const STOP: &[&str] = &[
    "a", "an", "the", "of", "in", "on", "for", "to", "and", "or", "is", "are", "was", "were", "do", "does",
    "did", "how", "what", "why", "who", "when", "where", "which", "work", "works", "with", "by", "from",
];

/// How specific a query is, 0..=1: 0 for one or two content words, 1 from
/// four up. Specific queries ("neuro pid controller") often want a paper or
/// patent, so the source and popularity priors fade as this rises.
pub fn specificity(words: &[String]) -> f32 {
    let n = words.iter().filter(|w| !STOP.contains(&w.as_str())).count() as f32;
    ((n - 2.0) / 2.0).clamp(0.0, 1.0)
}

/// Lowercase alphanumerics, single spaces.
pub fn norm(s: &str) -> String {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Crude singular: "vaccines" → "vaccine", "black holes" → "black hole".
fn singular(s: &str) -> &str {
    match s.strip_suffix('s') {
        Some(r) if s.len() > 3 && !s.ends_with("ss") => r,
        _ => s,
    }
}

/// What kind of navigation page a title is, if any.
fn nav_kind(title: &str) -> Option<&'static str> {
    let t = title.to_lowercase();
    if t.ends_with("(disambiguation)") {
        Some("disambiguation")
    } else if t.ends_with("(given name)") || t.ends_with("(surname)") || t.ends_with("(name)") {
        Some("name")
    } else if t.starts_with("list of ") || t.starts_with("lists of ") {
        Some("list")
    } else if t.starts_with("outline of ") || t.starts_with("index of ") {
        Some("outline")
    } else if t.starts_with("timeline of ") || t.starts_with("glossary of ") {
        Some("timeline")
    } else {
        None
    }
}

/// Whether an article opening reads like a disambiguation page whose title has no
/// "(disambiguation)" suffix: "Python may refer to:", "Battery most often refers to:",
/// "AI commonly refers to artificial intelligence … may also refer to:".
pub fn is_disambiguation_text(head: &str) -> bool {
    let h: String = head.chars().take(300).collect::<String>().to_lowercase();
    ["may refer to", "may also refer to", "commonly refers to", "often refers to", "usually refers to"]
        .iter()
        .any(|p| h.contains(p))
}

/// Per-query ranking context.
pub struct Ranker {
    q: String,
    words: Vec<String>,
    /// slug → distinct in-links.
    indeg: HashMap<String, u32>,
    /// False → plain RRF (no priors), as before.
    priors: bool,
    spec: f32,
    /// slugs whose body reads as a disambiguation page (see [`is_disambiguation_text`]).
    nav: HashSet<String>,
}

impl Ranker {
    pub fn new(q: &str, indeg: HashMap<String, u32>) -> Self {
        let q = norm(q);
        let words = q.split(' ').filter(|w| !w.is_empty()).map(String::from).collect();
        let words: Vec<String> = words;
        let spec = specificity(&words);
        Self { q, words, indeg, priors: true, spec, nav: HashSet::new() }
    }

    /// No priors: plain reciprocal rank fusion.
    pub fn plain() -> Self {
        Self { q: String::new(), words: vec![], indeg: HashMap::new(), priors: false, spec: 0.0, nav: HashSet::new() }
    }

    /// Mark these slugs as disambiguation pages by their body.
    pub fn with_nav(mut self, nav: HashSet<String>) -> Self {
        self.nav = nav;
        self
    }

    fn asks(&self, w: &[&str]) -> bool {
        self.words.iter().any(|x| w.contains(&x.as_str()))
    }

    /// Normalized title equals the query (modulo a plural s on either side).
    pub fn exact(&self, title: &str) -> bool {
        if self.q.is_empty() {
            return false;
        }
        let t = norm(clean_title(title));
        t == self.q || singular(&t) == singular(&self.q)
    }

    /// Multiplier applied to a hit's fused score.
    pub fn prior(&self, h: &Hit) -> f32 {
        if !self.priors {
            return 1.0;
        }
        let n = self.indeg.get(&h.slug).copied().unwrap_or(0) as f32;
        let w = source_weight(&h.source);
        let w = w + (1.0 - w) * self.spec;
        let mut m = w * (1.0 + POP * (1.0 - self.spec) * n.ln_1p());
        // a disambiguation page titled just "Mercury" is not the exact answer to "mercury"
        if self.exact(&h.title) && !self.nav.contains(&h.slug) {
            m *= EXACT;
        }
        let asked = |k: &str| match k {
            "disambiguation" => self.asks(&["disambiguation"]),
            "name" => self.asks(&["name", "surname", "given"]),
            "list" => self.asks(&["list", "lists"]),
            "outline" => self.asks(&["outline", "index"]),
            "timeline" => self.asks(&["timeline", "glossary", "history"]),
            _ => false,
        };
        let kind = nav_kind(&h.title).or_else(|| self.nav.contains(&h.slug).then_some("disambiguation"));
        if let Some(k) = kind {
            if !asked(k) {
                m *= NAV;
            }
        }
        m
    }

    fn wants_patents(&self) -> bool {
        self.asks(&["patent", "patents", "uspto"])
    }

    /// Sort `(hit, fused score)` by score × prior, highest first, then apply
    /// the patent cap. `pinned` stays first regardless.
    pub fn order(&self, scored: Vec<(Hit, f32)>, pinned: Option<&str>) -> Vec<Hit> {
        let mut v: Vec<(Hit, f32)> = scored.into_iter().map(|(h, s)| {
            let p = self.prior(&h);
            (h, s * p)
        }).collect();
        v.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.slug.cmp(&b.0.slug)));
        if let Some(p) = pinned {
            if let Some(i) = v.iter().position(|(h, _)| h.slug == p) {
                let e = v.remove(i);
                v.insert(0, e);
            }
        }
        let hits: Vec<Hit> = v.into_iter().map(|(h, _)| h).collect();
        if !self.priors || self.wants_patents() || self.spec >= 1.0 {
            return hits;
        }
        cap_source(hits, "patent", PATENT_CAP, PATENT_WINDOW)
    }
}

/// Keep at most `cap` hits from `source` in the first `window`; the overflow
/// moves to just after the window, in order.
pub fn cap_source(hits: Vec<Hit>, source: &str, cap: usize, window: usize) -> Vec<Hit> {
    let (mut head, mut over, mut tail) = (Vec::new(), Vec::new(), Vec::new());
    let mut seen = 0;
    for h in hits {
        if head.len() >= window {
            tail.push(h);
        } else if h.source == source {
            seen += 1;
            if seen > cap { over.push(h) } else { head.push(h) }
        } else {
            head.push(h);
        }
    }
    head.extend(over);
    head.extend(tail);
    head
}
