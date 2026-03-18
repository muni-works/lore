use anyhow::{Context, Result, bail};
use serde_json::json;
use std::thread;
use std::time::Duration;
use tracing::instrument;

/// Trait for LLM text generation.
pub trait LlmClient {
    fn generate(&self, system: &str, user: &str) -> Result<String>;
}

/// Anthropic Claude API client (blocking).
pub struct ClaudeClient {
    api_key: String,
    model: String,
    client: reqwest::blocking::Client,
}

impl ClaudeClient {
    /// Create a new Claude client.
    ///
    /// If `api_key` is empty, reads from `ANTHROPIC_API_KEY` env var.
    /// Default model is `claude-sonnet-4-20250514`.
    pub fn new(api_key: String, model: String) -> Result<Self> {
        let api_key = if api_key.is_empty() {
            std::env::var("ANTHROPIC_API_KEY")
                .context("ANTHROPIC_API_KEY not set and no api_key provided")?
        } else {
            api_key
        };

        let model = if model.is_empty() {
            "claude-sonnet-4-20250514".to_string()
        } else {
            model
        };

        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()?;

        Ok(Self {
            api_key,
            model,
            client,
        })
    }
}

impl LlmClient for ClaudeClient {
    #[instrument(skip(self, system, user), fields(model = %self.model, prompt_len = user.len()))]
    fn generate(&self, system: &str, user: &str) -> Result<String> {
        let body = json!({
            "model": self.model,
            "max_tokens": 4096,
            "system": system,
            "messages": [{"role": "user", "content": user}],
        });

        let resp = self.post_with_retry(&body)?;

        let text = resp
            .get("content")
            .and_then(|c| c.as_array())
            .and_then(|arr| arr.first())
            .and_then(|block| block.get("text"))
            .and_then(|t| t.as_str())
            .context("unexpected response format: missing content[0].text")?;

        Ok(text.to_string())
    }
}

impl ClaudeClient {
    fn post_with_retry(&self, body: &serde_json::Value) -> Result<serde_json::Value> {
        let do_request = || -> Result<reqwest::blocking::Response> {
            Ok(self
                .client
                .post("https://api.anthropic.com/v1/messages")
                .header("x-api-key", &self.api_key)
                .header("anthropic-version", "2023-06-01")
                .header("content-type", "application/json")
                .json(body)
                .send()?)
        };

        let resp = do_request()?;

        if resp.status().as_u16() == 429 {
            tracing::warn!("rate limited (429), sleeping 10s and retrying");
            thread::sleep(Duration::from_secs(10));
            let resp = do_request()?;
            let status = resp.status();
            let json: serde_json::Value = resp.json()?;
            if !status.is_success() {
                bail!("claude API error {status}: {json}");
            }
            return Ok(json);
        }

        let status = resp.status();
        let json: serde_json::Value = resp.json()?;
        if !status.is_success() {
            bail!("claude API error {status}: {json}");
        }
        Ok(json)
    }
}
