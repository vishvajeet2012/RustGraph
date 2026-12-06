use async_trait::async_trait;
use graph_core::{
    Episode, EpisodeId, EpisodeInsert, EpisodeRepository, ExtractionStatus, GroupId, NewEpisode,
    StorageError, Timestamp,
};
use sqlx::FromRow;

use crate::{map_sql, GraphPool};

pub struct SqliteEpisodes {
    pool: GraphPool,
}

impl SqliteEpisodes {
    pub fn new(pool: GraphPool) -> Self {
        Self { pool }
    }
}

#[derive(FromRow)]
struct EpisodeRow {
    id: String,
    group_id: String,
    source_type: String,
    content: String,
    content_hash: Vec<u8>,
    reference_time: String,
    created_at: String,
    deleted_at: Option<String>,
    extraction_status: String,
    extraction_error: Option<String>,
    metadata_json: Option<String>,
}

fn stamp(value: Timestamp) -> Result<String, StorageError> {
    value
        .to_rfc3339()
        .map_err(|err| StorageError::Constraint(err.to_string()))
}

fn parse_stamp(value: &str) -> Result<Timestamp, StorageError> {
    Timestamp::parse_rfc3339(value).map_err(|err| StorageError::Constraint(err.to_string()))
}

fn into_episode(row: EpisodeRow) -> Result<Episode, StorageError> {
    let hash: [u8; 32] = row
        .content_hash
        .try_into()
        .map_err(|_| StorageError::Constraint("content hash must be 32 bytes".into()))?;
    Ok(Episode {
        id: EpisodeId::new(&row.id).map_err(|err| StorageError::Constraint(err.to_string()))?,
        group_id: GroupId::new(&row.group_id)
            .map_err(|err| StorageError::Constraint(err.to_string()))?,
        source_type: row.source_type,
        content: row.content,
        content_hash: hash,
        reference_time: parse_stamp(&row.reference_time)?,
        created_at: parse_stamp(&row.created_at)?,
        deleted_at: row.deleted_at.as_deref().map(parse_stamp).transpose()?,
        extraction_status: ExtractionStatus::parse(&row.extraction_status)
            .map_err(|err| StorageError::Constraint(err.to_string()))?,
        extraction_error: row.extraction_error,
        metadata_json: row.metadata_json,
    })
}

#[async_trait]
impl EpisodeRepository for SqliteEpisodes {
    async fn insert_if_absent(&self, episode: NewEpisode) -> Result<EpisodeInsert, StorageError> {
        crate::secrets::refuse_secret("content", &episode.content)?;
        let mut tx = self.pool.begin_write().await?;
        let existing: Option<EpisodeRow> =
            sqlx::query_as("SELECT * FROM episodes WHERE content_hash = ?1 AND group_id = ?2")
                .bind(episode.content_hash.as_slice())
                .bind(episode.group_id.as_str())
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_sql)?;
        if let Some(row) = existing {
            return Ok(EpisodeInsert::Existing(into_episode(row)?));
        }
        sqlx::query(
            "INSERT INTO episodes (
                id, group_id, source_type, content, content_hash, reference_time,
                created_at, deleted_at, extraction_status, extraction_error, metadata_json
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, NULL, ?9)",
        )
        .bind(episode.id.as_str())
        .bind(episode.group_id.as_str())
        .bind(&episode.source_type)
        .bind(&episode.content)
        .bind(episode.content_hash.as_slice())
        .bind(stamp(episode.reference_time)?)
        .bind(stamp(episode.created_at)?)
        .bind(episode.extraction_status.as_str())
        .bind(&episode.metadata_json)
        .execute(&mut *tx)
        .await
        .map_err(map_sql)?;
        tx.commit().await.map_err(map_sql)?;
        Ok(EpisodeInsert::Created(Episode {
            id: episode.id,
            group_id: episode.group_id,
            source_type: episode.source_type,
            content: episode.content,
            content_hash: episode.content_hash,
            reference_time: episode.reference_time,
            created_at: episode.created_at,
            deleted_at: None,
            extraction_status: episode.extraction_status,
            extraction_error: None,
            metadata_json: episode.metadata_json,
        }))
    }

    async fn get(&self, id: &EpisodeId) -> Result<Option<Episode>, StorageError> {
        let row: Option<EpisodeRow> = sqlx::query_as(
            "SELECT * FROM episodes WHERE id = ?1 AND deleted_at IS NULL",
        )
        .bind(id.as_str())
        .fetch_optional(self.pool.sqlite())
        .await
        .map_err(map_sql)?;
        row.map(into_episode).transpose()
    }

    async fn soft_delete(&self, id: &EpisodeId, deleted_at: Timestamp) -> Result<(), StorageError> {
        let mut tx = self.pool.begin_write().await?;
        let result = sqlx::query("UPDATE episodes SET deleted_at = ?1 WHERE id = ?2 AND deleted_at IS NULL")
            .bind(stamp(deleted_at)?)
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

    async fn set_extraction_status(
        &self,
        id: &EpisodeId,
        status: ExtractionStatus,
        error_hash: Option<&str>,
    ) -> Result<(), StorageError> {
        let mut tx = self.pool.begin_write().await?;
        let result = sqlx::query(
            "UPDATE episodes SET extraction_status = ?1, extraction_error = ?2 WHERE id = ?3",
        )
        .bind(status.as_str())
        .bind(error_hash)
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
