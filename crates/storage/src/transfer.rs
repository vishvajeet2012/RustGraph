use std::path::Path;

use graph_core::StorageError;
use sqlx::Connection;
use serde_json::{json, Value};

use crate::{map_sql, GraphPool};

pub const NEIGHBORHOOD_PAGE_SIZE: usize = 500;

pub fn paginate_ids(ids: &[String], page: u32) -> (Vec<String>, Option<u32>) {
    let start = page as usize * NEIGHBORHOOD_PAGE_SIZE;
    if start >= ids.len() {
        return (Vec::new(), None);
    }
    let end = (start + NEIGHBORHOOD_PAGE_SIZE).min(ids.len());
    let next = if end < ids.len() { Some(page + 1) } else { None };
    (ids[start..end].to_vec(), next)
}

/// id, source_id, target_id, relation_type, fact, valid_at, invalid_at, status
type GraphEdgeRow = (String, String, String, String, String, Option<String>, Option<String>, String);

pub async fn graph_page(pool: &GraphPool, group_id: &str, page: u32) -> Result<Value, StorageError> {
    let offset = page as i64 * NEIGHBORHOOD_PAGE_SIZE as i64;
    let nodes: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT id, name, entity_type, summary FROM entities
         WHERE group_id = ?1
         ORDER BY id
         LIMIT ?2 OFFSET ?3",
    )
    .bind(group_id)
    .bind(NEIGHBORHOOD_PAGE_SIZE as i64)
    .bind(offset)
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)?;
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM entities WHERE group_id = ?1")
        .bind(group_id)
        .fetch_one(pool.sqlite())
        .await
        .map_err(map_sql)?;
    let next_page = if offset + nodes.len() as i64 >= total {
        None
    } else {
        Some(page + 1)
    };
    if nodes.is_empty() {
        return Ok(json!({
            "nodes": [],
            "edges": [],
            "next_page": next_page,
            "page_size": NEIGHBORHOOD_PAGE_SIZE,
        }));
    }
    let mut clause = String::from("SELECT id, source_id, target_id, relation_type, fact, valid_at, invalid_at, status FROM edges WHERE group_id = ? AND source_id IN (");
    clause.push_str(&vec!["?"; nodes.len()].join(","));
    clause.push_str(") AND target_id IN (");
    clause.push_str(&vec!["?"; nodes.len()].join(","));
    clause.push(')');
    let mut query = sqlx::query_as::<_, GraphEdgeRow>(&clause).bind(group_id);
    for (id, _, _, _) in &nodes {
        query = query.bind(id);
    }
    for (id, _, _, _) in &nodes {
        query = query.bind(id);
    }
    let edges = query.fetch_all(pool.sqlite()).await.map_err(map_sql)?;
    Ok(json!({
        "nodes": nodes.into_iter().map(|(id, name, entity_type, summary)| json!({
            "id": id,
            "name": name,
            "entity_type": entity_type,
            "summary": summary,
        })).collect::<Vec<_>>(),
        "edges": edges.into_iter().map(|(id, source, target, relation_type, fact, valid_at, invalid_at, status)| json!({
            "id": id,
            "source": source,
            "target": target,
            "relation_type": relation_type,
            "fact": fact,
            "valid_at": valid_at,
            "invalid_at": invalid_at,
            "status": status,
        })).collect::<Vec<_>>(),
        "next_page": next_page,
        "page_size": NEIGHBORHOOD_PAGE_SIZE,
    }))
}

pub async fn neighbor_ids(pool: &GraphPool, entity_id: &str) -> Result<Vec<String>, StorageError> {
    let mut ids: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT endpoint FROM (
            SELECT source_id AS endpoint FROM edges WHERE source_id = ?1 OR target_id = ?1
            UNION
            SELECT target_id AS endpoint FROM edges WHERE source_id = ?1 OR target_id = ?1
         )
         ORDER BY endpoint",
    )
    .bind(entity_id)
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)?;
    if ids.is_empty() {
        ids.push(entity_id.to_owned());
    }
    Ok(ids)
}

