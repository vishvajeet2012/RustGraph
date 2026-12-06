//! Client-computed embeddings: what needs embedding, storing vectors, and cosine search.
//! The server never calls a model. It only hands out texts and compares numbers.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

use graph_core::StorageError;
use serde::{Deserialize, Serialize};

use crate::context::SearchItem;
use crate::{map_sql, GraphPool};

pub const MAX_DIMS: usize = 4096;
pub const MAX_EMBED_TEXT: usize = 4000;
const SCAN_PAGE: i64 = 500;

#[derive(Debug, Clone, Serialize)]
pub struct PendingItem {
    pub kind: &'static str,
    pub id: String,
    pub text: String,
    pub text_hash: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EmbeddingInput {
    pub kind: String,
    pub id: String,
    pub text_hash: String,
    pub vector: Vec<f32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EmbeddingStats {
    pub model: String,
    pub stored: i64,
    pub pending: usize,
}

/// Stable 64-bit FNV-1a, hex. Only used to notice that an item's text changed.
pub fn text_hash(text: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn clip(text: &str) -> String {
    text.chars().take(MAX_EMBED_TEXT).collect()
}

/// Every current item in a group with the exact text the client should embed.
pub async fn embedding_texts(
    pool: &GraphPool,
    group_id: &str,
) -> Result<Vec<PendingItem>, StorageError> {
    let mut out = Vec::new();
    let entities: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT id, name, entity_type, summary FROM entities WHERE group_id = ?1 AND status = 'active' ORDER BY id",
    )
    .bind(group_id)
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)?;
    for (id, name, entity_type, summary) in entities {
        let text = clip(&match summary {
            Some(summary) if !summary.trim().is_empty() => format!("{name} ({entity_type}): {summary}"),
            _ => format!("{name} ({entity_type})"),
        });
        out.push(PendingItem { kind: "entity", text_hash: text_hash(&text), id, text });
    }
    let facts: Vec<(String, String, String, String, String)> = sqlx::query_as(
        "SELECT e.id, s.name, e.relation_type, t.name, e.fact
         FROM edges e JOIN entities s ON s.id = e.source_id JOIN entities t ON t.id = e.target_id
         WHERE e.group_id = ?1 AND e.invalid_at IS NULL AND e.relation_type NOT IN ('has_module', 'has_feature')
         ORDER BY e.id",
    )
    .bind(group_id)
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)?;
    for (id, source, relation, target, fact) in facts {
        let text = clip(&format!("{source} {relation} {target}: {fact}"));
        out.push(PendingItem { kind: "fact", text_hash: text_hash(&text), id, text });
    }
    let episodes: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, content FROM episodes WHERE group_id = ?1 AND deleted_at IS NULL ORDER BY id",
    )
    .bind(group_id)
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)?;
    for (id, content) in episodes {
        let text = clip(&content);
        out.push(PendingItem { kind: "episode", text_hash: text_hash(&text), id, text });
    }
    Ok(out)
}

async fn stored_hashes(
    pool: &GraphPool,
    group_id: &str,
    model: &str,
) -> Result<HashMap<(String, String), String>, StorageError> {
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT kind, item_id, text_hash FROM embeddings WHERE group_id = ?1 AND model = ?2",
    )
    .bind(group_id)
    .bind(model)
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)?;
    Ok(rows.into_iter().map(|(kind, id, hash)| ((kind, id), hash)).collect())
}

/// Items with no vector for `model`, or whose text changed since it was embedded.
pub async fn pending_embeddings(
    pool: &GraphPool,
    group_id: &str,
    model: &str,
    limit: usize,
) -> Result<(Vec<PendingItem>, usize), StorageError> {
    let stored = stored_hashes(pool, group_id, model).await?;
    let pending: Vec<PendingItem> = embedding_texts(pool, group_id)
        .await?
        .into_iter()
        .filter(|item| stored.get(&(item.kind.to_owned(), item.id.clone())) != Some(&item.text_hash))
        .collect();
    let total = pending.len();
    Ok((pending.into_iter().take(limit).collect(), total))
}

pub async fn embedding_stats(
    pool: &GraphPool,
    group_id: &str,
    model: &str,
) -> Result<EmbeddingStats, StorageError> {
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM embeddings WHERE group_id = ?1 AND model = ?2")
        .bind(group_id)
        .bind(model)
        .fetch_one(pool.sqlite())
        .await
        .map_err(map_sql)?;
    let (_, pending) = pending_embeddings(pool, group_id, model, 0).await?;
    Ok(EmbeddingStats { model: model.to_owned(), stored, pending })
}

