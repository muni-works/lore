use std::sync::{Arc, Mutex};

use anyhow::Result;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{Html, IntoResponse, Json, Redirect, Response},
    routing::get,
    Router,
};
use lore_core::{Article, ArticleLink, Stage};
use serde::{Deserialize, Serialize};
use tower_http::trace::TraceLayer;

struct AppState {
    db: Mutex<lore_db::LoreDb>,
}

/// Start the axum web server on the given port, backed by the DB at `db_path`.
pub async fn serve(db_path: String, port: u16) -> Result<()> {
    let db = lore_db::LoreDb::open(&db_path)?;
    let state = Arc::new(AppState {
        db: Mutex::new(db),
    });

    let app = Router::new()
        .route("/", get(index_handler))
        .route("/article/{slug}", get(article_handler))
        .route("/api/article/{slug}", get(article_json_handler))
        .route("/api/search", get(search_handler))
        .route("/random", get(random_handler))
        .route("/api/stats", get(stats_handler))
        .layer(TraceLayer::new_for_http())
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}")).await?;
    tracing::info!("lore-web listening on http://0.0.0.0:{port}");
    axum::serve(listener, app).await?;
    Ok(())
}

// ------------------------------------------------------------------
// Types
// ------------------------------------------------------------------

#[derive(Serialize)]
struct StatsResponse {
    total: u64,
    raw: u64,
    compressed: u64,
    dreamed: u64,
    leveled: u64,
    embeddings: u64,
    by_source: Vec<(String, u64)>,
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
}

#[derive(Serialize)]
struct SearchResult {
    slug: String,
    title: String,
    stage: Stage,
    domains: Vec<String>,
    body: String, // truncated to 200 chars
}

// ------------------------------------------------------------------
// Helpers
// ------------------------------------------------------------------

fn gather_stats(db: &lore_db::LoreDb) -> Result<StatsResponse> {
    Ok(StatsResponse {
        total: db.count(None)?,
        raw: db.count(Some(Stage::Raw))?,
        compressed: db.count(Some(Stage::Compressed))?,
        dreamed: db.count(Some(Stage::Dreamed))?,
        leveled: db.count(Some(Stage::Leveled))?,
        embeddings: db.count_embeddings()?,
        by_source: db.count_by_source()?,
    })
}

fn truncate_body(body: &str, max: usize) -> String {
    if body.len() <= max {
        body.to_string()
    } else {
        let mut end = max;
        while !body.is_char_boundary(end) && end > 0 {
            end -= 1;
        }
        format!("{}...", &body[..end])
    }
}

