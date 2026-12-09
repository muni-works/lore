//! Pipeline tests: parent selection, child conventions, resumability, failure handling,
//! and the OpenAI-compatible client against a stub HTTP server.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::Result;
use chrono::Utc;
use lore_core::{Article, Complexity, Source, Stage};
use lore_db::LoreDb;
use lore_synth::llm::{Fatal, LlmClient, OpenAiClient};
use lore_synth::synth::{RunOpts, select_parents, synthesize_compressed, synthesize_leveled};

fn raw(slug: &str, source: Source, quality: Option<f32>) -> Article {
    Article {
        slug: slug.into(),
        title: slug.to_uppercase(),
        body: format!("body of {slug}"),
        stage: Stage::Raw,
        source,
        parent_slug: None,
        parent2_slug: None,
        complexity: None,
        domains: vec!["physics".into()],
        quality,
        tokens: None,
        created_at: Utc::now(),
    }
}

fn db() -> LoreDb {
    let db = LoreDb::open_memory().unwrap();
    db.conn()
        .execute("CREATE INDEX idx_articles_stage_quality ON articles(stage, quality DESC)", [])
        .unwrap();
    for (slug, src, q) in [
        ("w-low", Source::Wikipedia, Some(0.55)),
        ("w-high", Source::Wikipedia, Some(0.95)),
        ("w-mid", Source::Wikipedia, Some(0.75)),
        ("w-unscored", Source::Wikipedia, None),
        ("w-junk", Source::Wikipedia, Some(0.1)),
        ("se-top", Source::StackExchange, Some(0.99)),
    ] {
        db.upsert_article(&raw(slug, src, q)).unwrap();
    }
    db
}

/// Echoes the level instruction's first word so tests can tell levels apart.
struct Echo {
    calls: AtomicUsize,
}

impl LlmClient for Echo {
    fn generate(&self, _system: &str, user: &str) -> Result<String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(format!("rewrite: {}", user.split_whitespace().next().unwrap_or("")))
    }
}

fn echo() -> Echo {
    Echo { calls: AtomicUsize::new(0) }
}

fn opts(source: Option<&str>, limit: usize) -> RunOpts {
    RunOpts { source: source.map(Into::into), limit, ..Default::default() }
}

#[test]
fn selects_by_quality_within_source_and_respects_min_quality() {
    let db = db();
    let got = select_parents(&db, &opts(Some("wikipedia"), 10), &["intro"]).unwrap();
    assert_eq!(got, ["w-high", "w-mid", "w-low"]);
    let got = select_parents(&db, &opts(None, 2), &["intro"]).unwrap();
    assert_eq!(got, ["se-top", "w-high"]);
}

#[test]
fn selection_errors_without_the_index() {
    let db = LoreDb::open_memory().unwrap();
    let err = select_parents(&db, &opts(None, 1), &["intro"]).unwrap_err();
    assert!(err.to_string().contains("idx_articles_stage_quality"), "{err}");
}

#[test]
fn leveled_children_follow_reader_conventions_and_resume() {
    let db = db();
    let llm = echo();
    let stats = synthesize_leveled(&db, &llm, &opts(Some("wikipedia"), 2)).unwrap();
    assert_eq!((stats.parents, stats.generated, stats.failed), (2, 6, 0));

    for (suffix, cx, first) in [
        ("intro", Complexity::Intro, "Explain"),
        ("intermediate", Complexity::Intermediate, "Explain"),
        ("expert", Complexity::Expert, "Full"),
    ] {
        let c = db.get_article(&format!("w-high-{suffix}")).unwrap().unwrap();
        assert_eq!(c.stage, Stage::Leveled);
        assert_eq!(c.parent_slug.as_deref(), Some("w-high"));
        assert_eq!(c.complexity, Some(cx));
        assert_eq!(c.source.to_string(), "wikipedia");
        assert_eq!(c.title, format!("W-HIGH ({suffix})"));
        assert_eq!(c.body, format!("rewrite: {first}"));
    }
    assert!(!db.article_exists("w-low-intro").unwrap());

    // Second run: the two done parents are skipped, the next one is picked.
    let stats = synthesize_leveled(&db, &llm, &opts(Some("wikipedia"), 2)).unwrap();
    assert_eq!((stats.parents, stats.generated), (1, 3));
    let stats = synthesize_leveled(&db, &llm, &opts(Some("wikipedia"), 2)).unwrap();
    assert_eq!((stats.parents, stats.generated), (0, 0));
    assert_eq!(llm.calls.load(Ordering::SeqCst), 9);
}

#[test]
fn partial_parent_only_gets_missing_levels() {
    let db = db();
    let mut existing = raw("w-high-intro", Source::Wikipedia, None);
    existing.stage = Stage::Leveled;
    existing.parent_slug = Some("w-high".into());
    db.upsert_article(&existing).unwrap();
    let llm = echo();
    let stats = synthesize_leveled(&db, &llm, &opts(Some("wikipedia"), 1)).unwrap();
    assert_eq!((stats.parents, stats.generated), (1, 2));
    assert_eq!(db.get_article("w-high-intro").unwrap().unwrap().body, "body of w-high-intro");
}

