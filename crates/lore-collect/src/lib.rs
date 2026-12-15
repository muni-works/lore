//! Source collectors for the lore corpus.
//!
//! Each collector downloads and cleans documents from a specific source,
//! inserting them as raw-stage articles into the lore database.

pub mod arxiv;
pub mod asknature;
pub mod clean;
pub mod fineweb;
pub mod gaia;
pub mod github;
pub mod gutenberg;
pub mod ocw;
pub mod oeis;
pub mod openstax;
pub mod patent;
pub mod redpajama_arxiv;
pub mod s2orc;
pub mod stackexchange;
pub mod textbooks;
pub mod thingiverse;
pub mod wikiimages;
pub mod wikilinks;
pub mod wikipedia;
pub mod wikiimport;
pub mod wikirebody;
pub mod wikidata;
pub mod wikitext;

/// Statistics returned by a collector run.
#[derive(Debug, Default)]
pub struct CollectStats {
    pub inserted: usize,
    pub skipped: usize,
    pub errors: usize,
}

/// Trait for corpus collectors.
///
/// Each implementation knows how to fetch documents from one source
/// and insert them as raw articles into the lore database.
pub trait Collector {
    /// Human-readable name of this collector.
    fn name(&self) -> &str;

    /// Collect articles and insert them into `db`.
    ///
    /// If `limit` is `Some(n)`, stop after inserting `n` articles.
    fn collect(&self, db: &lore_db::LoreDb, limit: Option<usize>) -> anyhow::Result<CollectStats>;
}

pub use arxiv::ArxivCollector;
pub use asknature::AskNatureCollector;
pub use fineweb::FinewebEduCollector;
pub use gaia::CorpusImporter;
pub use github::GithubCollector;
pub use gutenberg::GutenbergCollector;
pub use openstax::OpenstaxCollector;
pub use patent::PatentCollector;
pub use s2orc::S2orcCollector;
pub use ocw::OcwCollector;
pub use oeis::OeisCollector;
pub use stackexchange::StackExchangeCollector;
pub use thingiverse::ThingiverseCollector;
pub use redpajama_arxiv::RedPajamaArxivCollector;
pub use wikipedia::WikipediaCollector;