pub async fn export_jsonl(pool: &GraphPool, group_id: &str) -> Result<String, StorageError> {
    let entities: Vec<(String, String, String, String, Option<String>, String)> = sqlx::query_as(
        "SELECT id, name, normalized_name, entity_type, summary, status
         FROM entities WHERE group_id = ?1 ORDER BY id",
    )
    .bind(group_id)
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)?;
    let edges: Vec<(String, String, String, String, String, Option<String>, Option<String>, String, Option<String>, String)> = sqlx::query_as(
        "SELECT id, source_id, target_id, relation_type, fact, valid_at, invalid_at, created_at, expired_at, status
         FROM edges WHERE group_id = ?1 ORDER BY id",
    )
    .bind(group_id)
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)?;
    let mut out = String::new();
    for (id, name, normalized_name, entity_type, summary, status) in entities {
        out.push_str(&json!({
            "kind": "entity",
            "id": id,
            "name": name,
            "normalized_name": normalized_name,
            "entity_type": entity_type,
            "summary": summary,
            "status": status,
        }).to_string());
        out.push('\n');
    }
    for (id, source_id, target_id, relation_type, fact, valid_at, invalid_at, created_at, expired_at, status) in edges {
        out.push_str(&json!({
            "kind": "edge",
            "id": id,
            "source_id": source_id,
            "target_id": target_id,
            "relation_type": relation_type,
            "fact": fact,
            "valid_at": valid_at,
            "invalid_at": invalid_at,
            "created_at": created_at,
            "expired_at": expired_at,
            "status": status,
        }).to_string());
        out.push('\n');
    }
    Ok(out)
}

pub async fn import_jsonl(pool: &GraphPool, group_id: &str, body: &str) -> Result<usize, StorageError> {
    for line in body.lines().filter(|line| !line.trim().is_empty()) {
        if line.contains("\"op\":\"delete\"") || line.contains("\"hard_delete\":true") {
            return Err(StorageError::Constraint(
                "import cannot hard-delete rows".into(),
            ));
        }
    }
    let created_at = "2020-01-01T00:00:00Z";
    crate::ensure_group(pool, group_id, created_at).await?;
    let mut written = 0usize;
    let mut tx = pool.begin_write().await?;
    for line in body.lines().filter(|line| !line.trim().is_empty()) {
        let value: Value = serde_json::from_str(line)
            .map_err(|err| StorageError::Constraint(err.to_string()))?;
        match value.get("kind").and_then(Value::as_str) {
            Some("entity") => {
                sqlx::query(
                    "INSERT INTO entities (
                        id, group_id, name, normalized_name, entity_type, summary, status, merged_into, created_at, updated_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?8)
                     ON CONFLICT(id) DO UPDATE SET
                        name = excluded.name,
                        normalized_name = excluded.normalized_name,
                        summary = excluded.summary,
                        updated_at = excluded.updated_at",
                )
                .bind(text(&value, "id")?)
                .bind(group_id)
                .bind(text(&value, "name")?)
                .bind(text(&value, "normalized_name")?)
                .bind(text(&value, "entity_type")?)
                .bind(value.get("summary").and_then(Value::as_str))
                .bind(value.get("status").and_then(Value::as_str).unwrap_or("active"))
                .bind(created_at)
                .execute(&mut *tx)
                .await
                .map_err(map_sql)?;
            }
            Some("edge") => {
                sqlx::query(
                    "INSERT INTO edges (
                        id, group_id, source_id, target_id, relation_type, fact, valid_at, invalid_at,
                        created_at, expired_at, episode_id, confidence, status
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, NULL, ?11)
                     ON CONFLICT(id) DO UPDATE SET
                        fact = excluded.fact,
                        valid_at = excluded.valid_at,
                        invalid_at = excluded.invalid_at,
                        status = excluded.status",
                )
                .bind(text(&value, "id")?)
                .bind(group_id)
                .bind(text(&value, "source_id")?)
                .bind(text(&value, "target_id")?)
                .bind(text(&value, "relation_type")?)
                .bind(text(&value, "fact")?)
                .bind(value.get("valid_at").and_then(Value::as_str))
                .bind(value.get("invalid_at").and_then(Value::as_str))
                .bind(text(&value, "created_at").unwrap_or(created_at))
                .bind(value.get("expired_at").and_then(Value::as_str))
                .bind(value.get("status").and_then(Value::as_str).unwrap_or("active"))
                .execute(&mut *tx)
                .await
                .map_err(map_sql)?;
            }
            _ => {
                return Err(StorageError::Constraint("unknown import record".into()));
            }
        }
        written += 1;
    }
    tx.commit().await.map_err(map_sql)?;
    Ok(written)
}

/// Replace only this user's groups with the groups in the file. Other accounts stay.
pub async fn restore_from_file(pool: &GraphPool, source: &Path, user_id: &str) -> Result<(), StorageError> {
    let rendered = source
        .to_string_lossy()
        .replace('\\', "/")
        .replace('\'', "''");
    let mut conn = pool.sqlite().acquire().await.map_err(map_sql)?;
    sqlx::query(&format!("ATTACH DATABASE '{rendered}' AS restore_src"))
        .execute(&mut *conn)
        .await
        .map_err(map_sql)?;
    let result = copy_user(&mut conn, user_id).await;
    let _ = sqlx::query("DETACH DATABASE restore_src")
        .execute(&mut *conn)
        .await;
    result
}

