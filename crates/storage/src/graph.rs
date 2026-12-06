use async_trait::async_trait;
use graph_core::{
    Edge, EdgeId, EdgeRepository, EdgeStatus, Entity, EntityId, EntityRepository,
    EntityStatus, GroupId, HitKind, NewEdge, NewEntity, RetrievalEngine, RetrievalError,
    SearchHit, SearchHitPage, SearchQuery, StorageError, Timestamp,
};
use sqlx::FromRow;

use crate::{map_sql, GraphPool};

pub struct SqliteEntities {
    pool: GraphPool,
}

pub struct SqliteEdges {
    pool: GraphPool,
}

pub struct SqliteSearch {
    pool: GraphPool,
}

impl SqliteEntities {
    pub fn new(pool: GraphPool) -> Self {
        Self { pool }
    }
}

impl SqliteEdges {
    pub fn new(pool: GraphPool) -> Self {
        Self { pool }
    }
}

impl SqliteSearch {
    pub fn new(pool: GraphPool) -> Self {
        Self { pool }
    }
}

fn stamp(value: Timestamp) -> Result<String, StorageError> {
    value
        .to_rfc3339()
        .map_err(|err| StorageError::Constraint(err.to_string()))
}

fn parse_stamp(value: &str) -> Result<Timestamp, StorageError> {
    Timestamp::parse_rfc3339(value).map_err(|err| StorageError::Constraint(err.to_string()))
}

fn optional_stamp(value: Option<Timestamp>) -> Result<Option<String>, StorageError> {
    value.map(stamp).transpose()
}

#[derive(FromRow)]
struct EntityRow {
    id: String,
    group_id: String,
    name: String,
    normalized_name: String,
    entity_type: String,
    summary: Option<String>,
    status: String,
    merged_into: Option<String>,
    created_at: String,
    updated_at: String,
}

fn into_entity(row: EntityRow) -> Result<Entity, StorageError> {
    let status = match row.status.as_str() {
        "active" => EntityStatus::Active,
        "merged" => EntityStatus::Merged,
        _ => return Err(StorageError::Constraint("unknown entity status".into())),
    };
    Ok(Entity {
        id: EntityId::new(&row.id).map_err(|err| StorageError::Constraint(err.to_string()))?,
        group_id: GroupId::new(&row.group_id)
            .map_err(|err| StorageError::Constraint(err.to_string()))?,
        name: row.name,
        normalized_name: row.normalized_name,
        entity_type: row.entity_type,
        summary: row.summary,
        status,
        merged_into: row
            .merged_into
            .as_deref()
            .map(EntityId::new)
            .transpose()
            .map_err(|err| StorageError::Constraint(err.to_string()))?,
        created_at: parse_stamp(&row.created_at)?,
        updated_at: parse_stamp(&row.updated_at)?,
    })
}

#[derive(FromRow)]
struct EdgeRow {
    id: String,
    group_id: String,
    source_id: String,
    target_id: String,
    relation_type: String,
    fact: String,
    valid_at: Option<String>,
    invalid_at: Option<String>,
    created_at: String,
    expired_at: Option<String>,
    episode_id: Option<String>,
    confidence: Option<f64>,
    status: String,
}

fn into_edge(row: EdgeRow) -> Result<Edge, StorageError> {
    Ok(Edge {
        id: EdgeId::new(&row.id).map_err(|err| StorageError::Constraint(err.to_string()))?,
        group_id: GroupId::new(&row.group_id)
            .map_err(|err| StorageError::Constraint(err.to_string()))?,
        source_id: EntityId::new(&row.source_id)
            .map_err(|err| StorageError::Constraint(err.to_string()))?,
        target_id: EntityId::new(&row.target_id)
            .map_err(|err| StorageError::Constraint(err.to_string()))?,
        relation_type: row.relation_type,
        fact: row.fact,
        valid_at: row.valid_at.as_deref().map(parse_stamp).transpose()?,
        invalid_at: row.invalid_at.as_deref().map(parse_stamp).transpose()?,
        created_at: parse_stamp(&row.created_at)?,
        expired_at: row.expired_at.as_deref().map(parse_stamp).transpose()?,
        episode_id: row
            .episode_id
            .as_deref()
            .map(graph_core::EpisodeId::new)
            .transpose()
            .map_err(|err| StorageError::Constraint(err.to_string()))?,
        confidence: row.confidence,
        status: EdgeStatus::parse(&row.status)
            .map_err(|err| StorageError::Constraint(err.to_string()))?,
    })
}