/// Unit length, so a dot product is the cosine similarity.
pub fn normalize(vector: &[f32]) -> Result<Vec<f32>, StorageError> {
    if vector.is_empty() || vector.len() > MAX_DIMS {
        return Err(StorageError::Constraint(format!("vector must have 1..={MAX_DIMS} numbers")));
    }
    if vector.iter().any(|value| !value.is_finite()) {
        return Err(StorageError::Constraint("vector has a non-finite number".into()));
    }
    let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
    if norm <= f32::EPSILON {
        return Err(StorageError::Constraint("vector is all zeros".into()));
    }
    Ok(vector.iter().map(|value| value / norm).collect())
}

fn to_blob(vector: &[f32]) -> Vec<u8> {
    vector.iter().flat_map(|value| value.to_le_bytes()).collect()
}

fn from_blob(blob: &[u8]) -> Vec<f32> {
    let (chunks, _) = blob.as_chunks::<4>();
    chunks.iter().map(|chunk| f32::from_le_bytes(*chunk)).collect()
}

/// Store vectors for items of one group. All vectors for a model must have the same size.
/// An item that does not exist in the group is refused.
pub async fn upsert_embeddings(
    pool: &GraphPool,
    group_id: &str,
    model: &str,
    items: Vec<EmbeddingInput>,
    now: &str,
) -> Result<usize, StorageError> {
    if model.trim().is_empty() || model.len() > 100 {
        return Err(StorageError::Constraint("model must be 1..=100 characters".into()));
    }
    if items.len() > 500 {
        return Err(StorageError::Constraint("at most 500 embeddings per call".into()));
    }
    let known_dims: Option<i64> =
        sqlx::query_scalar("SELECT dims FROM embeddings WHERE model = ?1 LIMIT 1")
            .bind(model)
            .fetch_optional(pool.sqlite())
            .await
            .map_err(map_sql)?;
    let mut prepared: Vec<(String, String, String, Vec<f32>)> = Vec::with_capacity(items.len());
    let mut first_dims: Option<i64> = None;
    for item in items {
        let unit = normalize(&item.vector)?;
        let dims = unit.len() as i64;
        let expected = known_dims.or(first_dims);
        if let Some(expected) = expected {
            if expected != dims {
                return Err(StorageError::Constraint(format!(
                    "model {model} uses {expected} dimensions, got {dims}"
                )));
            }
        }
        let table = match item.kind.as_str() {
            "entity" => "SELECT 1 FROM entities WHERE id = ?1 AND group_id = ?2",
            "fact" => "SELECT 1 FROM edges WHERE id = ?1 AND group_id = ?2",
            "episode" => "SELECT 1 FROM episodes WHERE id = ?1 AND group_id = ?2",
            _ => return Err(StorageError::Constraint("kind must be entity, fact, or episode".into())),
        };
        let exists: Option<i64> = sqlx::query_scalar(table)
            .bind(&item.id)
            .bind(group_id)
            .fetch_optional(pool.sqlite())
            .await
            .map_err(map_sql)?;
        if exists.is_none() {
            return Err(StorageError::Constraint(format!("{} {} is not in group {group_id}", item.kind, item.id)));
        }
        first_dims.get_or_insert(dims);
        prepared.push((item.kind, item.id, item.text_hash, unit));
    }
    let mut tx = pool.begin_write().await?;
    for (kind, id, hash, unit) in &prepared {
        sqlx::query(
            "INSERT INTO embeddings (kind, item_id, group_id, model, dims, text_hash, vector, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(kind, item_id, model) DO UPDATE SET
                group_id = excluded.group_id, dims = excluded.dims, text_hash = excluded.text_hash,
                vector = excluded.vector, updated_at = excluded.updated_at",
        )
        .bind(kind)
        .bind(id)
        .bind(group_id)
        .bind(model)
        .bind(unit.len() as i64)
        .bind(hash)
        .bind(to_blob(unit))
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(map_sql)?;
    }
    tx.commit().await.map_err(map_sql)?;
    Ok(prepared.len())
}

#[derive(PartialEq)]
struct Scored(f32, String, String);

impl Eq for Scored {}

