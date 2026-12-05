use std::collections::HashMap;

use crate::db::{Db, Item};
use crate::infer::Infer;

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

/// Hybrid FTS + embedding search. If the embedder is unavailable, returns the
/// FTS ranking. Empty queries return recency order.
pub async fn hybrid(
    db: &Db,
    infer: &Infer,
    query: &str,
    limit: u32,
) -> anyhow::Result<Vec<(Item, f64)>> {
    hybrid_filtered(db, infer, query, limit, None, false).await
}

/// Hybrid search with the same kind/pinned predicate used by the list.
pub async fn hybrid_filtered(
    db: &Db,
    infer: &Infer,
    query: &str,
    limit: u32,
    kind: Option<&str>,
    pinned_only: bool,
) -> anyhow::Result<Vec<(Item, f64)>> {
    if query.trim().is_empty() {
        return Ok(db
            .recent_filtered(limit, kind, pinned_only)?
            .into_iter()
            .map(|item| (item, 0.0))
            .collect());
    }

    let fts_items = db.search_fts_filtered(query, 50, kind, pinned_only)?;
    let fts_ids: Vec<i64> = fts_items.iter().map(|item| item.id).collect();

    let vector_ids: Vec<i64> = match infer.embed_query(query).await {
        Ok(vector) => db
            .vector_search_filtered(&vector, 50, kind, pinned_only)?
            .into_iter()
            .map(|(id, _)| id)
            .collect(),
        Err(error) => {
            // Semantic search must never take down keyword search.
            eprintln!("clipshot: semantic search unavailable: {error}");
            Vec::new()
        }
    };

    let fused = rrf(&fts_ids, &vector_ids, 60.0);
    let scores: HashMap<i64, f64> = fused.iter().copied().collect();
    let ids: Vec<i64> = fused
        .into_iter()
        .take(limit as usize)
        .map(|(id, _)| id)
        .collect();

    Ok(db
        .items_by_ids(&ids)?
        .into_iter()
        .map(|item| {
            let score = scores.get(&item.id).copied().unwrap_or(0.0);
            (item, score)
        })
        .collect())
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
