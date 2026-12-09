//! OpenAI-compatible `/v1/embeddings` client (tang, TEI's OpenAI route, etc).

use anyhow::{Context, Result, bail};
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
            key: std::env::var("LORE_EMBED_KEY")
                .ok()
                .filter(|k| !k.trim().is_empty()),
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
        self.embed_batch_traced(texts, None)
    }
}

impl OpenAiEmbedder {
    /// [`Embedder::embed_batch`], sending `traceparent` (W3C) so the server's spans join the
    /// caller's trace.
    pub fn embed_batch_traced(
        &self,
        texts: &[String],
        traceparent: Option<&str>,
    ) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(vec![]);
        }
        let mut req = self.client.post(format!("{}/v1/embeddings", self.base_url));
        if let Some(k) = &self.key {
            req = req.bearer_auth(k.trim());
        }
        if let Some(tp) = traceparent {
            req = req.header("traceparent", tp);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};

    /// One request to a local socket: the traceparent goes out as a header.
    #[test]
    fn sends_traceparent() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let (mut headers, mut len) = (Vec::new(), 0usize);
            loop {
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                let line = line.trim_end().to_string();
                if line.is_empty() {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
                    len = v.parse().unwrap();
                }
                headers.push(line);
            }
            let mut body = vec![0; len];
            r.read_exact(&mut body).unwrap();
            let resp = r#"{"data":[{"index":0,"embedding":[1.0,0.0]}]}"#;
            write!(
                s,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{resp}",
                resp.len()
            )
            .unwrap();
            headers
        });
        let e = OpenAiEmbedder::new(&url, "m", 2, std::time::Duration::from_secs(5));
        let tp = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        let v = e.embed_batch_traced(&["hi".into()], Some(tp)).unwrap();
        assert_eq!(v, vec![vec![1.0, 0.0]]);
        let headers = server.join().unwrap();
        assert!(
            headers
                .iter()
                .any(|h| h.eq_ignore_ascii_case(&format!("traceparent: {tp}"))),
            "{headers:?}"
        );
    }
}
