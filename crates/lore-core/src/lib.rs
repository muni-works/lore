pub mod paths;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Cognitive stage in the lore pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    /// Real source documents: papers, textbooks, patents, web text.
    Raw,
    /// NREM-inspired compressed rewrites — core knowledge distilled.
    Compressed,
    /// Cross-domain synthesis — connections between unrelated fields.
    Dreamed,
    /// Same concept at multiple complexity levels.
    Leveled,
}

impl Stage {
    pub fn as_str(&self) -> &'static str {
        match self {
            Stage::Raw => "raw",
            Stage::Compressed => "compressed",
            Stage::Dreamed => "dreamed",
            Stage::Leveled => "leveled",
        }
    }
}

impl std::fmt::Display for Stage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Complexity level for leveled articles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Complexity {
    /// Introductory — plain language, intuition-first.
    Intro = 1,
    /// Intermediate — standard undergraduate level.
    Intermediate = 2,
    /// Expert — full rigor, assumes domain knowledge.
    Expert = 3,
}

/// The source a raw article was collected from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Arxiv,
    FinewebEdu,
    S2orc,
    Openstax,
    Patent,
    Wikipedia,
    StackExchange,
    Nasa,
    Nist,
    MaterialsProject,
    OpenAlex,
    Oeis,
    Gutenberg,
    Ocw,
    AskNature,
    Github,
    Thingiverse,
    Other(String),
}

impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Source::Arxiv => write!(f, "arxiv"),
            Source::FinewebEdu => write!(f, "fineweb-edu"),
            Source::S2orc => write!(f, "s2orc"),
            Source::Openstax => write!(f, "openstax"),
            Source::Patent => write!(f, "patent"),
            Source::Wikipedia => write!(f, "wikipedia"),
            Source::StackExchange => write!(f, "stackexchange"),
            Source::Nasa => write!(f, "nasa"),
            Source::Nist => write!(f, "nist"),
            Source::MaterialsProject => write!(f, "materials-project"),
            Source::OpenAlex => write!(f, "openalex"),
            Source::Oeis => write!(f, "oeis"),
            Source::Gutenberg => write!(f, "gutenberg"),
            Source::Ocw => write!(f, "ocw"),
            Source::AskNature => write!(f, "asknature"),
            Source::Github => write!(f, "github"),
            Source::Thingiverse => write!(f, "thingiverse"),
            Source::Other(s) => write!(f, "{s}"),
        }
    }
}

/// Relationship between two articles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LinkRelation {
    /// Compressed article simplifies the source.
    Simplifies,
    /// Dreamed article bridges two domains.
    DreamsFrom,
    /// Leveled articles are siblings at different complexity.
    Levels,
    /// Topical similarity (from embedding KNN or entity overlap).
    SeeAlso,
    /// Explicit citation from source paper.
    Cites,
}

/// An article in the lore corpus.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Article {
    /// SEO-friendly slug, used as primary key and URL path.
    pub slug: String,
    pub title: String,
    /// Article body in markdown.
    pub body: String,
    pub stage: Stage,
    pub source: Source,
    /// Slug of the parent article (for compressed/dreamed/leveled).
    pub parent_slug: Option<String>,
    /// Second parent for dreamed articles (cross-domain bridge).
    pub parent2_slug: Option<String>,
    pub complexity: Option<Complexity>,
    pub domains: Vec<String>,
    /// Quality score from the filter pipeline (0.0 - 1.0).
    pub quality: Option<f32>,
    /// Approximate token count.
    pub tokens: Option<u32>,
    pub created_at: DateTime<Utc>,
}

impl Article {
    /// Create a slug from a title.
    pub fn slugify(title: &str) -> String {
        slug::slugify(title)
    }
}

