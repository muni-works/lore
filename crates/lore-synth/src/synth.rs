use anyhow::Result;
use chrono::Utc;
use lore_core::{Article, ArticleLink, Complexity, LinkRelation, Source, Stage};
use lore_db::LoreDb;
use tracing::instrument;

use crate::constitution::load_constitution;
use crate::llm::LlmClient;

/// Synthesize compressed (NREM) versions of raw articles.
///
/// Returns the number of articles generated.
#[instrument(skip(db, llm), fields(source_filter, limit))]
pub fn synthesize_compressed(
    db: &LoreDb,
    llm: &dyn LlmClient,
    source_filter: Option<&str>,
    limit: usize,
) -> Result<usize> {
    let constitution = load_constitution();
    let raw_articles = db.list_by_stage(Stage::Raw, limit * 2, 0)?;

    // Filter by source if requested
    let articles: Vec<&Article> = raw_articles
        .iter()
        .filter(|a| match source_filter {
            Some(src) => a.source.to_string() == src,
            None => true,
        })
        .take(limit)
        .collect();

    let mut count = 0;

    for article in &articles {
        let out_slug = format!("{}-compressed", article.slug);

        if db.article_exists(&out_slug)? {
            tracing::debug!(slug = %out_slug, "already exists, skipping");
            continue;
        }

        let prompt = format!(
            "Distill this document to its core knowledge. Extract the key insights, \
             principles, and facts. Write as a dense, clear textbook paragraph. Remove \
             methodology details, citations, and boilerplate. Keep equations and worked \
             examples.\n\n---\n\n{}",
            article.body
        );

        tracing::info!(slug = %article.slug, "compressing");
        let body = llm.generate(&constitution, &prompt)?;

        let compressed = Article {
            slug: out_slug.clone(),
            title: format!("{} (compressed)", article.title),
            body,
            stage: Stage::Compressed,
            source: article.source.clone(),
            parent_slug: Some(article.slug.clone()),
            parent2_slug: None,
            complexity: None,
            domains: article.domains.clone(),
            quality: None,
            tokens: None,
            created_at: Utc::now(),
        };

        db.upsert_article(&compressed)?;
        db.insert_link(&ArticleLink {
            src_slug: out_slug,
            dst_slug: article.slug.clone(),
            relation: LinkRelation::Simplifies,
        })?;

        count += 1;
        tracing::info!(count, "compressed article generated");
    }

    Ok(count)
}

/// Synthesize dreamed (cross-domain) articles by bridging embedding neighbors
/// from different domains.
///
/// Returns the number of articles generated.
#[instrument(skip(db, llm), fields(limit))]
pub fn synthesize_dreamed(
    db: &LoreDb,
    llm: &dyn LlmClient,
    limit: usize,
) -> Result<usize> {
    let constitution = load_constitution();
    let embeddings = db.all_embeddings()?;

    if embeddings.len() < 2 {
        tracing::warn!("need at least 2 embeddings for dreamed synthesis");
        return Ok(0);
    }

    // Build lookup: slug -> (embedding, domains)
    let mut slug_data: Vec<(String, Vec<f32>, Vec<String>)> = Vec::new();
    for (slug, emb) in &embeddings {
        if let Some(article) = db.get_article(slug)? {
            slug_data.push((slug.clone(), emb.clone(), article.domains.clone()));
        }
    }

    // Find cross-domain pairs via nearest neighbor in a different domain
    let mut pairs: Vec<(usize, usize, f32)> = Vec::new();

    for (i, (_, emb_a, domains_a)) in slug_data.iter().enumerate() {
        let mut best_j = None;
        let mut best_sim = f32::NEG_INFINITY;

        for (j, (_, emb_b, domains_b)) in slug_data.iter().enumerate() {
            if i == j {
                continue;
            }
            // Different domain check: no overlap
            let same_domain = domains_a.iter().any(|d| domains_b.contains(d));
            if same_domain && !domains_a.is_empty() && !domains_b.is_empty() {
                continue;
            }
            let sim = cosine_similarity(emb_a, emb_b);
            if sim > best_sim {
                best_sim = sim;
                best_j = Some(j);
            }
        }

        if let Some(j) = best_j {
            // Deduplicate: only keep (min, max) pairs
            let (a, b) = if i < j { (i, j) } else { (j, i) };
            pairs.push((a, b, best_sim));
        }
    }

    // Deduplicate and sort by similarity descending
    pairs.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
    pairs.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);

    let mut count = 0;

    for (idx_a, idx_b, _sim) in pairs.iter().take(limit) {
        let (slug_a, _, domains_a) = &slug_data[*idx_a];
        let (slug_b, _, domains_b) = &slug_data[*idx_b];

        let mut out_slug = format!("{}-x-{}", slug_a, slug_b);
        out_slug.truncate(80);

        if db.article_exists(&out_slug)? {
            tracing::debug!(slug = %out_slug, "already exists, skipping");
            continue;
        }

        let article_a = match db.get_article(slug_a)? {
            Some(a) => a,
            None => continue,
        };
        let article_b = match db.get_article(slug_b)? {
            Some(a) => a,
            None => continue,
        };

        let domain_a = domains_a.first().map(|s| s.as_str()).unwrap_or("general");
        let domain_b = domains_b.first().map(|s| s.as_str()).unwrap_or("general");

        let first_500_a = first_n_words(&article_a.body, 500);
        let first_500_b = first_n_words(&article_b.body, 500);

        let prompt = format!(
            "You are given two articles from different fields.\n\n\
             Article A ({domain_a}): {title_a}\n{body_a}\n\n\
             Article B ({domain_b}): {title_b}\n{body_b}\n\n\
             Explain the deep connection between these topics. How does understanding one \
             inform the other? Write a new article that bridges both fields.",
            domain_a = domain_a,
            title_a = article_a.title,
            body_a = first_500_a,
            domain_b = domain_b,
            title_b = article_b.title,
            body_b = first_500_b,
        );

        tracing::info!(slug_a = %slug_a, slug_b = %slug_b, "dreaming cross-domain article");
        let body = llm.generate(&constitution, &prompt)?;

        let dreamed = Article {
            slug: out_slug.clone(),
            title: format!("{} x {}", article_a.title, article_b.title),
            body,
            stage: Stage::Dreamed,
            source: Source::Other("dreamed".into()),
            parent_slug: Some(slug_a.clone()),
            parent2_slug: Some(slug_b.clone()),
            complexity: None,
            domains: {
                let mut d = domains_a.clone();
                d.extend(domains_b.iter().cloned());
                d.sort();
                d.dedup();
                d
            },
            quality: None,
            tokens: None,
            created_at: Utc::now(),
        };

        db.upsert_article(&dreamed)?;
        db.insert_link(&ArticleLink {
            src_slug: out_slug.clone(),
            dst_slug: slug_a.clone(),
            relation: LinkRelation::DreamsFrom,
        })?;
        db.insert_link(&ArticleLink {
            src_slug: out_slug,
            dst_slug: slug_b.clone(),
            relation: LinkRelation::DreamsFrom,
        })?;

        count += 1;
        tracing::info!(count, "dreamed article generated");
    }

    Ok(count)
}

