//! Embedding pipeline for lore articles.
//!
//! Uses nomic-embed-text (768-dim) via ollama to embed articles for similarity
//! search, deduplication, and cross-domain dreaming.

pub mod ollama;
pub mod openai;
pub mod vecstore;
pub mod pipeline;
pub mod similarity;
pub mod tei;

/// Trait for embedding text into a fixed-dimension vector.
pub trait Embedder {
    fn embed(&self, text: &str) -> anyhow::Result<Vec<f32>>;
    fn dimensions(&self) -> usize;

    /// Embed multiple texts in one API call. Default falls back to one-at-a-time.
    fn embed_batch(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        texts.iter().map(|t| self.embed(t)).collect()
    }
}