/// The slug a search query (or a redirect title) maps to: lowercase, runs of
/// non-alphanumerics collapsed to one `-`. Unlike [`Article::slugify`] it keeps
/// non-ASCII letters. Search's exact-slug pin and the alias table share it.
pub fn query_slug(q: &str) -> String {
    let mut out = String::new();
    for c in q.trim().chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

/// The reader's id for a section heading: [`query_slug`] without apostrophes
/// (the import dropped them from bodies, so `Jupiter's moons` reads `Jupiters moons`).
/// Never empty. Shared by `images-build` and the web reader so image anchors line up.
pub fn section_id(title: &str) -> String {
    let s = query_slug(&title.replace(['\'', '’'], ""));
    if s.is_empty() { "section".into() } else { s }
}

/// True for titles that are really identifiers (`W2033442379`, `7034926`,
/// `2108.09675v1`): no spaces, and mostly digits. Bulk imports keyed by
/// filename get these; the real title is usually the body's first line.
pub fn title_is_id(title: &str) -> bool {
    let t = title.trim();
    let n = t.chars().count();
    let digits = t.chars().filter(char::is_ascii_digit).count();
    // pure numbers of 4 digits or fewer are years ("1984"), real titles
    if digits == n && n <= 4 {
        return false;
    }
    // content hashes (s2orc sha1 = 40 hex, sha256 = 64 hex); may be digit-light
    if matches!(n, 32 | 40 | 64) && t.chars().all(|c| c.is_ascii_hexdigit()) {
        return true;
    }
    n > 0 && n <= 32 && !t.contains(char::is_whitespace) && digits * 2 >= n
}

/// A readable title for an article whose stored title is an identifier:
/// the body's first non-empty line, if it looks like a title. `None` when the
/// stored title is fine or the body has nothing better.
pub fn title_from_body(title: &str, body: &str) -> Option<String> {
    if !title_is_id(title) {
        return None;
    }
    let line = body.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line.trim_start_matches('#').trim();
    let n = line.chars().count();
    (3..=200).contains(&n).then(|| line.to_string()).filter(|l| !title_is_id(l))
}

/// A named entity extracted from articles.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entity {
    pub id: String,
    pub name: String,
    pub domain: Option<String>,
    /// How many articles mention this entity.
    pub frequency: u32,
}

/// A link between two articles.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArticleLink {
    pub src_slug: String,
    pub dst_slug: String,
    pub relation: LinkRelation,
}

/// An edge in the entity knowledge graph.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntityEdge {
    pub src_id: String,
    pub dst_id: String,
    /// Co-occurrence weight.
    pub weight: f32,
}

// ──────────────────────────────────────────────────────────────────────
// Licensing
// ──────────────────────────────────────────────────────────────────────

/// License identifiers (SPDX where one exists, `LicenseRef-*` otherwise).
pub mod license {
    pub const CC_BY_SA_4: &str = "CC-BY-SA-4.0";
    pub const CC_BY_4: &str = "CC-BY-4.0";
    pub const CC_BY_NC_SA_4: &str = "CC-BY-NC-SA-4.0";
    pub const CC0: &str = "CC0-1.0";
    pub const ODC_BY: &str = "ODC-By-1.0";
    /// US public domain (federal government works, expired copyright).
    pub const PUBLIC_DOMAIN: &str = "LicenseRef-public-domain";
    /// arXiv's default non-exclusive distribution license (no reuse grant).
    pub const ARXIV_NONEXCLUSIVE: &str = "LicenseRef-arxiv-nonexclusive";
    /// Per-paper arXiv license that we did not capture.
    pub const ARXIV_UNKNOWN: &str = "LicenseRef-arxiv-unknown";
    /// Semantic Scholar API license agreement.
    pub const S2_API: &str = "LicenseRef-semantic-scholar-api";
    /// Not known; treat as all rights reserved.
    pub const UNKNOWN: &str = "LicenseRef-unknown";
}

/// Default license for a `source` column value. Derived in code so the
/// 10M-row table never needs a license column rewrite; rows whose license
/// differs carry an override in `articles.license`.
pub fn default_license(source: &str) -> &'static str {
    use license::*;
    match source {
        "wikipedia" => CC_BY_SA_4,
        "stackexchange" => CC_BY_SA_4,
        "oeis" => CC_BY_SA_4,
        "arxiv" => ARXIV_UNKNOWN,
        "fineweb-edu" => ODC_BY,
        "s2orc" => S2_API,
        "openstax" => CC_BY_4,
        "wikibooks" => CC_BY_SA_4,
        "materials-project" => CC_BY_4,
        "openalex" => CC0,
        "ocw" | "mit-ocw" => CC_BY_NC_SA_4,
        "patent" | "nasa" | "gutenberg" => PUBLIC_DOMAIN,
        // NIST Standard Reference Data is copyrighted (15 USC 290e), not PD.
        "nist" => UNKNOWN,
        // per-item licenses we don't capture yet; synthetic cross-source mixes.
        _ => UNKNOWN,
    }
}

/// The license that applies to a row: the override if set, else the source default.
pub fn effective_license(source: &str, license_override: Option<&str>) -> String {
    match license_override {
        Some(l) if !l.is_empty() => l.to_string(),
        _ => default_license(source).to_string(),
    }
}