/// Synthesize leveled versions (intro, intermediate, expert) of articles.
///
/// Returns the number of articles generated (each source produces up to 3).
#[instrument(skip(db, llm), fields(limit))]
pub fn synthesize_leveled(
    db: &LoreDb,
    llm: &dyn LlmClient,
    limit: usize,
) -> Result<usize> {
    let constitution = load_constitution();
    let articles = db.iter_articles_by_stage(&[Stage::Raw, Stage::Compressed], None)?;

    let levels: [(Complexity, &str, &str); 3] = [
        (
            Complexity::Intro,
            "intro",
            "Explain this to a curious high school student. Use analogies and everyday language.",
        ),
        (
            Complexity::Intermediate,
            "intermediate",
            "Explain at undergraduate level. Include key equations with intuition.",
        ),
        (
            Complexity::Expert,
            "expert",
            "Full rigor. Assume graduate-level domain knowledge. Include derivations.",
        ),
    ];

    let mut count = 0;
    let mut source_count = 0;

    for article in &articles {
        if source_count >= limit {
            break;
        }

        let mut slugs_generated = Vec::new();
        let mut any_new = false;

        for (complexity, suffix, instruction) in &levels {
            let out_slug = format!("{}-{}", article.slug, suffix);

            if db.article_exists(&out_slug)? {
                slugs_generated.push(out_slug);
                continue;
            }

            let prompt = format!("{instruction}\n\n---\n\n{}", article.body);

            tracing::info!(slug = %article.slug, level = %suffix, "generating leveled version");
            let body = llm.generate(&constitution, &prompt)?;

            let leveled = Article {
                slug: out_slug.clone(),
                title: format!("{} ({})", article.title, suffix),
                body,
                stage: Stage::Leveled,
                source: article.source.clone(),
                parent_slug: Some(article.slug.clone()),
                parent2_slug: None,
                complexity: Some(*complexity),
                domains: article.domains.clone(),
                quality: None,
                tokens: None,
                created_at: Utc::now(),
            };

            db.upsert_article(&leveled)?;
            slugs_generated.push(out_slug);
            count += 1;
            any_new = true;
        }

        // Insert Levels links between all generated level slugs
        for i in 0..slugs_generated.len() {
            for j in (i + 1)..slugs_generated.len() {
                db.insert_link(&ArticleLink {
                    src_slug: slugs_generated[i].clone(),
                    dst_slug: slugs_generated[j].clone(),
                    relation: LinkRelation::Levels,
                })?;
            }
        }

        if any_new {
            source_count += 1;
        }
    }

    Ok(count)
}

fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
    let norm_a: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let norm_b: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm_a == 0.0 || norm_b == 0.0 {
        return 0.0;
    }
    dot / (norm_a * norm_b)
}

fn first_n_words(text: &str, n: usize) -> String {
    let words: Vec<&str> = text.split_whitespace().take(n).collect();
    words.join(" ")
}
