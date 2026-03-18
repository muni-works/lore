//! Keyword-based entity extraction from articles.
//!
//! Extracts STEM concepts, methods, and phenomena from article text.
//! Entities are stored in the DB and linked to articles via the junction table.

use rusqlite::params;
use std::collections::HashMap;
use tracing::{info, instrument};

/// Entity dictionary: maps canonical entity names to (id, domain, aliases).
/// The id is a slug-ified version of the name.
const ENTITIES: &[(&str, &str, &[&str])] = &[
    // Physics
    ("quantum-entanglement", "physics", &["quantum entanglement", "entangled"]),
    ("wave-function", "physics", &["wave function", "wavefunction"]),
    ("schrodinger-equation", "physics", &["schrödinger equation", "schrodinger equation"]),
    ("hamiltonian", "physics", &["hamiltonian"]),
    ("lagrangian", "physics", &["lagrangian"]),
    ("general-relativity", "physics", &["general relativity"]),
    ("special-relativity", "physics", &["special relativity"]),
    ("electromagnetism", "physics", &["electromagnetism", "electromagnetic"]),
    ("maxwell-equations", "physics", &["maxwell's equations", "maxwell equations"]),
    ("standard-model", "physics", &["standard model"]),
    ("quantum-field-theory", "physics", &["quantum field theory"]),
    ("dark-matter", "physics", &["dark matter"]),
    ("dark-energy", "physics", &["dark energy"]),
    ("higgs-boson", "physics", &["higgs boson", "higgs field"]),
    ("black-hole", "physics", &["black hole"]),
    ("superconductivity", "physics", &["superconductivity", "superconductor"]),
    ("superfluidity", "physics", &["superfluidity", "superfluid"]),
    ("bose-einstein-condensate", "physics", &["bose-einstein condensate", "bose einstein"]),
    ("quantum-computing", "physics", &["quantum computing", "quantum computer", "qubit"]),

    // Mathematics
    ("fourier-transform", "mathematics", &["fourier transform"]),
    ("laplace-transform", "mathematics", &["laplace transform"]),
    ("differential-equations", "mathematics", &["differential equation"]),
    ("partial-differential-equations", "mathematics", &["partial differential equation", "pde"]),
    ("linear-algebra", "mathematics", &["linear algebra"]),
    ("eigenvalue", "mathematics", &["eigenvalue", "eigenvector"]),
    ("tensor", "mathematics", &["tensor"]),
    ("topology", "mathematics", &["topology", "topological"]),
    ("manifold", "mathematics", &["manifold"]),
    ("group-theory", "mathematics", &["group theory"]),
    ("probability-theory", "mathematics", &["probability theory", "probability distribution"]),
    ("bayesian-inference", "mathematics", &["bayesian inference", "bayesian"]),
    ("monte-carlo", "mathematics", &["monte carlo"]),
    ("stochastic-process", "mathematics", &["stochastic process", "stochastic"]),
    ("optimization", "mathematics", &["optimization", "convex optimization"]),
    ("gradient-descent", "mathematics", &["gradient descent"]),
    ("numerical-methods", "mathematics", &["numerical method", "finite element", "finite difference"]),

    // Computer Science
    ("neural-network", "computer-science", &["neural network"]),
    ("deep-learning", "computer-science", &["deep learning"]),
    ("transformer", "computer-science", &["transformer architecture", "attention mechanism", "self-attention"]),
    ("convolutional-neural-network", "computer-science", &["convolutional neural network", "convolution"]),
    ("recurrent-neural-network", "computer-science", &["recurrent neural network", "lstm", "long short-term memory"]),
    ("reinforcement-learning", "computer-science", &["reinforcement learning"]),
    ("generative-adversarial-network", "computer-science", &["generative adversarial", "gan "]),
    ("natural-language-processing", "computer-science", &["natural language processing"]),
    ("computer-vision", "computer-science", &["computer vision", "image recognition", "object detection"]),
    ("graph-neural-network", "computer-science", &["graph neural network"]),
    ("diffusion-model", "computer-science", &["diffusion model"]),
    ("backpropagation", "computer-science", &["backpropagation", "back-propagation"]),

    // Engineering / Mechanics
    ("finite-element-analysis", "mechanics", &["finite element analysis", "finite element method", "fem "]),
    ("computational-fluid-dynamics", "fluids", &["computational fluid dynamics", "cfd "]),
    ("navier-stokes", "fluids", &["navier-stokes", "navier stokes"]),
    ("reynolds-number", "fluids", &["reynolds number"]),
    ("turbulence", "fluids", &["turbulence", "turbulent flow"]),
    ("boundary-layer", "fluids", &["boundary layer"]),
    ("heat-transfer", "thermodynamics", &["heat transfer"]),
    ("entropy", "thermodynamics", &["entropy"]),
    ("thermodynamic-cycle", "thermodynamics", &["carnot cycle", "rankine cycle", "thermodynamic cycle"]),
    ("fracture-mechanics", "materials", &["fracture mechanics", "crack propagation"]),
    ("fatigue", "materials", &["fatigue life", "fatigue analysis"]),
    ("stress-strain", "mechanics", &["stress-strain", "stress strain", "yield strength"]),

    // Chemistry / Materials
    ("catalysis", "materials", &["catalysis", "catalyst"]),
    ("polymer", "materials", &["polymer"]),
    ("graphene", "materials", &["graphene"]),
    ("semiconductor", "electrical", &["semiconductor"]),
    ("photovoltaic", "electrical", &["photovoltaic", "solar cell"]),
    ("battery", "electrical", &["battery", "lithium-ion", "lithium ion"]),
    ("fuel-cell", "electrical", &["fuel cell"]),

    // Biology / Biomedical
    ("crispr", "biology", &["crispr"]),
    ("protein-folding", "biology", &["protein folding", "protein structure"]),
    ("genome", "biology", &["genome", "genomic"]),
    ("gene-expression", "biology", &["gene expression"]),
    ("molecular-dynamics", "biology", &["molecular dynamics"]),
    ("drug-discovery", "biology", &["drug discovery"]),

    // Controls / Robotics
    ("pid-controller", "controls", &["pid controller", "pid control"]),
    ("kalman-filter", "controls", &["kalman filter"]),
    ("control-theory", "controls", &["control theory"]),
    ("robotics", "controls", &["robotics", "robotic"]),
    ("inverse-kinematics", "controls", &["inverse kinematics"]),

    // Signal Processing
    ("signal-processing", "electrical", &["signal processing"]),
    ("spectral-analysis", "electrical", &["spectral analysis", "frequency spectrum"]),
    ("wavelet", "electrical", &["wavelet"]),
];

