//! OpenAI-compatible `/v1/embeddings` client (tang, TEI's OpenAI route, etc).

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::Embedder;

/// Qwen3-Embedding query instruction. Documents are embedded bare.
pub const QUERY_INSTRUCT: &str =
    "Instruct: Given a web search query, retrieve relevant passages that answer the query\nQuery:";

pub struct OpenAiEmbedder {
    client: reqwest::blocking::Client,
    base_url: String,
    model: String,
    dims: usize,
    key: Option<String>,
}

#[derive(Serialize)]
struct Req<'a> {
    model: &'a str,
    input: &'a [String],
    dimensions: usize,
}

#[derive(Deserialize)]
struct Resp {
    data: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    index: usize,
    embedding: Vec<f32>,
}

impl OpenAiEmbedder {
    pub fn new(base_url: &str, model: &str, dims: usize, timeout: std::time::Duration) -> Self {
        Self {
            client: reqwest::blocking::Client::builder()
                .timeout(timeout)
                .build()
                .expect("failed to build HTTP client"),
            base_url: base_url.trim_end_matches('/').to_string(),
            model: model.to_string(),
            dims,
            // bearer token for keyed servers (tang on a non-loopback address)
            key: std::env::var("LORE_EMBED_KEY").ok().filter(|k| !k.trim().is_empty()),
        }
    }

    /// Embed a search query (adds the model's query instruction).
    pub fn embed_query(&self, q: &str) -> Result<Vec<f32>> {
        self.embed(&format!("{QUERY_INSTRUCT}{q}"))
    }
}

impl Embedder for OpenAiEmbedder {
    fn embed(&self, text: &str) -> Result<Vec<f32>> {
        self.embed_batch(&[text.to_string()])?
            .into_iter()
            .next()
            .context("empty embeddings response")
    }

    fn dimensions(&self) -> usize {
        self.dims
    }

    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(vec![]);
        }
        let mut req = self.client.post(format!("{}/v1/embeddings", self.base_url));
        if let Some(k) = &self.key {
            req = req.bearer_auth(k.trim());
        }
        let resp = req
            .json(&Req {
                model: &self.model,
                input: texts,
                dimensions: self.dims,
            })
            .send()
            .context("failed to reach embeddings server")?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().unwrap_or_default();
            bail!("embeddings server returned {status}: {body}");
        }
        let mut r: Resp = resp.json().context("bad embeddings response")?;
        if r.data.len() != texts.len() {
            bail!("expected {} embeddings, got {}", texts.len(), r.data.len());
        }
        r.data.sort_by_key(|i| i.index);
        let out: Vec<Vec<f32>> = r.data.into_iter().map(|i| i.embedding).collect();
        if let Some(v) = out.iter().find(|v| v.len() != self.dims) {
            bail!("expected {}-dim embeddings, got {}", self.dims, v.len());
        }
        Ok(out)
    }
}
