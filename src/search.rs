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
    rrf_weighted(&[(fts, 1.0), (vectors, 1.0)], k)
}

/// Weighted reciprocal rank fusion. Each list contributes
/// `weight / (k + rank)`, so a supplementary caption list can add signal
/// without outvoting OCR or the image vector.
pub fn rrf_weighted(lists: &[(&[i64], f64)], k: f64) -> Vec<(i64, f64)> {
    let mut scores: HashMap<i64, f64> = HashMap::new();

    for (ids, weight) in lists {
        for (rank, id) in ids.iter().enumerate() {
            *scores.entry(*id).or_default() += weight / (k + (rank + 1) as f64);
        }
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
    include_captions: bool,
) -> anyhow::Result<Vec<(Item, f64)>> {
    hybrid_filtered(db, infer, query, limit, None, false, include_captions).await
}

/// Hybrid search with the same kind/pinned predicate used by the list.
pub async fn hybrid_filtered(
    db: &Db,
    infer: &Infer,
    query: &str,
    limit: u32,
    kind: Option<&str>,
    pinned_only: bool,
    include_captions: bool,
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

    let query_vector = match infer.embed_query(query).await {
        Ok(vector) => Some(vector),
        Err(error) => {
            // Semantic search must never take down keyword search.
            eprintln!("clipshot: semantic search unavailable: {error}");
            None
        }
    };

    let vector_ids: Vec<i64> = match &query_vector {
        Some(vector) => db
            .vector_search_filtered(vector, 50, kind, pinned_only)?
            .into_iter()
            .map(|(id, _)| id)
            .collect(),
        None => Vec::new(),
    };

    let (caption_fts_ids, caption_vector_ids) = if include_captions {
        let fts = db
            .search_captions_filtered(query, 50, kind, pinned_only)
            .unwrap_or_else(|error| {
                eprintln!("clipshot: caption keyword search failed: {error}");
                Vec::new()
            });
        let vectors = match &query_vector {
            Some(vector) => db
                .caption_vector_search_filtered(vector, 50, kind, pinned_only)
                .unwrap_or_else(|error| {
                    eprintln!("clipshot: caption vector search failed: {error}");
                    Vec::new()
                }),
            None => Vec::new(),
        };
        (fts, vectors)
    } else {
        (Vec::new(), Vec::new())
    };

    let fused = rrf_weighted(
        &[
            (&fts_ids, 1.0),
            (&vector_ids, 1.0),
            (&caption_fts_ids, 0.5),
            (&caption_vector_ids, 0.5),
        ],
        60.0,
    );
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

    #[test]
    fn weighted_lists_can_be_supplementary() {
        let main = [1, 2];
        let captions = [2, 3];
        let fused = rrf_weighted(&[(&main, 1.0), (&captions, 0.5)], 60.0);
        // Item 2 appears in both lists and should win despite the lower weight.
        assert_eq!(fused[0].0, 2);
        let ids: Vec<i64> = fused.iter().map(|(id, _)| *id).collect();
        assert!(ids.contains(&1));
        assert!(ids.contains(&3));
    }
}
