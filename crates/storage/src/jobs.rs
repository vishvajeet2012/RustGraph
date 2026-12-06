use graph_core::StorageError;

use crate::{map_sql, GraphPool};

pub async fn index_episode(pool: &GraphPool, episode_id: &str) -> Result<(), StorageError> {
    let at = "2020-01-01T00:00:00Z";
    let mut tx = pool.begin_write().await?;
    let group_id: Option<String> =
        sqlx::query_scalar("SELECT group_id FROM episodes WHERE id = ?1")
            .bind(episode_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_sql)?;
    let Some(group_id) = group_id else {
        return Err(StorageError::NotFound);
    };
    let saga_id = format!("saga-{group_id}");
    let community_id = format!("community-{group_id}");
    sqlx::query(
        "INSERT INTO sagas (id, group_id, name, summary, created_at)
         VALUES (?1, ?2, ?2, NULL, ?3)
         ON CONFLICT(id) DO NOTHING",
    )
    .bind(&saga_id)
    .bind(&group_id)
    .bind(at)
    .execute(&mut *tx)
    .await
    .map_err(map_sql)?;
    let sequence: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(sequence), 0) + 1 FROM saga_episodes WHERE saga_id = ?1",
    )
    .bind(&saga_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(map_sql)?;
    sqlx::query(
        "INSERT INTO saga_episodes (saga_id, episode_id, sequence)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(saga_id, episode_id) DO NOTHING",
    )
    .bind(&saga_id)
    .bind(episode_id)
    .bind(sequence)
    .execute(&mut *tx)
    .await
    .map_err(map_sql)?;
    sqlx::query(
        "INSERT INTO communities (id, group_id, name, summary, created_at)
         VALUES (?1, ?2, ?2, NULL, ?3)
         ON CONFLICT(id) DO NOTHING",
    )
    .bind(&community_id)
    .bind(&group_id)
    .bind(at)
    .execute(&mut *tx)
    .await
    .map_err(map_sql)?;
    sqlx::query(
        "INSERT INTO community_members (community_id, entity_id)
         SELECT ?1, id FROM entities WHERE group_id = ?2
         ON CONFLICT(community_id, entity_id) DO NOTHING",
    )
    .bind(&community_id)
    .bind(&group_id)
    .execute(&mut *tx)
    .await
    .map_err(map_sql)?;
    tx.commit().await.map_err(map_sql)?;
    Ok(())
}
