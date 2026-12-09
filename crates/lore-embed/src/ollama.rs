use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tracing::instrument;

use crate::Embedder;

const DEFAULT_MODEL: &str = "nomic-embed-text";
const DEFAULT_BASE_URL: &str = "http://localhost:11434";
const MAX_INPUT_CHARS: usize = 8000;
const EXPECTED_DIMS: usize = 768;

/// Embedder that calls a local ollama instance.
pub struct OllamaEmbedder {
    client: reqwest::blocking::Client,
    model: String,
    base_url: String,
}

#[derive(Serialize)]
struct EmbedRequest<'a> {
    model: &'a str,
    input: &'a str,
}

#[derive(Serialize)]
struct EmbedBatchRequest<'a> {
    model: &'a str,
    input: &'a [String],
}

#[derive(Deserialize)]
struct EmbedResponse {
    embeddings: Vec<Vec<f32>>,
}

impl OllamaEmbedder {
    /// Create a new embedder with default settings (nomic-embed-text on localhost:11434).
    pub fn new() -> Self {
        Self {
            client: reqwest::blocking::Client::new(),
            model: DEFAULT_MODEL.to_string(),
            base_url: DEFAULT_BASE_URL.to_string(),
        }
    }

    /// Create a new embedder with a custom model and base URL.
    pub fn with_config(model: impl Into<String>, base_url: impl Into<String>) -> Self {
        Self {
            client: reqwest::blocking::Client::new(),
            model: model.into(),
            base_url: base_url.into(),
        }
    }
}

impl Embedder for OllamaEmbedder {
    #[instrument(skip(self, text), fields(model = %self.model, text_len = text.len()))]
    fn embed(&self, text: &str) -> Result<Vec<f32>> {
        // Truncate to model's approximate char limit.
        let truncated = if text.len() > MAX_INPUT_CHARS {
            &text[..MAX_INPUT_CHARS]
        } else {
            text
        };

        let url = format!("{}/api/embed", self.base_url);
        let req = EmbedRequest {
            model: &self.model,
            input: truncated,
        };

        let resp = self
            .client
            .post(&url)
            .json(&req)
            .send()
            .context("failed to reach ollama")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().unwrap_or_default();
            bail!("ollama returned {status}: {body}");
        }

        let parsed: EmbedResponse = resp.json().context("failed to parse ollama response")?;

        let embedding = parsed
            .embeddings
            .into_iter()
            .next()
            .context("ollama returned empty embeddings array")?;

        if embedding.len() != EXPECTED_DIMS {
            bail!(
                "expected {EXPECTED_DIMS}-dim embedding, got {}-dim",
                embedding.len()
            );
        }

        Ok(embedding)
    }

    fn dimensions(&self) -> usize {
        EXPECTED_DIMS
    }

    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(vec![]);
        }

        // Truncate each text
        let truncated: Vec<String> = texts
            .iter()
            .map(|t| {
                if t.len() > MAX_INPUT_CHARS {
                    t[..MAX_INPUT_CHARS].to_string()
                } else {
                    t.clone()
                }
            })
            .collect();

        let url = format!("{}/api/embed", self.base_url);
        let req = EmbedBatchRequest {
            model: &self.model,
            input: &truncated,
        };

        let resp = self
            .client
            .post(&url)
            .json(&req)
            .send()
            .context("failed to reach ollama")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().unwrap_or_default();
            bail!("ollama returned {status}: {body}");
        }

        let parsed: EmbedResponse = resp.json().context("failed to parse ollama response")?;

        if parsed.embeddings.len() != texts.len() {
            bail!(
                "expected {} embeddings, got {}",
                texts.len(),
                parsed.embeddings.len()
            );
        }

        for (i, emb) in parsed.embeddings.iter().enumerate() {
            if emb.len() != EXPECTED_DIMS {
                bail!(
                    "embedding {i}: expected {EXPECTED_DIMS}-dim, got {}-dim",
                    emb.len()
                );
            }
        }

        Ok(parsed.embeddings)
    }
}
