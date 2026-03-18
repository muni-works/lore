use std::fs;
use std::path::Path;

use anyhow::Result;
use lore_core::{Article, Stage};
use pulldown_cmark::{Options, Parser, html};

/// Statistics returned after a publish run.
pub struct PublishStats {
    pub articles: usize,
    pub bytes: u64,
}

/// Render every article from the DB into a static site at `output_dir`.
pub fn publish(db_path: &str, output_dir: &str) -> Result<PublishStats> {
    let db = lore_db::LoreDb::open(db_path)?;
    let out = Path::new(output_dir);

    // Ensure output dirs exist.
    fs::create_dir_all(out.join("article"))?;

    let all_stages = &[Stage::Raw, Stage::Compressed, Stage::Dreamed, Stage::Leveled];
    let articles = db.iter_articles_by_stage(all_stages, None)?;

    let total = articles.len();
    let mut bytes: u64 = 0;

    for (i, article) in articles.iter().enumerate() {
        let links = db.get_links(&article.slug)?;

        // HTML — {output}/article/{slug}/index.html
        let article_dir = out.join("article").join(&article.slug);
        fs::create_dir_all(&article_dir)?;
        let html = render_article_page(article, &links);
        let html_path = article_dir.join("index.html");
        fs::write(&html_path, &html)?;
        bytes += html.len() as u64;

        // JSON — {output}/article/{slug}.json
        let json = serde_json::to_string_pretty(article)?;
        let json_path = out.join("article").join(format!("{}.json", article.slug));
        fs::write(&json_path, &json)?;
        bytes += json.len() as u64;

        if (i + 1) % 1000 == 0 {
            tracing::info!("published {}/{} articles", i + 1, total);
        }
    }

    // Index page.
    let index_html = render_index(&db, &articles)?;
    let index_path = out.join("index.html");
    fs::write(&index_path, &index_html)?;
    bytes += index_html.len() as u64;

    // RSS feed.
    let feed = render_feed(&articles);
    let feed_path = out.join("feed.xml");
    fs::write(&feed_path, &feed)?;
    bytes += feed.len() as u64;

    tracing::info!("published {total} articles, {bytes} bytes total");

    Ok(PublishStats {
        articles: total,
        bytes,
    })
}

// ------------------------------------------------------------------
// Renderers
// ------------------------------------------------------------------

fn md_to_html(markdown: &str) -> String {
    let parser = Parser::new_ext(markdown, Options::all());
    let mut out = String::new();
    html::push_html(&mut out, parser);
    out
}

fn render_article_page(article: &Article, links: &[lore_core::ArticleLink]) -> String {
    let body_html = md_to_html(&article.body);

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
                    r#"<li><a href="/article/{other}/">{other}</a> <small>({rel})</small></li>"#
                )
            })
            .collect();
        format!(r#"<section class="related"><h2>Related</h2><ul>{items}</ul></section>"#)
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
<nav><a href="/">home</a> | <a href="/article/{slug}.json">json</a></nav>
<h1>{title}</h1>
<div class="meta">{stage_badge} {domains_html}</div>
<article>{body_html}</article>
{links_html}
</body>
</html>"#
    )
}

fn render_index(db: &lore_db::LoreDb, articles: &[Article]) -> Result<String> {
    let total = db.count(None)?;
    let raw = db.count(Some(Stage::Raw))?;
    let compressed = db.count(Some(Stage::Compressed))?;
    let dreamed = db.count(Some(Stage::Dreamed))?;
    let leveled = db.count(Some(Stage::Leveled))?;

    // Most recent 50 articles for the listing.
    let recent: Vec<&Article> = articles.iter().take(50).collect();

    let article_list: String = recent
        .iter()
        .map(|a| {
            let stage = a.stage.as_str();
            format!(
                r#"<li><a href="/article/{slug}/">{title}</a> <span class="badge stage-{stage}">{stage}</span></li>"#,
                slug = a.slug,
                title = a.title,
            )
        })
        .collect();

    Ok(format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>lore</title>
<style>
body {{ font-family: Georgia, serif; max-width: 48rem; margin: 2rem auto; padding: 0 1rem; line-height: 1.6; color: #222; }}
.badge {{ display: inline-block; padding: 0.15em 0.5em; border-radius: 3px; font-size: 0.8em; font-weight: bold; color: #fff; }}
.stage-raw {{ background: #6c757d; }}
.stage-compressed {{ background: #0d6efd; }}
.stage-dreamed {{ background: #6f42c1; }}
.stage-leveled {{ background: #198754; }}
table {{ border-collapse: collapse; margin: 1rem 0; }}
td, th {{ padding: 0.3em 1em; text-align: left; }}
a {{ color: #0d6efd; }}
ul {{ list-style: none; padding: 0; }}
li {{ margin: 0.4em 0; }}
nav {{ margin-bottom: 2rem; font-size: 0.9em; }}
</style>
</head>
<body>
<nav><a href="/feed.xml">rss</a></nav>
<h1>lore</h1>
<table>
<tr><td>total</td><td><strong>{total}</strong></td></tr>
<tr><td>raw</td><td>{raw}</td></tr>
<tr><td>compressed</td><td>{compressed}</td></tr>
<tr><td>dreamed</td><td>{dreamed}</td></tr>
<tr><td>leveled</td><td>{leveled}</td></tr>
</table>
<h2>Recent articles</h2>
<ul>{article_list}</ul>
</body>
</html>"#
    ))
}

fn render_feed(articles: &[Article]) -> String {
    let items: String = articles
        .iter()
        .take(50)
        .map(|a| {
            let title = xml_escape(&a.title);
            let slug = &a.slug;
            let desc = xml_escape(&truncate(strip_markdown(&a.body), 500));
            let date = a.created_at.to_rfc2822();
            format!(
                r#"    <item>
      <title>{title}</title>
      <link>/article/{slug}/</link>
      <description>{desc}</description>
      <pubDate>{date}</pubDate>
    </item>"#
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0">
  <channel>
    <title>lore</title>
    <description>Knowledge corpus</description>
    <link>/</link>
{items}
  </channel>
</rss>"#
    )
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn strip_markdown(s: &str) -> &str {
    // Cheap strip: just return as-is; markdown chars are harmless in description.
    s
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        let mut end = max;
        while !s.is_char_boundary(end) && end > 0 {
            end -= 1;
        }
        format!("{}...", &s[..end])
    }
}