pub(crate) fn intervals_overlap(
    left_start: Option<&str>,
    left_end: Option<&str>,
    right_start: Option<&str>,
    right_end: Option<&str>,
) -> bool {
    let starts_before_end = |start: Option<&str>, end: Option<&str>| match end {
        Some(end) => match start {
            Some(start) => start < end,
            None => true,
        },
        None => true,
    };
    starts_before_end(left_start, right_end) && starts_before_end(right_start, left_end)
}

#[async_trait]
impl EntityRepository for SqliteEntities {
    async fn upsert(&self, entity: NewEntity) -> Result<Entity, StorageError> {
        let now = stamp(entity.updated_at)?;
        let mut tx = self.pool.begin_write().await?;
        crate::batch::upsert_entity_tx(
            &mut tx,
            entity.group_id.as_str(),
            entity.id.as_str(),
            &entity.name,
            &entity.entity_type,
            entity.summary.as_deref(),
            &now,
        )
        .await?;
        let row: EntityRow = sqlx::query_as("SELECT * FROM entities WHERE id = ?1")
            .bind(entity.id.as_str())
            .fetch_one(&mut *tx)
            .await
            .map_err(map_sql)?;
        tx.commit().await.map_err(map_sql)?;
        into_entity(row)
    }

    async fn get(&self, id: &EntityId) -> Result<Option<Entity>, StorageError> {
        let row: Option<EntityRow> = sqlx::query_as("SELECT * FROM entities WHERE id = ?1")
            .bind(id.as_str())
            .fetch_optional(self.pool.sqlite())
            .await
            .map_err(map_sql)?;
        row.map(into_entity).transpose()
    }

    async fn find_by_normalized(
        &self,
        group_id: &GroupId,
        normalized_name: &str,
        entity_type: &str,
    ) -> Result<Option<Entity>, StorageError> {
        let row: Option<EntityRow> = sqlx::query_as(
            "SELECT * FROM entities
             WHERE group_id = ?1 AND normalized_name = ?2 AND entity_type = ?3 AND status = 'active'
             LIMIT 1",
        )
        .bind(group_id.as_str())
        .bind(normalized_name)
        .bind(entity_type)
        .fetch_optional(self.pool.sqlite())
        .await
        .map_err(map_sql)?;
        row.map(into_entity).transpose()
    }
}

#[async_trait]
impl EdgeRepository for SqliteEdges {
    async fn upsert(&self, edge: NewEdge) -> Result<Edge, StorageError> {
        let valid_at = optional_stamp(edge.valid_at)?;
        let invalid_at = optional_stamp(edge.invalid_at)?;
        let created_at = stamp(edge.created_at)?;
        let expired_at = optional_stamp(edge.expired_at)?;
        let mut tx = self.pool.begin_write().await?;
        crate::batch::upsert_edge_tx(
            &mut tx,
            edge.group_id.as_str(),
            edge.id.as_str(),
            edge.source_id.as_str(),
            edge.target_id.as_str(),
            &edge.relation_type,
            &edge.fact,
            valid_at.as_deref(),
            invalid_at.as_deref(),
            expired_at.as_deref(),
            edge.confidence,
            edge.episode_id.as_ref().map(|id| id.as_str()),
            &created_at,
        )
        .await?;
        let row: EdgeRow = sqlx::query_as("SELECT * FROM edges WHERE id = ?1")
            .bind(edge.id.as_str())
            .fetch_one(&mut *tx)
            .await
            .map_err(map_sql)?;
        tx.commit().await.map_err(map_sql)?;
        into_edge(row)
    }

    async fn get(&self, id: &EdgeId) -> Result<Option<Edge>, StorageError> {
        let row: Option<EdgeRow> = sqlx::query_as("SELECT * FROM edges WHERE id = ?1")
            .bind(id.as_str())
            .fetch_optional(self.pool.sqlite())
            .await
            .map_err(map_sql)?;
        row.map(into_edge).transpose()
    }

    async fn invalidate(
        &self,
        id: &EdgeId,
        invalid_at: Timestamp,
        expired_at: Timestamp,
    ) -> Result<(), StorageError> {
        let mut tx = self.pool.begin_write().await?;
        let result = sqlx::query("UPDATE edges SET invalid_at = ?1, expired_at = ?2 WHERE id = ?3")
            .bind(stamp(invalid_at)?)
            .bind(stamp(expired_at)?)
            .bind(id.as_str())
            .execute(&mut *tx)
            .await
            .map_err(map_sql)?;
        if result.rows_affected() == 0 {
            return Err(StorageError::NotFound);
        }
        tx.commit().await.map_err(map_sql)?;
        Ok(())
    }

