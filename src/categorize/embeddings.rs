use crate::models::Merchant;

/// Compute cosine similarity between two embedding vectors.
/// Returns `0.0` on empty, length-mismatched, non-finite, or zero-norm vectors.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }

    let mut dot = 0.0_f64;
    let mut norm_a = 0.0_f64;
    let mut norm_b = 0.0_f64;

    for (&x, &y) in a.iter().zip(b.iter()) {
        let xf = x as f64;
        let yf = y as f64;
        if !xf.is_finite() || !yf.is_finite() {
            return 0.0;
        }
        dot += xf * yf;
        norm_a += xf * xf;
        norm_b += yf * yf;
    }

    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom <= 0.0 || !denom.is_finite() {
        0.0
    } else {
        (dot / denom).clamp(-1.0, 1.0) as f32
    }
}

/// Find the merchant with a `default_category_id` whose embedding has the highest
/// cosine similarity >= `threshold`. Returns `(merchant_id, default_category_id, similarity)`.
pub fn find_best_merchant_match(
    embedding: &[f32],
    merchants: &[Merchant],
    threshold: f32,
) -> Option<(i64, i64, f32)> {
    if embedding.is_empty() {
        return None;
    }

    let mut best: Option<(i64, i64, f32)> = None;

    for m in merchants {
        let Some(default_cat_id) = m.default_category_id else {
            continue;
        };
        let Some(ref m_emb) = m.embedding else {
            continue;
        };

        let sim = cosine_similarity(embedding, m_emb);
        if sim >= threshold {
            let is_better = match best {
                None => true,
                Some((_, _, best_sim)) => sim > best_sim,
            };
            if is_better {
                best = Some((m.id, default_cat_id, sim));
            }
        }
    }

    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cosine_similarity_edge_and_exact_cases() {
        assert_eq!(cosine_similarity(&[], &[]), 0.0);
        assert_eq!(cosine_similarity(&[1.0, 0.0], &[1.0]), 0.0);
        assert_eq!(cosine_similarity(&[0.0, 0.0], &[1.0, 2.0]), 0.0);
        assert_eq!(cosine_similarity(&[f32::NAN, 1.0], &[1.0, 1.0]), 0.0);

        let same = cosine_similarity(&[1.0, 2.0, 3.0], &[2.0, 4.0, 6.0]);
        assert!((same - 1.0).abs() < 1e-6);

        let ortho = cosine_similarity(&[1.0, 0.0], &[0.0, 1.0]);
        assert!(ortho.abs() < 1e-6);

        let opp = cosine_similarity(&[1.0, 0.0], &[-1.0, 0.0]);
        assert!((opp + 1.0).abs() < 1e-6);
    }

    #[test]
    fn find_best_merchant_match_respects_threshold_and_default_category() {
        let merchants = vec![
            Merchant {
                id: 1,
                canonical_name: "No Default Cat".into(),
                aliases: vec![],
                default_category_id: None,
                embedding: Some(vec![1.0, 0.0, 0.0]),
            },
            Merchant {
                id: 2,
                canonical_name: "Sushi Place".into(),
                aliases: vec![],
                default_category_id: Some(42),
                embedding: Some(vec![0.95, 0.31, 0.0]),
            },
            Merchant {
                id: 3,
                canonical_name: "Coffee Shop".into(),
                aliases: vec![],
                default_category_id: Some(43),
                embedding: Some(vec![0.2, 0.98, 0.0]),
            },
        ];

        let query = vec![1.0, 0.0, 0.0];
        let matched = find_best_merchant_match(&query, &merchants, 0.85).unwrap();
        assert_eq!(matched.0, 2);
        assert_eq!(matched.1, 42);
        assert!(matched.2 >= 0.85);

        let none_above = find_best_merchant_match(&query, &merchants, 0.99);
        assert!(none_above.is_none());
    }
}