/// Map an arXiv license URL (from the OAI `arXiv` metadata `<license>` tag)
/// to an identifier. Returns `ARXIV_NONEXCLUSIVE` for arXiv's own license.
pub fn arxiv_license_from_url(url: &str) -> &'static str {
    use license::*;
    let u = url.trim().trim_end_matches('/').to_ascii_lowercase();
    if u.contains("arxiv.org/licenses/nonexclusive-distrib") {
        return ARXIV_NONEXCLUSIVE;
    }
    if u.contains("publicdomain/zero") {
        return CC0;
    }
    let ver = if u.ends_with("/4.0") { "4.0" } else if u.ends_with("/3.0") { "3.0" } else { "" };
    let kind = ["by-nc-nd", "by-nc-sa", "by-nc", "by-sa", "by"]
        .into_iter()
        .find(|k| u.contains(&format!("/licenses/{k}/")));
    match (kind, ver) {
        (Some("by"), "4.0") => CC_BY_4,
        (Some("by-sa"), "4.0") => CC_BY_SA_4,
        (Some("by-nc-sa"), "4.0") => CC_BY_NC_SA_4,
        (Some("by"), "3.0") => "CC-BY-3.0",
        (Some("by-sa"), "3.0") => "CC-BY-SA-3.0",
        (Some("by-nc-sa"), "3.0") => "CC-BY-NC-SA-3.0",
        (Some("by-nc"), "4.0") => "CC-BY-NC-4.0",
        (Some("by-nc-nd"), "4.0") => "CC-BY-NC-ND-4.0",
        _ => ARXIV_UNKNOWN,
    }
}

/// Stable 64-bit FNV-1a hash. Used for deterministic train/val splits;
/// `DefaultHasher` is not stable across Rust releases.
pub fn fnv1a64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Deterministic split: `"val"` for roughly `val_frac` of keys, else `"train"`.
pub fn split_for(key: &str, val_frac: f64) -> &'static str {
    let bucket = fnv1a64(key) % 10_000;
    if (bucket as f64) < val_frac * 10_000.0 { "val" } else { "train" }
}

#[cfg(test)]
mod license_tests {
    use super::*;

    #[test]
    fn defaults() {
        assert_eq!(default_license("wikipedia"), "CC-BY-SA-4.0");
        assert_eq!(default_license("nasa"), license::PUBLIC_DOMAIN);
        assert_eq!(default_license("dreamed"), license::UNKNOWN);
        assert_eq!(effective_license("arxiv", Some("CC-BY-4.0")), "CC-BY-4.0");
        assert_eq!(effective_license("arxiv", None), license::ARXIV_UNKNOWN);
    }

    #[test]
    fn arxiv_urls() {
        assert_eq!(arxiv_license_from_url("http://creativecommons.org/licenses/by/4.0/"), "CC-BY-4.0");
        assert_eq!(arxiv_license_from_url("http://creativecommons.org/licenses/by-nc-sa/4.0/"), "CC-BY-NC-SA-4.0");
        assert_eq!(arxiv_license_from_url("http://creativecommons.org/publicdomain/zero/1.0/"), "CC0-1.0");
        assert_eq!(
            arxiv_license_from_url("http://arxiv.org/licenses/nonexclusive-distrib/1.0/"),
            license::ARXIV_NONEXCLUSIVE
        );
    }

    #[test]
    fn split_is_stable() {
        assert_eq!(fnv1a64(""), 0xcbf29ce484222325);
        assert_eq!(split_for("x", 0.0), "train");
        assert_eq!(split_for("x", 1.0), "val");
        let val = (0..10_000).filter(|i| split_for(&i.to_string(), 0.05) == "val").count();
        assert!((300..700).contains(&val), "{val}");
    }
}

#[cfg(test)]
mod title_tests {
    use super::*;

    #[test]
    fn ids() {
        for t in [
            "W2033442379",
            "7034926",
            "2108.09675v1",
            "a126972",
            "fdbe1cbd1b9a0ff5f8d1e1d4d0b7a0f2c3e4d5ab",
            "abcdefabcdefabcdefabcdefabcdefabcdefabcd",
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        ] {
            assert!(title_is_id(t), "{t}");
        }
        for t in ["Entropy", "General Relativity", "C++", "1984", "H2O", "2006", "deadbeef", "Facade"] {
            assert!(!title_is_id(t), "{t}");
        }
    }

    #[test]
    fn from_body() {
        let body = "\nLIGO and the Detection of Gravitational Waves\n\nThe idea of…";
        assert_eq!(
            title_from_body("W2033442379", body).as_deref(),
            Some("LIGO and the Detection of Gravitational Waves")
        );
        assert_eq!(title_from_body("Entropy", body), None);
        assert_eq!(title_from_body("W1", "# Heading\nx").as_deref(), Some("Heading"));
        assert_eq!(title_from_body("W1", &"x".repeat(300)), None);
        assert_eq!(title_from_body("W1", "12345\nbody"), None);
    }
}
