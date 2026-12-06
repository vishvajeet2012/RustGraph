//! Remove an entity, a fact, or an episode for good.
//!
//! memory_invalidate ends a fact and keeps it as history; this is for what should not
//! be in the vault at all: a test entry, a duplicate nobody wants to merge, or text that
//! should never have been stored. It cannot be undone. The audit log records who removed
//! what, by id only, never the text.

use graph_core::StorageError;
use serde::Serialize;
use sqlx::SqliteConnection;

use crate::{map_sql, GraphPool};

#[derive(Debug, Clone, Serialize)]
pub struct DeleteResult {
    pub kind: &'static str,
    pub id: String,
    /// Entities removed: the one named and any merged into it.
    pub entities: Vec<String>,
    pub facts_removed: u64,
}

pub async fn delete_item(
    pool: &GraphPool,
    group_id: &str,
    kind: &str,
    id: &str,
    actor: &str,
    now: &str,
) -> Result<DeleteResult, StorageError> {
    let mut tx = pool.begin_write().await?;
    let result = match kind {
        "entity" => delete_entity(&mut tx, group_id, id).await?,
        "fact" | "edge" => delete_edge(&mut tx, group_id, id).await?,
        "episode" => delete_episode(&mut tx, group_id, id).await?,
        other => {
            return Err(StorageError::Constraint(format!("kind must be entity, fact, or episode, not {other}")))
        }
    };
    let payload = serde_json::json!({
        "kind": result.kind, "id": id, "entities": result.entities, "facts_removed": result.facts_removed,
    })
    .to_string();
    sqlx::query(
        "INSERT INTO audit_log (id, group_id, action, actor, payload_json, created_at) VALUES (?1, ?2, 'delete', ?3, ?4, ?5)",
    )
    .bind(format!("delete:{}:{id}:{now}", result.kind))
    .bind(group_id)
    .bind(actor)
    .bind(payload)
    .bind(now)
    .execute(&mut *tx)
    .await
    .map_err(map_sql)?;
    tx.commit().await.map_err(map_sql)?;
    Ok(result)
}

/// The item's group, or NotFound when it is missing or in another group.
async fn in_group(conn: &mut SqliteConnection, table: &str, id: &str, group_id: &str) -> Result<(), StorageError> {
    let sql = match table {
        "entities" => "SELECT group_id FROM entities WHERE id = ?1",
        "edges" => "SELECT group_id FROM edges WHERE id = ?1",
        _ => "SELECT group_id FROM episodes WHERE id = ?1",
    };
    let found: Option<String> = sqlx::query_scalar(sql).bind(id).fetch_optional(&mut *conn).await.map_err(map_sql)?;
    match found {
        Some(group) if group == group_id => Ok(()),
        _ => Err(StorageError::NotFound),
    }
}

async fn remove_edge_rows(conn: &mut SqliteConnection, edge_id: &str) -> Result<(), StorageError> {
    for sql in ["DELETE FROM embeddings WHERE kind = 'fact' AND item_id = ?1", "DELETE FROM edges WHERE id = ?1"] {
        sqlx::query(sql).bind(edge_id).execute(&mut *conn).await.map_err(map_sql)?;
    }
    Ok(())
}

async fn delete_entity(conn: &mut SqliteConnection, group_id: &str, id: &str) -> Result<DeleteResult, StorageError> {
    in_group(conn, "entities", id, group_id).await?;
    // The entity and everything merged into it: losers point at their winner.
    let mut ids = vec![id.to_owned()];
    let mut at = 0;
    while at < ids.len() {
        let losers: Vec<String> = sqlx::query_scalar("SELECT id FROM entities WHERE merged_into = ?1")
            .bind(&ids[at])
            .fetch_all(&mut *conn)
            .await
            .map_err(map_sql)?;
        for loser in losers {
            if !ids.contains(&loser) {
                ids.push(loser);
            }
        }
        at += 1;
    }
    let mut facts = 0u64;
    for entity in &ids {
        let edges: Vec<String> = sqlx::query_scalar("SELECT id FROM edges WHERE source_id = ?1 OR target_id = ?1")
            .bind(entity)
            .fetch_all(&mut *conn)
            .await
            .map_err(map_sql)?;
        for edge in &edges {
            remove_edge_rows(conn, edge).await?;
        }
        facts += edges.len() as u64;
        for sql in [
            "DELETE FROM entity_aliases WHERE entity_id = ?1",
            "DELETE FROM community_members WHERE entity_id = ?1",
            "DELETE FROM merge_log WHERE winner_id = ?1 OR loser_id = ?1",
            "DELETE FROM embeddings WHERE kind = 'entity' AND item_id = ?1",
        ] {
            sqlx::query(sql).bind(entity).execute(&mut *conn).await.map_err(map_sql)?;
        }
    }
    // Losers first: each points at the one it was merged into.
    for entity in ids.iter().rev() {
        sqlx::query("DELETE FROM entities WHERE id = ?1").bind(entity).execute(&mut *conn).await.map_err(map_sql)?;
    }
    Ok(DeleteResult { kind: "entity", id: id.to_owned(), entities: ids, facts_removed: facts })
}

async fn delete_edge(conn: &mut SqliteConnection, group_id: &str, id: &str) -> Result<DeleteResult, StorageError> {
    in_group(conn, "edges", id, group_id).await?;
    remove_edge_rows(conn, id).await?;
    Ok(DeleteResult { kind: "fact", id: id.to_owned(), entities: Vec::new(), facts_removed: 1 })
}

async fn delete_episode(conn: &mut SqliteConnection, group_id: &str, id: &str) -> Result<DeleteResult, StorageError> {
    in_group(conn, "episodes", id, group_id).await?;
    for sql in [
        "UPDATE edges SET episode_id = NULL WHERE episode_id = ?1",
        "DELETE FROM saga_episodes WHERE episode_id = ?1",
        "DELETE FROM embeddings WHERE kind = 'episode' AND item_id = ?1",
        "DELETE FROM episodes WHERE id = ?1",
    ] {
        sqlx::query(sql).bind(id).execute(&mut *conn).await.map_err(map_sql)?;
    }
    Ok(DeleteResult { kind: "episode", id: id.to_owned(), entities: Vec::new(), facts_removed: 0 })
}
