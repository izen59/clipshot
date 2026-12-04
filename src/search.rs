use std::collections::HashMap;

/// Convert arbitrary user input into a safe FTS5 query.
///
/// Each whitespace-separated token is quoted and given a prefix wildcard, which
/// makes search-as-you-type work without letting FTS5 operators through.
pub fn fts_query(raw: &str) -> Option<String> {
    let terms: Vec<String> = raw
        .split_whitespace()
        .filter(|term| term.chars().any(|ch| ch.is_alphanumeric()))
        .map(|term| format!("\"{}\"*", term.replace('"', "\"\"")))
        .collect();

    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" "))
    }
}

/// Reciprocal rank fusion. Inputs are item ids ordered best-first.
pub fn rrf(fts: &[i64], vectors: &[i64], k: f64) -> Vec<(i64, f64)> {
    let mut scores: HashMap<i64, f64> = HashMap::new();

    for (rank, id) in fts.iter().enumerate() {
        *scores.entry(*id).or_default() += 1.0 / (k + (rank + 1) as f64);
    }
    for (rank, id) in vectors.iter().enumerate() {
        *scores.entry(*id).or_default() += 1.0 / (k + (rank + 1) as f64);
    }

    let mut fused: Vec<(i64, f64)> = scores.into_iter().collect();
    fused.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    fused
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_and_prefixes_terms() {
        assert_eq!(
            fts_query("hello world"),
            Some("\"hello\"* \"world\"*".into())
        );
        assert_eq!(fts_query("\"quoted\""), Some("\"\"\"quoted\"\"\"*".into()));
        assert_eq!(fts_query("   "), None);
        assert_eq!(fts_query("!!!"), None);
    }

    #[test]
    fn fuses_ranks() {
        let fused = rrf(&[1, 2, 3], &[3, 2, 4], 60.0);
        let ids: Vec<i64> = fused.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids[0], 3);
        assert_eq!(ids[1], 2);
        assert!(ids.contains(&1));
        assert!(ids.contains(&4));
    }
}