async fn copy_user(conn: &mut sqlx::SqliteConnection, user_id: &str) -> Result<(), StorageError> {
    let has_entities: Option<String> = sqlx::query_scalar(
        "SELECT name FROM restore_src.sqlite_master WHERE type = 'table' AND name = 'entities'",
    )
    .fetch_optional(&mut *conn)
    .await
    .map_err(map_sql)?;
    if has_entities.is_none() {
        return Err(StorageError::Constraint("backup has no entities table".into()));
    }
    let has_owner: Option<String> = sqlx::query_scalar(
        "SELECT name FROM restore_src.pragma_table_info('groups') WHERE name = 'owner_user_id'",
    )
    .fetch_optional(&mut *conn)
    .await
    .map_err(map_sql)?;
    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&mut *conn)
        .await
        .map_err(map_sql)?;
    let mut tx = conn.begin().await.map_err(map_sql)?;
    sqlx::query("CREATE TEMP TABLE keep_groups (id TEXT PRIMARY KEY)")
        .execute(&mut *tx)
        .await
        .map_err(map_sql)?;
    if has_owner.is_some() {
        sqlx::query(
            "INSERT INTO keep_groups
             SELECT id FROM restore_src.groups
             WHERE owner_user_id = ?1 OR owner_user_id IS NULL",
        )
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(map_sql)?;
    } else {
        sqlx::query("INSERT INTO keep_groups SELECT id FROM restore_src.groups")
            .execute(&mut *tx)
            .await
            .map_err(map_sql)?;
    }
    let conflict: Option<String> = sqlx::query_scalar(
        "SELECT id FROM main.groups
         WHERE id IN (SELECT id FROM keep_groups)
           AND owner_user_id IS NOT NULL
           AND owner_user_id <> ?1
         LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(map_sql)?;
    if conflict.is_some() {
        return Err(StorageError::Constraint(
            "backup contains a group owned by someone else".into(),
        ));
    }
    for statement in [
        "DELETE FROM main.entity_aliases WHERE entity_id IN (SELECT id FROM main.entities WHERE group_id IN (SELECT id FROM keep_groups))",
        "DELETE FROM main.community_members WHERE community_id IN (SELECT id FROM main.communities WHERE group_id IN (SELECT id FROM keep_groups))",
        "DELETE FROM main.saga_episodes WHERE saga_id IN (SELECT id FROM main.sagas WHERE group_id IN (SELECT id FROM keep_groups))",
        "DELETE FROM main.edges WHERE group_id IN (SELECT id FROM keep_groups)",
        "DELETE FROM main.embeddings WHERE group_id IN (SELECT id FROM keep_groups)",
        "DELETE FROM main.merge_log WHERE group_id IN (SELECT id FROM keep_groups)",
        "DELETE FROM main.audit_log WHERE group_id IN (SELECT id FROM keep_groups)",
        "DELETE FROM main.communities WHERE group_id IN (SELECT id FROM keep_groups)",
        "DELETE FROM main.sagas WHERE group_id IN (SELECT id FROM keep_groups)",
        "DELETE FROM main.workspaces WHERE group_id IN (SELECT id FROM keep_groups)",
        "DELETE FROM main.episodes WHERE group_id IN (SELECT id FROM keep_groups)",
        "DELETE FROM main.entities WHERE group_id IN (SELECT id FROM keep_groups)",
        "DELETE FROM main.groups WHERE id IN (SELECT id FROM keep_groups)",
    ] {
        sqlx::query(statement)
            .execute(&mut *tx)
            .await
            .map_err(map_sql)?;
    }
    sqlx::query(
        "INSERT INTO main.groups (id, name, created_at, owner_user_id)
         SELECT id, name, created_at, ?1 FROM restore_src.groups
         WHERE id IN (SELECT id FROM keep_groups)",
    )
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(map_sql)?;
    for table in [
        "episodes",
        "entities",
        "edges",
        "communities",
        "sagas",
        "merge_log",
        "audit_log",
        "embeddings",
    ] {
        copy_group_table(&mut *tx, table).await?;
    }
    copy_workspaces(&mut tx, user_id).await?;
    if table_exists(&mut *tx, "entity_aliases").await? {
        sqlx::query(
            "INSERT INTO main.entity_aliases
             SELECT * FROM restore_src.entity_aliases
             WHERE entity_id IN (
                SELECT id FROM restore_src.entities WHERE group_id IN (SELECT id FROM keep_groups)
             )",
        )
        .execute(&mut *tx)
        .await
        .map_err(map_sql)?;
    }
    if table_exists(&mut *tx, "community_members").await? {
        sqlx::query(
            "INSERT INTO main.community_members
             SELECT * FROM restore_src.community_members
             WHERE community_id IN (
                SELECT id FROM restore_src.communities WHERE group_id IN (SELECT id FROM keep_groups)
             )",
        )
        .execute(&mut *tx)
        .await
        .map_err(map_sql)?;
    }
    if table_exists(&mut *tx, "saga_episodes").await? {
        sqlx::query(
            "INSERT INTO main.saga_episodes
             SELECT * FROM restore_src.saga_episodes
             WHERE saga_id IN (
                SELECT id FROM restore_src.sagas WHERE group_id IN (SELECT id FROM keep_groups)
             )",
        )
        .execute(&mut *tx)
        .await
        .map_err(map_sql)?;
    }
    tx.commit().await.map_err(map_sql)?;
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&mut *conn)
        .await
        .map_err(map_sql)?;
    Ok(())
}