fn render_article_html(article: &Article, links: &[ArticleLink]) -> String {
    use pulldown_cmark::{Options, Parser, html};

    let parser = Parser::new_ext(&article.body, Options::all());
    let mut body_html = String::new();
    html::push_html(&mut body_html, parser);

    let domains_html: String = article
        .domains
        .iter()
        .map(|d| format!(r#"<span class="domain">{d}</span>"#))
        .collect::<Vec<_>>()
        .join(" ");

    let stage = article.stage.as_str();
    let stage_badge = format!(r#"<span class="badge stage-{stage}">{stage}</span>"#);

    let links_html = if links.is_empty() {
        String::new()
    } else {
        let items: String = links
            .iter()
            .map(|link| {
                let other = if link.src_slug == article.slug {
                    &link.dst_slug
                } else {
                    &link.src_slug
                };
                let rel = format!("{:?}", link.relation);
                format!(
                    r#"<li><a href="/article/{other}">{other}</a> <small>({rel})</small></li>"#
                )
            })
            .collect();
        format!(
            r#"<section class="related"><h2>Related</h2><ul>{items}</ul></section>"#
        )
    };

    let slug = &article.slug;
    let title = &article.title;

    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title} — lore</title>
<style>
body {{ font-family: Georgia, serif; max-width: 48rem; margin: 2rem auto; padding: 0 1rem; line-height: 1.6; color: #222; }}
pre, code {{ font-family: 'JetBrains Mono', monospace; font-size: 0.9em; }}
pre {{ background: #f5f5f5; padding: 1rem; overflow-x: auto; border-radius: 4px; }}
.badge {{ display: inline-block; padding: 0.15em 0.5em; border-radius: 3px; font-size: 0.8em; font-weight: bold; color: #fff; }}
.stage-raw {{ background: #6c757d; }}
.stage-compressed {{ background: #0d6efd; }}
.stage-dreamed {{ background: #6f42c1; }}
.stage-leveled {{ background: #198754; }}
.domain {{ display: inline-block; background: #e9ecef; color: #495057; padding: 0.1em 0.4em; border-radius: 3px; font-size: 0.8em; margin-right: 0.25em; }}
.meta {{ margin-bottom: 1.5rem; }}
.related ul {{ list-style: none; padding: 0; }}
.related li {{ margin: 0.3em 0; }}
a {{ color: #0d6efd; }}
nav {{ margin-bottom: 2rem; font-size: 0.9em; }}
</style>
</head>
<body>
<nav><a href="/">home</a> | <a href="/random">random</a> | <a href="/api/article/{slug}">json</a></nav>
<h1>{title}</h1>
<div class="meta">{stage_badge} {domains_html}</div>
<article>{body_html}</article>
{links_html}
</body>
</html>"#
    )
}

// ------------------------------------------------------------------
// Handlers
// ------------------------------------------------------------------

async fn index_handler(
    State(state): State<Arc<AppState>>,
) -> Response {
    let state = state.clone();
    let result = tokio::task::spawn_blocking(move || {
        let db = state.db.lock().unwrap();
        gather_stats(&db)
    })
    .await
    .unwrap();

    match result {
        Ok(stats) => Json(stats).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn stats_handler(
    State(state): State<Arc<AppState>>,
) -> Response {
    let state = state.clone();
    let result = tokio::task::spawn_blocking(move || {
        let db = state.db.lock().unwrap();
        gather_stats(&db)
    })
    .await
    .unwrap();

    match result {
        Ok(stats) => Json(stats).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn article_handler(
    State(state): State<Arc<AppState>>,
    Path(slug): Path<String>,
) -> Response {
    let state = state.clone();
    let result = tokio::task::spawn_blocking(move || {
        let db = state.db.lock().unwrap();
        let article = db.get_article(&slug)?;
        match article {
            Some(a) => {
                let links = db.get_links(&a.slug)?;
                Ok(Some((a, links)))
            }
            None => Ok(None),
        }
    })
    .await
    .unwrap();

    match result {
        Ok(Some((article, links))) => {
            Html(render_article_html(&article, &links)).into_response()
        }
        Ok(None) => (StatusCode::NOT_FOUND, "article not found").into_response(),
        Err::<_, anyhow::Error>(e) => {
            (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
        }
    }
}

async fn article_json_handler(
    State(state): State<Arc<AppState>>,
    Path(slug): Path<String>,
) -> Response {
    let state = state.clone();
    let result = tokio::task::spawn_blocking(move || {
        let db = state.db.lock().unwrap();
        db.get_article(&slug)
    })
    .await
    .unwrap();

    match result {
        Ok(Some(article)) => Json(article).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, "article not found").into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn search_handler(
    State(state): State<Arc<AppState>>,
    Query(params): Query<SearchQuery>,
) -> Response {
    let state = state.clone();
    let result = tokio::task::spawn_blocking(move || {
        let db = state.db.lock().unwrap();
        db.search(&params.q, 50)
    })
    .await
    .unwrap();

    match result {
        Ok(articles) => {
            let results: Vec<SearchResult> = articles
                .into_iter()
                .map(|a| SearchResult {
                    slug: a.slug,
                    title: a.title,
                    stage: a.stage,
                    domains: a.domains,
                    body: truncate_body(&a.body, 200),
                })
                .collect();
            Json(results).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn random_handler(
    State(state): State<Arc<AppState>>,
) -> Response {
    let state = state.clone();
    let result = tokio::task::spawn_blocking(move || {
        let db = state.db.lock().unwrap();
        db.random_article()
    })
    .await
    .unwrap();

    match result {
        Ok(Some(article)) => Redirect::temporary(&format!("/article/{}", article.slug)).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, "no articles in database").into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}
