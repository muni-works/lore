use anyhow::{Context, Result, bail};
use serde_json::json;
use std::thread;
use std::time::Duration;
use tracing::instrument;

/// Trait for LLM text generation. `Sync` so the pipeline can share one client across workers.
pub trait LlmClient: Send + Sync {
    fn generate(&self, system: &str, user: &str) -> Result<String>;
}

/// An error that should stop a whole run (bad key, wrong endpoint), not just skip an article.
/// Wrapped in an `anyhow::Error`; find it with `downcast_ref::<Fatal>()`.
#[derive(Debug)]
pub struct Fatal(pub String);

impl std::fmt::Display for Fatal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Fatal {}

/// OpenAI-compatible `/v1/chat/completions` client (tang-llm serve, vLLM, llama.cpp, ...).
///
/// Retries connection errors, 429 and 5xx with exponential backoff. A 401/403/404 is
/// [`Fatal`]. A completion cut off by `max_tokens`, an empty one, or one with leftover
/// `<think>` tags is an error, so a truncated rewrite is never written (resumability keys on
/// the child row existing, which would make a bad row permanent).
pub struct OpenAiClient {
    client: reqwest::blocking::Client,
    url: String,
    model: String,
    key: Option<String>,
    pub max_tokens: u32,
    pub temperature: f32,
    pub retries: u32,
    pub backoff: Duration,
}

impl OpenAiClient {
    /// `base_url` is the server root (`http://mew:8911`) or already ends in `/v1`.
    /// `key` is sent as a bearer token; the caller reads it from the environment.
    pub fn new(base_url: &str, model: &str, key: Option<String>, timeout: Duration) -> Result<Self> {
        let base = base_url.trim_end_matches('/');
        let base = base.strip_suffix("/v1").unwrap_or(base);
        Ok(Self {
            client: reqwest::blocking::Client::builder().timeout(timeout).build()?,
            url: format!("{base}/v1/chat/completions"),
            model: model.to_string(),
            key: key.map(|k| k.trim().to_string()).filter(|k| !k.is_empty()),
            max_tokens: 2048,
            temperature: 0.7,
            retries: 5,
            backoff: Duration::from_secs(2),
        })
    }

    fn body(&self, system: &str, user: &str) -> serde_json::Value {
        let mut body = json!({
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": user},
            ],
            "max_tokens": self.max_tokens,
            "temperature": self.temperature,
            // Qwen3-style hybrid models: no reasoning block, straight to the answer.
            "chat_template_kwargs": {"enable_thinking": false},
            "stream": false,
        });
        if !self.model.is_empty() {
            body["model"] = json!(self.model);
        }
        body
    }

    /// One attempt. `Ok(Err(e))` is retryable, `Err(e)` is not.
    fn attempt(&self, body: &serde_json::Value) -> Result<Result<String>> {
        let mut req = self.client.post(&self.url).json(body);
        if let Some(k) = &self.key {
            req = req.bearer_auth(k);
        }
        let resp = match req.send() {
            Ok(r) => r,
            Err(e) => return Ok(Err(anyhow::Error::new(e).context("request failed"))),
        };
        let status = resp.status();
        let text = resp.text().unwrap_or_default();
        let snippet: String = text.chars().take(300).collect();
        match status.as_u16() {
            200..=299 => {}
            401 | 403 | 404 => {
                return Err(anyhow::Error::new(Fatal(format!("chat server {status}: {snippet}"))));
            }
            429 | 500..=599 => return Ok(Err(anyhow::anyhow!("chat server {status}: {snippet}"))),
            _ => bail!("chat server {status}: {snippet}"),
        }
        let json: serde_json::Value = match serde_json::from_str(&text) {
            Ok(j) => j,
            Err(e) => return Ok(Err(anyhow::anyhow!("bad json from chat server ({e}): {snippet}"))),
        };
        parse_completion(&json).map(Ok)
    }
}

/// Pull the text out of a chat completion, rejecting truncated, empty or reasoning-only output.
pub fn parse_completion(json: &serde_json::Value) -> Result<String> {
    let choice = json
        .get("choices")
        .and_then(|c| c.get(0))
        .context("chat response has no choices")?;
    if choice.get("finish_reason").and_then(|f| f.as_str()) == Some("length") {
        bail!("completion hit max_tokens (truncated), not writing it");
    }
    let content = choice
        .pointer("/message/content")
        .and_then(|c| c.as_str())
        .unwrap_or_default();
    let text = strip_think(content);
    if text.contains("<think>") || text.contains("</think>") {
        bail!("completion still has think tags after stripping");
    }
    if text.trim().is_empty() {
        bail!("empty completion");
    }
    Ok(text.trim().to_string())
}

/// Drop a leading `<think>...</think>` block (some servers leave it in `content`).
pub fn strip_think(s: &str) -> &str {
    let t = s.trim_start();
    match (t.starts_with("<think>"), t.find("</think>")) {
        (true, Some(end)) => &t[end + "</think>".len()..],
        _ => s,
    }
}

impl LlmClient for OpenAiClient {
    #[instrument(skip(self, system, user), fields(model = %self.model, prompt_len = user.len()))]
    fn generate(&self, system: &str, user: &str) -> Result<String> {
        let body = self.body(system, user);
        let mut wait = self.backoff;
        for attempt in 0..=self.retries {
            match self.attempt(&body)? {
                Ok(text) => return Ok(text),
                Err(e) if attempt < self.retries => {
                    tracing::warn!("chat attempt {} failed ({e:#}), retrying in {wait:?}", attempt + 1);
                    thread::sleep(wait);
                    wait = (wait * 2).min(Duration::from_secs(120));
                }
                Err(e) => return Err(e.context(format!("gave up after {} attempts", attempt + 1))),
            }
        }
        unreachable!()
    }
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
