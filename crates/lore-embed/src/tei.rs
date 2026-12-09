//! HuggingFace Text Embeddings Inference (TEI) client.
//!
//! TEI is a high-performance embedding server with continuous batching,
//! flash attention, and CUDA graphs. 5-10x faster than ollama for embeddings.

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::Embedder;

const EXPECTED_DIMS: usize = 768;

pub struct TeiEmbedder {
    client: reqwest::blocking::Client,
    base_url: String,
}

#[derive(Serialize)]
struct TeiRequest<'a> {
    inputs: &'a [String],
    truncate: bool,
}

impl TeiEmbedder {
    pub fn new(base_url: &str) -> Self {
        Self {
            client: reqwest::blocking::Client::builder()
                .timeout(std::time::Duration::from_secs(120))
                .build()
                .expect("failed to build HTTP client"),
            base_url: base_url.to_string(),
        }
    }

    /// Default: TEI on localhost:8090
    pub fn default_local() -> Self {
        Self::new("http://localhost:8090")
    }
}

impl Embedder for TeiEmbedder {
    fn embed(&self, text: &str) -> Result<Vec<f32>> {
        let batch = self.embed_batch(&[text.to_string()])?;
        batch.into_iter().next().context("empty response from TEI")
    }

    fn dimensions(&self) -> usize {
        EXPECTED_DIMS
    }

    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(vec![]);
        }

        let url = format!("{}/embed", self.base_url);
        let req = TeiRequest {
            inputs: texts,
            truncate: true,
        };

        let resp = self
            .client
            .post(&url)
            .json(&req)
            .send()
            .context("failed to reach TEI server")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().unwrap_or_default();
            bail!("TEI returned {status}: {body}");
        }

        let embeddings: Vec<Vec<f32>> = resp.json().context("failed to parse TEI response")?;

        if embeddings.len() != texts.len() {
            bail!(
                "expected {} embeddings, got {}",
                texts.len(),
                embeddings.len()
            );
        }

        Ok(embeddings)
    }
}