    async fn timeline(
        &self,
        entity_id: &EntityId,
        valid_at: Option<Timestamp>,
        system_at: Option<Timestamp>,
    ) -> Result<Vec<Edge>, StorageError> {
        let valid = valid_at.map(stamp).transpose()?;
        let system = system_at.map(stamp).transpose()?;
        let rows: Vec<EdgeRow> = sqlx::query_as(
            "SELECT * FROM edges
             WHERE (source_id = ?1 OR target_id = ?1)
               AND (?2 IS NULL OR (valid_at IS NOT NULL AND valid_at <= ?2 AND (invalid_at IS NULL OR invalid_at > ?2)))
               AND (?3 IS NULL OR (created_at <= ?3 AND (expired_at IS NULL OR expired_at > ?3)))
             ORDER BY created_at, id",
        )
        .bind(entity_id.as_str())
        .bind(&valid)
        .bind(&system)
        .fetch_all(self.pool.sqlite())
        .await
        .map_err(map_sql)?;
        rows.into_iter().map(into_edge).collect()
    }
}

#[async_trait]
impl RetrievalEngine for SqliteSearch {
    async fn search(&self, query: SearchQuery) -> Result<SearchHitPage, RetrievalError> {
        if query.q.trim().is_empty() {
            return Ok(SearchHitPage { hits: Vec::new() });
        }
        let rows: Vec<(String, f64)> = sqlx::query_as(
            "SELECT episodes.id, bm25(episode_fts)
             FROM episode_fts
             JOIN episodes ON episodes.rowid = episode_fts.rowid
             WHERE episode_fts MATCH ?1
               AND episodes.group_id = ?2
               AND episodes.deleted_at IS NULL
             ORDER BY bm25(episode_fts)
             LIMIT ?3",
        )
        .bind(&query.q)
        .bind(query.group_id.as_str())
        .bind(query.limit)
        .fetch_all(self.pool.sqlite())
        .await
        .map_err(|err| RetrievalError::Storage(map_sql(err)))?;
        let hits = rows
            .into_iter()
            .map(|(id, score)| SearchHit {
                kind: HitKind::Episode,
                episode_id: graph_core::EpisodeId::new(&id).ok(),
                id,
                score,
                edge_id: None,
            })
            .collect();
        Ok(SearchHitPage { hits })
    }
}

impl SqliteEntities {
    pub async fn list_ids(&self, group_id: &str) -> Result<Vec<String>, StorageError> {
        sqlx::query_scalar("SELECT id FROM entities WHERE group_id = ?1 ORDER BY id")
            .bind(group_id)
            .fetch_all(self.pool.sqlite())
            .await
            .map_err(map_sql)
    }
}

impl SqliteEdges {
    pub async fn list_ids(&self, group_id: &str) -> Result<Vec<String>, StorageError> {
        sqlx::query_scalar("SELECT id FROM edges WHERE group_id = ?1 ORDER BY id")
            .bind(group_id)
            .fetch_all(self.pool.sqlite())
            .await
            .map_err(map_sql)
    }

    pub async fn list_reviews(&self, group_id: &str) -> Result<Vec<Edge>, StorageError> {
        let rows: Vec<EdgeRow> = sqlx::query_as(
            "SELECT * FROM edges WHERE group_id = ?1 AND status = 'needs_review' ORDER BY id",
        )
        .bind(group_id)
        .fetch_all(self.pool.sqlite())
        .await
        .map_err(map_sql)?;
        rows.into_iter().map(into_edge).collect()
    }

    pub async fn clear_review(&self, id: &EdgeId) -> Result<(), StorageError> {
        let mut tx = self.pool.begin_write().await?;
        let result = sqlx::query(
            "UPDATE edges SET status = 'active' WHERE id = ?1 AND status = 'needs_review'",
        )
        .bind(id.as_str())
        .execute(&mut *tx)
        .await
        .map_err(map_sql)?;
        if result.rows_affected() == 0 {
            return Err(StorageError::NotFound);
        }
        tx.commit().await.map_err(map_sql)?;
        Ok(())
    }
}