#[test]
fn compressed_children() {
    let db = db();
    let stats = synthesize_compressed(&db, &echo(), &opts(Some("stackexchange"), 5)).unwrap();
    assert_eq!((stats.parents, stats.generated), (1, 1));
    let c = db.get_article("se-top-compressed").unwrap().unwrap();
    assert_eq!(c.stage, Stage::Compressed);
    assert_eq!(c.parent_slug.as_deref(), Some("se-top"));
    assert_eq!(c.complexity, None);
}

/// Fails for one parent, succeeds for the rest.
struct FlakyFor(&'static str);

impl LlmClient for FlakyFor {
    fn generate(&self, _s: &str, user: &str) -> Result<String> {
        if user.contains(self.0) { anyhow::bail!("boom") } else { Ok("ok".into()) }
    }
}

#[test]
fn a_failed_child_is_skipped_not_written() {
    let db = db();
    let stats =
        synthesize_compressed(&db, &FlakyFor("body of w-mid"), &opts(Some("wikipedia"), 3)).unwrap();
    assert_eq!((stats.parents, stats.generated, stats.failed), (3, 2, 1));
    assert!(!db.article_exists("w-mid-compressed").unwrap());
}

struct Unauthorized;

impl LlmClient for Unauthorized {
    fn generate(&self, _s: &str, _u: &str) -> Result<String> {
        Err(anyhow::Error::new(Fatal("401".into())))
    }
}

#[test]
fn a_fatal_error_stops_the_run() {
    let db = db();
    let o = RunOpts { concurrency: 1, ..opts(None, 10) };
    let err = synthesize_leveled(&db, &Unauthorized, &o).unwrap_err();
    assert!(format!("{err:#}").contains("401"), "{err:#}");
}

// ── OpenAI-compatible client against a stub server ────────────────────

struct Seen {
    auth: Option<String>,
    body: serde_json::Value,
}

/// Serves `responses` in order (status, body), one per connection, recording requests.
fn stub(responses: Vec<(u16, String)>) -> (String, std::sync::Arc<Mutex<Vec<Seen>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let seen = std::sync::Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    std::thread::spawn(move || {
        for (status, body) in responses {
            let (mut s, _) = l.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let (mut len, mut auth) = (0usize, None);
            loop {
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                let line = line.trim_end();
                if line.is_empty() {
                    break;
                }
                let lower = line.to_ascii_lowercase();
                if let Some(v) = lower.strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
                if lower.starts_with("authorization:") {
                    auth = Some(line["authorization:".len()..].trim().to_string());
                }
            }
            let mut buf = vec![0; len];
            r.read_exact(&mut buf).unwrap();
            seen2.lock().unwrap().push(Seen { auth, body: serde_json::from_slice(&buf).unwrap() });
            write!(
                s,
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (url, seen)
}

fn completion(content: &str, finish: &str) -> String {
    serde_json::json!({
        "choices": [{"message": {"role": "assistant", "content": content}, "finish_reason": finish}]
    })
    .to_string()
}

fn client(url: &str, key: Option<&str>) -> OpenAiClient {
    let mut c = OpenAiClient::new(url, "qwen3-8b", key.map(Into::into), Duration::from_secs(5)).unwrap();
    c.backoff = Duration::from_millis(10);
    c.retries = 3;
    c
}

#[test]
fn client_retries_5xx_and_429_then_succeeds_with_bearer_and_no_thinking() {
    let (url, seen) = stub(vec![
        (503, "{}".into()),
        (429, "{}".into()),
        (200, completion("<think>\nhmm\n</think>\n\nPhotons are light.", "stop")),
    ]);
    let out = client(&format!("{url}/v1/"), Some(" sekrit ")).generate("sys", "user").unwrap();
    assert_eq!(out, "Photons are light.");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[2].auth.as_deref(), Some("Bearer sekrit"));
    assert_eq!(seen[2].body["model"], "qwen3-8b");
    assert_eq!(seen[2].body["chat_template_kwargs"]["enable_thinking"], false);
    assert_eq!(seen[2].body["messages"][0]["content"], "sys");
    assert_eq!(seen[2].body["messages"][1]["content"], "user");
}

#[test]
fn client_rejects_truncated_output_without_retrying() {
    let (url, seen) = stub(vec![(200, completion("half an artic", "length"))]);
    let err = client(&url, None).generate("s", "u").unwrap_err();
    assert!(err.to_string().contains("max_tokens"), "{err}");
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert!(seen.lock().unwrap()[0].auth.is_none());
}

#[test]
fn client_401_is_fatal() {
    let (url, _) = stub(vec![(401, r#"{"error":"bad key"}"#.into())]);
    let err = client(&url, Some("k")).generate("s", "u").unwrap_err();
    assert!(err.downcast_ref::<Fatal>().is_some(), "{err:#}");
}

#[test]
fn client_gives_up_after_retries() {
    let (url, seen) = stub(vec![(500, "{}".into()); 4]);
    let err = client(&url, None).generate("s", "u").unwrap_err();
    assert!(format!("{err:#}").contains("gave up after 4"), "{err:#}");
    assert_eq!(seen.lock().unwrap().len(), 4);
}

#[test]
fn client_rejects_empty_and_unclosed_think() {
    let (url, _) = stub(vec![
        (200, completion("<think>never closed", "stop")),
        (200, completion("   ", "stop")),
    ]);
    let c = client(&url, None);
    assert!(c.generate("s", "u").unwrap_err().to_string().contains("think"));
    assert!(c.generate("s", "u").unwrap_err().to_string().contains("empty"));
}
