/// Cosine similarity between two vectors.
///
/// Returns a value in [-1.0, 1.0]. Panics if vectors have different lengths.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    assert_eq!(a.len(), b.len(), "vectors must have equal length");

    let mut dot = 0.0f32;
    let mut norm_a = 0.0f32;
    let mut norm_b = 0.0f32;

    for (x, y) in a.iter().zip(b.iter()) {
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }

    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom == 0.0 {
        return 0.0;
    }

    dot / denom
}

/// Find the k nearest candidates to a query vector by cosine similarity.
///
/// Returns (id, similarity) pairs sorted by descending similarity.
pub fn find_nearest(
    query: &[f32],
    candidates: &[(String, Vec<f32>)],
    k: usize,
) -> Vec<(String, f32)> {
    let mut scored: Vec<(String, f32)> = candidates
        .iter()
        .map(|(id, emb)| (id.clone(), cosine_similarity(query, emb)))
        .collect();

    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    scored.truncate(k);
    scored
}

/// Find all pairs of embeddings with similarity above a threshold.
///
/// Returns (id_a, id_b, similarity) triples sorted by descending similarity.
pub fn find_near_duplicates(
    embeddings: &[(String, Vec<f32>)],
    threshold: f32,
) -> Vec<(String, String, f32)> {
    let mut pairs = Vec::new();

    for i in 0..embeddings.len() {
        for j in (i + 1)..embeddings.len() {
            let sim = cosine_similarity(&embeddings[i].1, &embeddings[j].1);
            if sim >= threshold {
                pairs.push((
                    embeddings[i].0.clone(),
                    embeddings[j].0.clone(),
                    sim,
                ));
            }
        }
    }

    pairs.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
    pairs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_vectors() {
        let v = vec![1.0, 2.0, 3.0];
        let sim = cosine_similarity(&v, &v);
        assert!((sim - 1.0).abs() < 1e-6, "expected 1.0, got {sim}");
    }

    #[test]
    fn orthogonal_vectors() {
        let a = vec![1.0, 0.0, 0.0];
        let b = vec![0.0, 1.0, 0.0];
        let sim = cosine_similarity(&a, &b);
        assert!(sim.abs() < 1e-6, "expected 0.0, got {sim}");
    }

    #[test]
    fn opposite_vectors() {
        let a = vec![1.0, 2.0, 3.0];
        let b = vec![-1.0, -2.0, -3.0];
        let sim = cosine_similarity(&a, &b);
        assert!((sim + 1.0).abs() < 1e-6, "expected -1.0, got {sim}");
    }

    #[test]
    fn zero_vector_returns_zero() {
        let a = vec![1.0, 2.0, 3.0];
        let b = vec![0.0, 0.0, 0.0];
        let sim = cosine_similarity(&a, &b);
        assert!(sim.abs() < 1e-6, "expected 0.0, got {sim}");
    }

    #[test]
    fn find_nearest_returns_top_k() {
        let query = vec![1.0, 0.0, 0.0];
        let candidates = vec![
            ("a".into(), vec![1.0, 0.0, 0.0]),  // sim = 1.0
            ("b".into(), vec![0.0, 1.0, 0.0]),  // sim = 0.0
            ("c".into(), vec![0.7, 0.7, 0.0]),  // sim ~ 0.707
            ("d".into(), vec![-1.0, 0.0, 0.0]), // sim = -1.0
        ];

        let results = find_nearest(&query, &candidates, 2);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].0, "a");
        assert!((results[0].1 - 1.0).abs() < 1e-6);
        assert_eq!(results[1].0, "c");
    }

    #[test]
    fn find_near_duplicates_above_threshold() {
        let embeddings = vec![
            ("a".into(), vec![1.0, 0.0, 0.0]),
            ("b".into(), vec![0.99, 0.1, 0.0]), // very similar to a
            ("c".into(), vec![0.0, 1.0, 0.0]),  // orthogonal to a
        ];

        let dupes = find_near_duplicates(&embeddings, 0.95);
        assert_eq!(dupes.len(), 1);
        assert_eq!(dupes[0].0, "a");
        assert_eq!(dupes[0].1, "b");
    }
}