/// Extract entities from a single article's text (title + body).
/// Returns a list of (entity_id, entity_name, domain) tuples.
pub fn extract_entities(title: &str, body: &str) -> Vec<(&'static str, &'static str, &'static str)> {
    let text = format!("{title}\n{body}").to_lowercase();
    let mut found = Vec::new();

    for &(id, domain, aliases) in ENTITIES {
        if aliases.iter().any(|alias| text.contains(alias)) {
            found.push((id, aliases[0], domain));
        }
    }

    found
}

/// Extract entities from all articles that haven't been processed yet.
/// Uses rowid-based pagination to process in batches without OOM.
#[instrument(skip(db))]
pub fn extract_all(db: &lore_db::LoreDb) -> anyhow::Result<usize> {
    let conn = db.conn();

    // Pre-create all entities so FK constraints are satisfied
    db.upsert_entity(&lore_core::Entity {
        id: "_none".to_string(),
        name: "(no entities)".to_string(),
        domain: None,
        frequency: 0,
    })?;
    for (id, domain, aliases) in ENTITIES {
        db.upsert_entity(&lore_core::Entity {
            id: id.to_string(),
            name: aliases[0].to_string(),
            domain: Some(domain.to_string()),
            frequency: 0,
        })?;
    }

    let batch_size = 10_000;
    let mut last_rowid: i64 = 0;
    let mut total_articles = 0usize;
    let mut total_with_entities = 0usize;
    let mut total_edges = 0u64;
    let mut global_freq: HashMap<String, u32> = HashMap::new();
    let t0 = std::time::Instant::now();

    loop {
        // Fetch batch: articles not yet in article_entities, using rowid cursor
        let mut stmt = conn.prepare(
            "SELECT a.rowid, a.slug, a.title, a.body
             FROM articles a
             WHERE a.rowid > ?1
               AND NOT EXISTS (
                   SELECT 1 FROM article_entities ae WHERE ae.article_slug = a.slug
               )
             ORDER BY a.rowid
             LIMIT ?2",
        )?;

        let mut batch: Vec<(i64, String, String, String)> = Vec::new();
        let mut rows = stmt.query(params![last_rowid, batch_size as i64])?;
        while let Some(row) = rows.next()? {
            batch.push((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?));
        }
        drop(rows);
        drop(stmt);

        if batch.is_empty() {
            break;
        }

        last_rowid = batch.last().unwrap().0;

        // Extract entities for this batch
        let mut batch_links: Vec<(String, Vec<&str>)> = Vec::new();

        for (_, slug, title, body) in &batch {
            let entities = extract_entities(title, body);
            let entity_ids: Vec<&str> = entities.iter().map(|(id, _, _)| *id).collect();

            if entity_ids.is_empty() {
                // Sentinel so we don't re-process
                db.insert_article_entity(slug, "_none")?;
            } else {
                for &eid in &entity_ids {
                    db.insert_article_entity(slug, eid)?;
                    *global_freq.entry(eid.to_string()).or_insert(0) += 1;
                }

                // Co-occurrence edges
                for i in 0..entity_ids.len() {
                    for j in (i + 1)..entity_ids.len() {
                        let (a, b) = if entity_ids[i] < entity_ids[j] {
                            (entity_ids[i], entity_ids[j])
                        } else {
                            (entity_ids[j], entity_ids[i])
                        };
                        db.upsert_entity_edge(a, b)?;
                        total_edges += 1;
                    }
                }

                batch_links.push((slug.clone(), entity_ids));
            }
        }

        total_articles += batch.len();
        total_with_entities += batch_links.len();

        let elapsed = t0.elapsed().as_secs_f64();
        let rate = total_articles as f64 / elapsed;
        eprintln!(
            "  {} articles | {} with entities | {} edges | {:.0}/s | ETA {:.0}m",
            total_articles,
            total_with_entities,
            total_edges,
            rate,
            (10_000_000.0 - total_articles as f64) / rate / 60.0,
        );
    }

    // Upsert the _none sentinel entity
    db.upsert_entity(&lore_core::Entity {
        id: "_none".to_string(),
        name: "(no entities)".to_string(),
        domain: None,
        frequency: (total_articles - total_with_entities) as u32,
    })?;

    // Upsert all discovered entities with frequencies
    for (id, domain, aliases) in ENTITIES {
        if let Some(&freq) = global_freq.get(*id) {
            db.upsert_entity(&lore_core::Entity {
                id: id.to_string(),
                name: aliases[0].to_string(),
                domain: Some(domain.to_string()),
                frequency: freq,
            })?;
        }
    }

    info!(
        total_articles,
        total_with_entities,
        total_edges,
        unique_entities = global_freq.len(),
        "entity extraction complete"
    );

    Ok(total_with_entities)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_physics_entities() {
        let entities = extract_entities(
            "Quantum Entanglement in Black Holes",
            "We study quantum entanglement near the event horizon of a black hole using the Hamiltonian formalism.",
        );
        let ids: Vec<&str> = entities.iter().map(|(id, _, _)| *id).collect();
        assert!(ids.contains(&"quantum-entanglement"), "got: {ids:?}");
        assert!(ids.contains(&"black-hole"), "got: {ids:?}");
        assert!(ids.contains(&"hamiltonian"), "got: {ids:?}");
    }

    #[test]
    fn extracts_cs_entities() {
        let entities = extract_entities(
            "Deep Learning for NLP",
            "We use a transformer architecture with self-attention for natural language processing tasks, trained via backpropagation.",
        );
        let ids: Vec<&str> = entities.iter().map(|(id, _, _)| *id).collect();
        assert!(ids.contains(&"deep-learning"), "got: {ids:?}");
        assert!(ids.contains(&"transformer"), "got: {ids:?}");
        assert!(ids.contains(&"natural-language-processing"), "got: {ids:?}");
        assert!(ids.contains(&"backpropagation"), "got: {ids:?}");
    }

    #[test]
    fn no_entities_for_unrelated() {
        let entities = extract_entities(
            "My Vacation",
            "I went to the beach and ate ice cream.",
        );
        assert!(entities.is_empty());
    }

    #[test]
    fn extract_all_works() {
        use chrono::Utc;
        use lore_core::{Article, Source, Stage};

        let db = lore_db::LoreDb::open_memory().unwrap();
        let article = Article {
            slug: "quantum-test".into(),
            title: "Quantum Computing".into(),
            body: "This paper discusses quantum computing with qubits and quantum entanglement.".into(),
            stage: Stage::Raw,
            source: Source::Arxiv,
            parent_slug: None,
            parent2_slug: None,
            complexity: None,
            domains: vec![],
            quality: None,
            tokens: None,
            created_at: Utc::now(),
        };
        db.upsert_article(&article).unwrap();

        let count = extract_all(&db).unwrap();
        assert_eq!(count, 1);

        let entities = db.get_entities_for_article("quantum-test").unwrap();
        let ids: Vec<&str> = entities.iter().map(|e| e.id.as_str()).collect();
        assert!(ids.contains(&"quantum-computing"), "got: {ids:?}");
        assert!(ids.contains(&"quantum-entanglement"), "got: {ids:?}");
    }
}
