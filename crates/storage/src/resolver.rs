use async_trait::async_trait;
use graph_core::{
    normalize_name, EntityId, MergeId, MergeRequest, NewEntity, ResolveOutcome, Resolver,
    ResolverError, StorageError,
};
use serde::{Deserialize, Serialize};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use crate::{map_sql, GraphPool};

pub struct SqliteResolver {
    pool: GraphPool,
}

impl SqliteResolver {
    pub fn new(pool: GraphPool) -> Self {
        Self { pool }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Snapshot {
    loser_name: String,
    loser_normalized: String,
    edges: Vec<EdgeSnap>,
    aliases: Vec<AliasSnap>,
    created_alias_id: Option<String>,
    undone: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct EdgeSnap {
    id: String,
    source_id: String,
    target_id: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct AliasSnap {
    id: String,
    entity_id: String,
}

fn now_stamp() -> Result<String, ResolverError> {
    // Whole seconds in UTC so stored times compare correctly as text.
    OffsetDateTime::now_utc()
        .replace_nanosecond(0)
        .map_err(|_| ResolverError::Rejected("clock format failed".into()))?
        .format(&Rfc3339)
        .map_err(|_| ResolverError::Rejected("clock format failed".into()))
}

fn storage(err: sqlx::Error) -> ResolverError {
    ResolverError::Storage(map_sql(err))
}

#[async_trait]
impl Resolver for SqliteResolver {
    async fn resolve(&self, candidate: NewEntity) -> Result<ResolveOutcome, ResolverError> {
        let normalized = normalize_name(&candidate.name)
            .map_err(|err| ResolverError::Rejected(err.to_string()))?;
        let mut tx = self.pool.begin_write().await.map_err(|err| ResolverError::Storage(err))?;
        let exact: Option<String> = sqlx::query_scalar(
            "SELECT id FROM entities
             WHERE group_id = ?1 AND normalized_name = ?2 AND entity_type = ?3
               AND status = 'active' AND id <> ?4
             LIMIT 1",
        )
        .bind(candidate.group_id.as_str())
        .bind(&normalized)
        .bind(&candidate.entity_type)
        .bind(candidate.id.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?;
        if let Some(winner) = exact {
            return Ok(ResolveOutcome::Merged {
                winner_id: EntityId::new(&winner).map_err(|err| ResolverError::Rejected(err.to_string()))?,
                loser_id: candidate.id,
            });
        }
        let alias: Option<String> = sqlx::query_scalar(
            "SELECT entities.id FROM entity_aliases
             JOIN entities ON entities.id = entity_aliases.entity_id
             WHERE entities.group_id = ?1 AND entity_aliases.alias_normalized = ?2
               AND entities.entity_type = ?3 AND entities.status = 'active'
               AND entities.id <> ?4
             LIMIT 1",
        )
        .bind(candidate.group_id.as_str())
        .bind(&normalized)
        .bind(&candidate.entity_type)
        .bind(candidate.id.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?;
        drop(tx);
        if let Some(winner) = alias {
            return Ok(ResolveOutcome::Merged {
                winner_id: EntityId::new(&winner).map_err(|err| ResolverError::Rejected(err.to_string()))?,
                loser_id: candidate.id,
            });
        }
        Ok(ResolveOutcome::Unique(candidate.id))
    }

    async fn merge(&self, request: MergeRequest) -> Result<MergeId, ResolverError> {
        let at = now_stamp()?;
        let mut tx = self.pool.begin_write().await.map_err(|err| ResolverError::Storage(err))?;
        let winner_ok: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM entities WHERE id = ?1 AND group_id = ?2 AND status = 'active'",
        )
        .bind(request.winner_id.as_str())
        .bind(request.group_id.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?;
        if winner_ok.is_none() {
            return Err(ResolverError::Storage(StorageError::NotFound));
        }
        let loser: Option<(String, String)> = sqlx::query_as(
            "SELECT name, normalized_name FROM entities
             WHERE id = ?1 AND group_id = ?2 AND status = 'active'",
        )
        .bind(request.loser_id.as_str())
        .bind(request.group_id.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?;
        let Some((loser_name, loser_normalized)) = loser else {
            return Err(ResolverError::Storage(StorageError::Conflict(
                "loser is not an active entity".into(),
            )));
        };
        let edges: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT id, source_id, target_id FROM edges WHERE source_id = ?1 OR target_id = ?1",
        )
        .bind(request.loser_id.as_str())
        .fetch_all(&mut *tx)
        .await
        .map_err(storage)?;
        let aliases: Vec<(String, String)> = sqlx::query_as(
            "SELECT id, entity_id FROM entity_aliases WHERE entity_id = ?1",
        )
        .bind(request.loser_id.as_str())
        .fetch_all(&mut *tx)
        .await
        .map_err(storage)?;
        sqlx::query("UPDATE edges SET source_id = ?1 WHERE source_id = ?2")
            .bind(request.winner_id.as_str())
            .bind(request.loser_id.as_str())
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        sqlx::query("UPDATE edges SET target_id = ?1 WHERE target_id = ?2")
            .bind(request.winner_id.as_str())
            .bind(request.loser_id.as_str())
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        sqlx::query("UPDATE entity_aliases SET entity_id = ?1 WHERE entity_id = ?2")
            .bind(request.winner_id.as_str())
            .bind(request.loser_id.as_str())
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        let created_alias_id = format!("alias-{}", request.loser_id.as_str());
        sqlx::query(
            "INSERT INTO entity_aliases (id, entity_id, alias, alias_normalized, source, created_at)
             VALUES (?1, ?2, ?3, ?4, 'merge', ?5)",
        )
        .bind(&created_alias_id)
        .bind(request.winner_id.as_str())
        .bind(&loser_name)
        .bind(&loser_normalized)
        .bind(&at)
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
        let updated = sqlx::query(
            "UPDATE entities SET status = 'merged', merged_into = ?1, updated_at = ?2 WHERE id = ?3",
        )
        .bind(request.winner_id.as_str())
        .bind(&at)
        .bind(request.loser_id.as_str())
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
        if updated.rows_affected() != 1 {
            return Err(ResolverError::Storage(StorageError::Conflict(
                "loser was not updated".into(),
            )));
        }
        let snapshot = Snapshot {
            loser_name,
            loser_normalized,
            edges: edges
                .into_iter()
                .map(|(id, source_id, target_id)| EdgeSnap {
                    id,
                    source_id,
                    target_id,
                })
                .collect(),
            aliases: aliases
                .into_iter()
                .map(|(id, entity_id)| AliasSnap { id, entity_id })
                .collect(),
            created_alias_id: Some(created_alias_id),
            undone: false,
        };
        let snapshot_json = serde_json::to_string(&snapshot)
            .map_err(|err| ResolverError::Rejected(err.to_string()))?;
        let merge_id = format!("merge-{}-{at}", request.loser_id.as_str());
        sqlx::query(
            "INSERT INTO merge_log (id, group_id, winner_id, loser_id, merged_at, snapshot_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(&merge_id)
        .bind(request.group_id.as_str())
        .bind(request.winner_id.as_str())
        .bind(request.loser_id.as_str())
        .bind(&at)
        .bind(&snapshot_json)
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
        let audit_id = format!("audit-{merge_id}");
        let payload = serde_json::json!({
            "winner_id": request.winner_id.as_str(),
            "loser_id": request.loser_id.as_str(),
        })
        .to_string();
        sqlx::query(
            "INSERT INTO audit_log (id, group_id, action, actor, payload_json, created_at)
             VALUES (?1, ?2, 'merge', ?3, ?4, ?5)",
        )
        .bind(&audit_id)
        .bind(request.group_id.as_str())
        .bind(&request.actor)
        .bind(&payload)
        .bind(&at)
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
        tx.commit().await.map_err(storage)?;
        MergeId::new(&merge_id).map_err(|err| ResolverError::Rejected(err.to_string()))
    }

    async fn undo(&self, merge_id: &MergeId) -> Result<(), ResolverError> {
        let mut tx = self.pool.begin_write().await.map_err(|err| ResolverError::Storage(err))?;
        let row: Option<(String, String, String)> = sqlx::query_as(
            "SELECT group_id, loser_id, snapshot_json FROM merge_log WHERE id = ?1",
        )
        .bind(merge_id.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?;
        let Some((group_id, loser_id, snapshot_json)) = row else {
            return Err(ResolverError::Storage(StorageError::NotFound));
        };
        let mut snapshot: Snapshot = serde_json::from_str(&snapshot_json)
            .map_err(|err| ResolverError::Rejected(err.to_string()))?;
        if snapshot.undone {
            return Err(ResolverError::Storage(StorageError::Conflict(
                "merge is already undone".into(),
            )));
        }
        for edge in &snapshot.edges {
            sqlx::query("UPDATE edges SET source_id = ?1, target_id = ?2 WHERE id = ?3")
                .bind(&edge.source_id)
                .bind(&edge.target_id)
                .bind(&edge.id)
                .execute(&mut *tx)
                .await
                .map_err(storage)?;
        }
        for alias in &snapshot.aliases {
            sqlx::query("UPDATE entity_aliases SET entity_id = ?1 WHERE id = ?2")
                .bind(&alias.entity_id)
                .bind(&alias.id)
                .execute(&mut *tx)
                .await
                .map_err(storage)?;
        }
        if let Some(created) = &snapshot.created_alias_id {
            sqlx::query("DELETE FROM entity_aliases WHERE id = ?1")
                .bind(created)
                .execute(&mut *tx)
                .await
                .map_err(storage)?;
        }
        sqlx::query(
            "UPDATE entities SET status = 'active', merged_into = NULL, updated_at = ?1 WHERE id = ?2",
        )
        .bind(now_stamp()?)
        .bind(&loser_id)
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
        snapshot.undone = true;
        let updated = serde_json::to_string(&snapshot)
            .map_err(|err| ResolverError::Rejected(err.to_string()))?;
        sqlx::query("UPDATE merge_log SET snapshot_json = ?1 WHERE id = ?2")
            .bind(&updated)
            .bind(merge_id.as_str())
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        let at = now_stamp()?;
        sqlx::query(
            "INSERT INTO audit_log (id, group_id, action, actor, payload_json, created_at)
             VALUES (?1, ?2, 'undo-merge', 'system', ?3, ?4)",
        )
        .bind(format!("audit-undo-{}", merge_id.as_str()))
        .bind(&group_id)
        .bind(serde_json::json!({"merge_id": merge_id.as_str()}).to_string())
        .bind(&at)
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
        tx.commit().await.map_err(storage)?;
        Ok(())
    }
}