impl PartialOrd for Scored {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Scored {
    // Reversed, so the BinaryHeap keeps the lowest score on top and we can evict it.
    fn cmp(&self, other: &Self) -> Ordering {
        other.0.partial_cmp(&self.0).unwrap_or(Ordering::Equal)
    }
}

/// Cosine search over current items of one group. Reads vectors page by page, so memory
/// stays at `limit` results plus one page of rows.
pub async fn vector_search(
    pool: &GraphPool,
    group_id: &str,
    model: &str,
    query: &[f32],
    limit: usize,
) -> Result<Vec<(String, String, f32)>, StorageError> {
    let query = normalize(query)?;
    let limit = limit.clamp(1, 200);
    let mut heap: BinaryHeap<Scored> = BinaryHeap::new();
    let mut after: i64 = 0;
    loop {
        let rows: Vec<(i64, String, String, Vec<u8>)> = sqlx::query_as(
            "SELECT m.rowid, m.kind, m.item_id, m.vector FROM embeddings m
             WHERE m.group_id = ?1 AND m.model = ?2 AND m.dims = ?3 AND m.rowid > ?4
               AND CASE m.kind
                     WHEN 'entity' THEN EXISTS (SELECT 1 FROM entities x WHERE x.id = m.item_id AND x.status = 'active')
                     WHEN 'fact' THEN EXISTS (SELECT 1 FROM edges x WHERE x.id = m.item_id AND x.invalid_at IS NULL)
                     ELSE EXISTS (SELECT 1 FROM episodes x WHERE x.id = m.item_id AND x.deleted_at IS NULL)
                   END
             ORDER BY m.rowid LIMIT ?5",
        )
        .bind(group_id)
        .bind(model)
        .bind(query.len() as i64)
        .bind(after)
        .bind(SCAN_PAGE)
        .fetch_all(pool.sqlite())
        .await
        .map_err(map_sql)?;
        let Some(last) = rows.last() else { break };
        after = last.0;
        let full = rows.len() as i64 == SCAN_PAGE;
        for (_, kind, id, blob) in rows {
            let score: f32 = from_blob(&blob).iter().zip(&query).map(|(a, b)| a * b).sum();
            heap.push(Scored(score, kind, id));
            if heap.len() > limit {
                heap.pop();
            }
        }
        if !full {
            break;
        }
    }
    let mut out: Vec<_> = heap.into_iter().map(|Scored(score, kind, id)| (kind, id, score)).collect();
    out.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(Ordering::Equal));
    Ok(out)
}

/// Display rows for search results found by vector.
pub async fn describe_items(
    pool: &GraphPool,
    items: &[(String, String, f32)],
) -> Result<Vec<SearchItem>, StorageError> {
    let mut out = Vec::new();
    for (kind, id, score) in items {
        let row: Option<(String, String)> = match kind.as_str() {
            "entity" => sqlx::query_as("SELECT name || ' (' || entity_type || ')', COALESCE(summary, '') FROM entities WHERE id = ?1"),
            "fact" => sqlx::query_as("SELECT relation_type, fact FROM edges WHERE id = ?1"),
            _ => sqlx::query_as("SELECT source_type, content FROM episodes WHERE id = ?1"),
        }
        .bind(id)
        .fetch_optional(pool.sqlite())
        .await
        .map_err(map_sql)?;
        if let Some((title, text)) = row {
            out.push(SearchItem {
                kind: match kind.as_str() {
                    "entity" => "entity",
                    "fact" => "fact",
                    _ => "episode",
                },
                id: id.clone(),
                title,
                text: text.chars().take(400).collect(),
                score: f64::from(*score),
            });
        }
    }
    Ok(out)
}

/// Entity pairs whose vectors are at least `threshold` similar (possible duplicates).
pub async fn similar_entity_pairs(
    pool: &GraphPool,
    group_id: &str,
    model: &str,
    threshold: f32,
    max_entities: usize,
) -> Result<Vec<(String, String, f32)>, StorageError> {
    let rows: Vec<(String, Vec<u8>)> = sqlx::query_as(
        "SELECT m.item_id, m.vector FROM embeddings m JOIN entities x ON x.id = m.item_id
         WHERE m.group_id = ?1 AND m.model = ?2 AND m.kind = 'entity' AND x.status = 'active'
         ORDER BY m.item_id LIMIT ?3",
    )
    .bind(group_id)
    .bind(model)
    .bind(max_entities as i64)
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)?;
    let vectors: Vec<(String, Vec<f32>)> = rows.into_iter().map(|(id, blob)| (id, from_blob(&blob))).collect();
    let mut pairs = Vec::new();
    for (i, (left_id, left)) in vectors.iter().enumerate() {
        for (right_id, right) in &vectors[i + 1..] {
            if left.len() != right.len() {
                continue;
            }
            let score: f32 = left.iter().zip(right).map(|(a, b)| a * b).sum();
            if score >= threshold {
                pairs.push((left_id.clone(), right_id.clone(), score));
            }
        }
    }
    pairs.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(Ordering::Equal));
    pairs.truncate(100);
    Ok(pairs)
}

#[cfg(test)]
mod tests {
    use super::{normalize, text_hash};

    #[test]
    fn hash_is_stable_and_normalize_rejects_bad_vectors() {
        assert_eq!(text_hash("abc"), text_hash("abc"));
        assert_ne!(text_hash("abc"), text_hash("abd"));
        assert_eq!(text_hash(""), "cbf29ce484222325");
        let unit = normalize(&[3.0, 4.0]).unwrap();
        assert!((unit[0] - 0.6).abs() < 1e-6 && (unit[1] - 0.8).abs() < 1e-6);
        assert!(normalize(&[]).is_err());
        assert!(normalize(&[0.0, 0.0]).is_err());
        assert!(normalize(&[f32::NAN]).is_err());
        assert!(normalize(&vec![1.0; 4097]).is_err());
    }
}