async fn table_exists(conn: &mut sqlx::SqliteConnection, name: &str) -> Result<bool, StorageError> {
    let found: Option<String> = sqlx::query_scalar(
        "SELECT name FROM restore_src.sqlite_master WHERE type = 'table' AND name = ?1",
    )
    .bind(name)
    .fetch_optional(&mut *conn)
    .await
    .map_err(map_sql)?;
    Ok(found.is_some())
}

/// Folder links go to the account that restores them, by column name, so a backup
/// made before links had an account (no user_id column) restores too.
async fn copy_workspaces(conn: &mut sqlx::SqliteConnection, user_id: &str) -> Result<(), StorageError> {
    if !table_exists(conn, "workspaces").await? {
        return Ok(());
    }
    sqlx::query(
        "INSERT OR REPLACE INTO main.workspaces (user_id, folder_key, folder, project_id, group_id, updated_at)
         SELECT ?1, folder_key, folder, project_id, group_id, updated_at FROM restore_src.workspaces
         WHERE group_id IN (SELECT id FROM keep_groups)",
    )
    .bind(user_id)
    .execute(&mut *conn)
    .await
    .map_err(map_sql)?;
    Ok(())
}

async fn copy_group_table(conn: &mut sqlx::SqliteConnection, table: &str) -> Result<(), StorageError> {
    if !sql_ident(table) || !table_exists(conn, table).await? {
        return Ok(());
    }
    let main_cols: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM main.pragma_table_info('{table}')"))
        .fetch_one(&mut *conn)
        .await
        .map_err(map_sql)?;
    let src_cols: i64 = sqlx::query_scalar(&format!(
        "SELECT COUNT(*) FROM restore_src.pragma_table_info('{table}')"
    ))
    .fetch_one(&mut *conn)
    .await
    .map_err(map_sql)?;
    if main_cols != src_cols {
        return Err(StorageError::Constraint(format!(
            "backup table {table} does not match this server"
        )));
    }
    sqlx::query(&format!(
        "INSERT INTO main.\"{table}\" SELECT * FROM restore_src.\"{table}\"
         WHERE group_id IN (SELECT id FROM keep_groups)"
    ))
    .execute(&mut *conn)
    .await
    .map_err(map_sql)?;
    Ok(())
}

fn sql_ident(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c == '_' || c.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

pub async fn vacuum_into(pool: &GraphPool, destination: &Path) -> Result<(), StorageError> {
    let rendered = destination.to_string_lossy().replace('\\', "/").replace('\'', "''");
    let mut conn = pool.sqlite().acquire().await.map_err(map_sql)?;
    sqlx::query(&format!("VACUUM INTO '{rendered}'"))
        .execute(&mut *conn)
        .await
        .map_err(map_sql)?;
    Ok(())
}

pub async fn soft_delete_group(
    pool: &GraphPool,
    group_id: &str,
    confirm: bool,
) -> Result<u64, StorageError> {
    if !confirm {
        return Err(StorageError::Constraint(
            "group delete requires confirmation".into(),
        ));
    }
    let mut tx = pool.begin_write().await?;
    let result = sqlx::query(
        "UPDATE episodes SET deleted_at = '2020-02-01T00:00:00Z'
         WHERE group_id = ?1 AND deleted_at IS NULL",
    )
    .bind(group_id)
    .execute(&mut *tx)
    .await
    .map_err(map_sql)?;
    sqlx::query(
        "INSERT INTO audit_log (id, group_id, action, actor, payload_json, created_at)
         VALUES (?1, ?2, 'delete-group', 'api', ?3, '2020-02-01T00:00:00Z')",
    )
    .bind(format!("audit-delete-{group_id}"))
    .bind(group_id)
    .bind(serde_json::json!({"group_id": group_id}).to_string())
    .execute(&mut *tx)
    .await
    .map_err(map_sql)?;
    tx.commit().await.map_err(map_sql)?;
    Ok(result.rows_affected())
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str, StorageError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| StorageError::Constraint(format!("{key} is required")))
}
