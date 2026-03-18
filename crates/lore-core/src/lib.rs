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
