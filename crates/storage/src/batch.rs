//! Write operations that run inside a caller's transaction, and `apply_batch`, which runs a
//! list of them all-or-nothing. The repository upserts use the same functions, so a single
//! write and a batched write follow the same rules.

use graph_core::{normalize_name, StorageError};
use serde::Serialize;
use sqlx::SqliteConnection;

use crate::graph::intervals_overlap;
use crate::secrets::refuse_secret;
use crate::{map_sql, GraphPool};

fn current_author() -> Option<String> {
    crate::GROUP_OWNER
        .try_with(|value| value.clone())
        .ok()
        .filter(|value| !value.is_empty())
}

pub const MAX_BATCH_OPS: usize = 500;

/// One write. Times are RFC3339 UTC text; the caller normalizes them.
#[derive(Debug, Clone)]
pub enum BatchOp {
    Entity { id: String, name: String, entity_type: String, summary: Option<String> },
    Edge {
        id: String,
        source_id: String,
        target_id: String,
        relation_type: String,
        fact: String,
        valid_at: Option<String>,
        invalid_at: Option<String>,
    },
    Supersede {
        old_edge_id: String,
        new_edge_id: String,
        fact: String,
        at: String,
        source_id: Option<String>,
        target_id: Option<String>,
        relation_type: Option<String>,
    },
    Invalidate { id: String, at: String },
    Episode { id: String, source_type: String, content: String, content_hash: [u8; 32], reference_time: String },
    Confirm { edge_id: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct OpResult {
    pub op: &'static str,
    pub id: String,
    /// created, updated, superseded, invalidated, existing, confirmed
    pub outcome: &'static str,
    /// For edges: active or needs_review.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// For a newly created entity: other entities in the group with the same name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub possible_duplicates: Vec<DuplicateRef>,
}

/// An existing entity that has the same name as one just written.
#[derive(Debug, Clone, Serialize)]
pub struct DuplicateRef {
    pub id: String,
    pub name: String,
    pub entity_type: String,
}

const SAME_NAME_SQL: &str = "SELECT id, name, entity_type FROM entities
     WHERE group_id = ?1 AND normalized_name = ?2 AND id <> ?3 AND status = 'active' ORDER BY id LIMIT 5";

async fn duplicates_tx(conn: &mut SqliteConnection, group_id: &str, id: &str, name: &str) -> Result<Vec<DuplicateRef>, StorageError> {
    let normalized = normalize_name(name).map_err(|err| constraint(err.to_string()))?;
    let rows: Vec<(String, String, String)> = sqlx::query_as(SAME_NAME_SQL)
        .bind(group_id)
        .bind(&normalized)
        .bind(id)
        .fetch_all(&mut *conn)
        .await
        .map_err(map_sql)?;
    Ok(rows.into_iter().map(|(id, name, entity_type)| DuplicateRef { id, name, entity_type }).collect())
}

/// Other active entities in the group with the same (normalized) name as `name`.
pub async fn possible_duplicates(pool: &GraphPool, group_id: &str, id: &str, name: &str) -> Result<Vec<DuplicateRef>, StorageError> {
    let mut conn = pool.sqlite().acquire().await.map_err(map_sql)?;
    duplicates_tx(&mut conn, group_id, id, name).await
}

/// Project entities in a group, by id.
pub async fn projects_in_group(pool: &GraphPool, group_id: &str) -> Result<Vec<String>, StorageError> {
    sqlx::query_scalar("SELECT id FROM entities WHERE group_id = ?1 AND entity_type = 'project' AND status = 'active' ORDER BY id")
        .bind(group_id)
        .fetch_all(pool.sqlite())
        .await
        .map_err(map_sql)
}

/// The group for personal facts (people, machines, preferences).
pub const PERSONAL_GROUP: &str = "default";

/// An edge may link to an entity of its own group; across groups only between
/// a project and the personal group (a person and the project they work on),
/// and only when both groups belong to the same account. Anything else is one
/// project, or one account, reaching into another.
async fn check_endpoint(conn: &mut SqliteConnection, edge_group: &str, side: &str, id: &str) -> Result<(), StorageError> {
    let found: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT entities.group_id, groups.owner_user_id FROM entities LEFT JOIN groups ON groups.id = entities.group_id
         WHERE entities.id = ?1",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(map_sql)?;
    let Some((group, owner)) = found else {
        return Err(missing_endpoint(side, id));
    };
    if group == edge_group {
        return Ok(());
    }
    if edge_group == PERSONAL_GROUP || group == PERSONAL_GROUP {
        let edge_owner: Option<Option<String>> = sqlx::query_scalar("SELECT owner_user_id FROM groups WHERE id = ?1")
            .bind(edge_group)
            .fetch_optional(&mut *conn)
            .await
            .map_err(map_sql)?;
        if edge_owner.flatten() == owner {
            return Ok(());
        }
    }
    Err(foreign_endpoint(side, id, &group, edge_group))
}

fn foreign_endpoint(side: &str, id: &str, endpoint_group: &str, edge_group: &str) -> StorageError {
    constraint(format!(
        "edge endpoint {side} \"{id}\" is in group {endpoint_group}; an edge in group {edge_group} may link only to \
         {edge_group} or {PERSONAL_GROUP}. Write it in group {endpoint_group}, or from the {PERSONAL_GROUP} group"
    ))
}

/// Says which endpoint is missing and how to fix it.
fn missing_endpoint(side: &str, id: &str) -> StorageError {
    constraint(format!(
        "edge endpoint does not exist: {side} \"{id}\" is not an entity. Create it first \
         (memory_upsert_entity; a project needs entity_type=project), or fix the id"
    ))
}

fn constraint(message: impl Into<String>) -> StorageError {
    StorageError::Constraint(message.into())
}

pub(crate) async fn ensure_group_tx(conn: &mut SqliteConnection, group_id: &str, now: &str) -> Result<(), StorageError> {
    sqlx::query("INSERT INTO groups (id, name, created_at) VALUES (?1, ?1, ?2) ON CONFLICT(id) DO NOTHING")
        .bind(group_id)
        .bind(now)
        .execute(&mut *conn)
        .await
        .map_err(map_sql)?;
    crate::claim_group(conn, group_id).await?;
    Ok(())
}

/// Insert or update an entity. Refuses to touch an entity that belongs to another group.
pub(crate) async fn upsert_entity_tx(
    conn: &mut SqliteConnection,
    group_id: &str,
    id: &str,
    name: &str,
    entity_type: &str,
    summary: Option<&str>,
    now: &str,
) -> Result<&'static str, StorageError> {
    let normalized = normalize_name(name).map_err(|err| constraint(err.to_string()))?;
    refuse_secret("name", name)?;
    refuse_secret("summary", summary.unwrap_or(""))?;
    if id.trim().is_empty() || entity_type.trim().is_empty() {
        return Err(constraint("entity id and entity_type are required"));
    }
    let existing: Option<String> = sqlx::query_scalar("SELECT group_id FROM entities WHERE id = ?1")
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(map_sql)?;
    match existing {
        Some(group) if group != group_id => Err(constraint(format!("entity {id} belongs to group {group}"))),
        Some(_) => {
            sqlx::query(
                "UPDATE entities SET name = ?1, normalized_name = ?2, entity_type = ?3, summary = ?4, updated_at = ?5 WHERE id = ?6",
            )
            .bind(name)
            .bind(&normalized)
            .bind(entity_type)
            .bind(summary)
            .bind(now)
            .bind(id)
            .execute(&mut *conn)
            .await
            .map_err(map_sql)?;
            Ok("updated")
        }
        None => {
            sqlx::query(
                "INSERT INTO entities (id, group_id, name, normalized_name, entity_type, summary, status, merged_into, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'active', NULL, ?7, ?7)",
            )
            .bind(id)
            .bind(group_id)
            .bind(name)
            .bind(&normalized)
            .bind(entity_type)
            .bind(summary)
            .bind(now)
            .execute(&mut *conn)
            .await
            .map_err(map_sql)?;
            Ok("created")
        }
    }
}

/// Insert or update an edge, with the endpoint check and the deterministic contradiction
/// check (same source, relation, target; different fact; overlapping validity -> needs_review).
/// Returns (outcome, status).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn upsert_edge_tx(
    conn: &mut SqliteConnection,
    group_id: &str,
    id: &str,
    source_id: &str,
    target_id: &str,
    relation_type: &str,
    fact: &str,
    valid_at: Option<&str>,
    invalid_at: Option<&str>,
    expired_at: Option<&str>,
    confidence: Option<f64>,
    episode_id: Option<&str>,
    created_at: &str,
) -> Result<(&'static str, &'static str), StorageError> {
    refuse_secret("fact", fact)?;
    for (side, endpoint) in [("source_id", source_id), ("target_id", target_id)] {
        check_endpoint(conn, group_id, side, endpoint).await?;
    }
    let candidates: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT fact, valid_at, invalid_at FROM edges
         WHERE source_id = ?1 AND target_id = ?2 AND relation_type = ?3 AND id <> ?4",
    )
    .bind(source_id)
    .bind(target_id)
    .bind(relation_type)
    .bind(id)
    .fetch_all(&mut *conn)
    .await
    .map_err(map_sql)?;
    let contradicted = candidates.iter().any(|(other, start, end)| {
        other != fact && intervals_overlap(start.as_deref(), end.as_deref(), valid_at, invalid_at)
    });
    let status = if contradicted { "needs_review" } else { "active" };
    let existing: Option<String> = sqlx::query_scalar("SELECT group_id FROM edges WHERE id = ?1")
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(map_sql)?;
    match existing {
        Some(group) if group != group_id => Err(constraint(format!("edge {id} belongs to group {group}"))),
        Some(_) => {
            sqlx::query(
                "UPDATE edges SET fact = ?1, valid_at = ?2, invalid_at = ?3, expired_at = ?4, confidence = ?5, status = ?6, confirmed_at = ?7
                 WHERE id = ?8",
            )
            .bind(fact)
            .bind(valid_at)
            .bind(invalid_at)
            .bind(expired_at)
            .bind(confidence)
            .bind(status)
            .bind(created_at)
            .bind(id)
            .execute(&mut *conn)
            .await
            .map_err(map_sql)?;
            Ok(("updated", status))
        }
        None => {
            sqlx::query(
                "INSERT INTO edges (
                    id, group_id, source_id, target_id, relation_type, fact, valid_at, invalid_at,
                    created_at, expired_at, episode_id, confidence, status, confirmed_at, created_by
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?9, ?14)",
            )
            .bind(id)
            .bind(group_id)
            .bind(source_id)
            .bind(target_id)
            .bind(relation_type)
            .bind(fact)
            .bind(valid_at)
            .bind(invalid_at)
            .bind(created_at)
            .bind(expired_at)
            .bind(episode_id)
            .bind(confidence)
            .bind(status)
            .bind(current_author())
            .execute(&mut *conn)
            .await
            .map_err(map_sql)?;
            Ok(("created", status))
        }
    }
}

/// group_id, source_id, target_id, relation_type, valid_at, invalid_at
type OldEdge = (String, String, String, String, Option<String>, Option<String>);

/// End `old_edge_id` at `at` and start its replacement. Returns the new edge's status.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn supersede_tx(
    conn: &mut SqliteConnection,
    group_id: &str,
    old_edge_id: &str,
    new_edge_id: &str,
    fact: &str,
    at: &str,
    now: &str,
    source_id: Option<&str>,
    target_id: Option<&str>,
    relation_type: Option<&str>,
) -> Result<&'static str, StorageError> {
    if fact.trim().is_empty() {
        return Err(constraint("fact must not be empty"));
    }
    refuse_secret("fact", fact)?;
    if old_edge_id == new_edge_id {
        return Err(constraint("new_edge_id must differ from old_edge_id"));
    }
    let old: Option<OldEdge> = sqlx::query_as(
        "SELECT group_id, source_id, target_id, relation_type, valid_at, invalid_at FROM edges WHERE id = ?1",
    )
    .bind(old_edge_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(map_sql)?;
    let Some((old_group, old_source, old_target, old_relation, old_valid, old_invalid)) = old else {
        return Err(StorageError::NotFound);
    };
    if old_group != group_id {
        return Err(StorageError::NotFound);
    }
    if old_invalid.is_some() {
        return Err(StorageError::Conflict("old fact is already ended".into()));
    }
    if let Some(start) = old_valid.as_deref() {
        if at <= start {
            return Err(constraint("at must be after the old fact's valid_at"));
        }
    }
    let taken: Option<i64> = sqlx::query_scalar("SELECT 1 FROM edges WHERE id = ?1")
        .bind(new_edge_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(map_sql)?;
    if taken.is_some() {
        return Err(StorageError::Conflict("new_edge_id already exists".into()));
    }
    let source = source_id.map(str::to_owned).unwrap_or(old_source);
    let target = target_id.map(str::to_owned).unwrap_or(old_target);
    let relation = relation_type.map(str::to_owned).unwrap_or(old_relation);
    for (side, endpoint) in [("source_id", source.as_str()), ("target_id", target.as_str())] {
        check_endpoint(conn, group_id, side, endpoint).await?;
    }
    sqlx::query("UPDATE edges SET invalid_at = ?1, expired_at = ?2 WHERE id = ?3")
        .bind(at)
        .bind(now)
        .bind(old_edge_id)
        .execute(&mut *conn)
        .await
        .map_err(map_sql)?;
    let others: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT fact, valid_at, invalid_at FROM edges WHERE source_id = ?1 AND target_id = ?2 AND relation_type = ?3",
    )
    .bind(&source)
    .bind(&target)
    .bind(&relation)
    .fetch_all(&mut *conn)
    .await
    .map_err(map_sql)?;
    let contradicted = others
        .iter()
        .any(|(other, start, end)| other != fact && intervals_overlap(start.as_deref(), end.as_deref(), Some(at), None));
    let status = if contradicted { "needs_review" } else { "active" };
    sqlx::query(
        "INSERT INTO edges (
            id, group_id, source_id, target_id, relation_type, fact, valid_at, invalid_at,
            created_at, expired_at, episode_id, confidence, status, confirmed_at, created_by
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, NULL, NULL, NULL, ?9, ?8, ?10)",
    )
    .bind(new_edge_id)
    .bind(group_id)
    .bind(&source)
    .bind(&target)
    .bind(&relation)
    .bind(fact)
    .bind(at)
    .bind(now)
    .bind(status)
    .bind(current_author())
    .execute(&mut *conn)
    .await
    .map_err(map_sql)?;
    Ok(status)
}

async fn invalidate_tx(conn: &mut SqliteConnection, group_id: &str, id: &str, at: &str, now: &str) -> Result<(), StorageError> {
    let changed = sqlx::query("UPDATE edges SET invalid_at = ?1, expired_at = ?2 WHERE id = ?3 AND group_id = ?4")
        .bind(at)
        .bind(now)
        .bind(id)
        .bind(group_id)
        .execute(&mut *conn)
        .await
        .map_err(map_sql)?
        .rows_affected();
    if changed == 0 {
        return Err(constraint(format!("edge {id} is not in group {group_id}")));
    }
    Ok(())
}

async fn confirm_tx(conn: &mut SqliteConnection, group_id: &str, id: &str, now: &str) -> Result<(), StorageError> {
    let changed = sqlx::query(
        "UPDATE edges SET confirmed_at = ?1 WHERE id = ?2 AND group_id = ?3 AND invalid_at IS NULL",
    )
    .bind(now)
    .bind(id)
    .bind(group_id)
    .execute(&mut *conn)
    .await
    .map_err(map_sql)?
    .rows_affected();
    if changed == 0 {
        return Err(constraint(format!("edge {id} is not a current fact in group {group_id}")));
    }
    Ok(())
}

async fn episode_tx(
    conn: &mut SqliteConnection,
    group_id: &str,
    op: (&str, &str, &str, &[u8; 32], &str),
    now: &str,
) -> Result<&'static str, StorageError> {
    let (id, source_type, content, hash, reference_time) = op;
    refuse_secret("content", content)?;
    let existing: Option<i64> = sqlx::query_scalar("SELECT 1 FROM episodes WHERE content_hash = ?1 AND group_id = ?2")
        .bind(hash.as_slice())
        .bind(group_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(map_sql)?;
    if existing.is_some() {
        return Ok("existing");
    }
    sqlx::query(
        "INSERT INTO episodes (id, group_id, source_type, content, content_hash, reference_time, created_at, deleted_at,
                               extraction_status, extraction_error, metadata_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, 'skipped', NULL, NULL)",
    )
    .bind(id)
    .bind(group_id)
    .bind(source_type)
    .bind(content)
    .bind(hash.as_slice())
    .bind(reference_time)
    .bind(now)
    .execute(&mut *conn)
    .await
    .map_err(map_sql)?;
    Ok("created")
}

/// Run every op in one write transaction. Any failure rolls everything back and names the
/// failing op by its index.
pub async fn apply_batch(
    pool: &GraphPool,
    group_id: &str,
    ops: Vec<BatchOp>,
    now: &str,
) -> Result<Vec<OpResult>, StorageError> {
    if ops.is_empty() {
        return Err(constraint("ops must not be empty"));
    }
    if ops.len() > MAX_BATCH_OPS {
        return Err(constraint(format!("at most {MAX_BATCH_OPS} ops per batch")));
    }
    let mut tx = pool.begin_write().await?;
    let outcome: Result<Vec<OpResult>, StorageError> = async {
        ensure_group_tx(&mut tx, group_id, now).await?;
        let mut results = Vec::with_capacity(ops.len());
        for (index, op) in ops.iter().enumerate() {
            let result = run_op(&mut tx, group_id, op, now).await.map_err(|err| match err {
                StorageError::NotFound => constraint(format!("op {index}: not found")),
                StorageError::Constraint(message) => constraint(format!("op {index}: {message}")),
                StorageError::Conflict(message) => StorageError::Conflict(format!("op {index}: {message}")),
                other => other,
            })?;
            results.push(result);
        }
        Ok(results)
    }
    .await;
    match outcome {
        Ok(results) => {
            tx.commit().await.map_err(map_sql)?;
            Ok(results)
        }
        Err(err) => {
            // The connection may be left inside the transaction if the rollback
            // fails too (a disk I/O error does both). It is closed on release,
            // so the next write gets a fresh one.
            pool.discard_next_release();
            let _ = tx.rollback().await;
            Err(err)
        }
    }
}

async fn run_op(conn: &mut SqliteConnection, group_id: &str, op: &BatchOp, now: &str) -> Result<OpResult, StorageError> {
    Ok(match op {
        BatchOp::Entity { id, name, entity_type, summary } => {
            let outcome = upsert_entity_tx(conn, group_id, id, name, entity_type, summary.as_deref(), now).await?;
            let possible_duplicates = if outcome == "created" { duplicates_tx(conn, group_id, id, name).await? } else { Vec::new() };
            OpResult { op: "entity", id: id.clone(), outcome, status: None, possible_duplicates }
        }
        BatchOp::Edge { id, source_id, target_id, relation_type, fact, valid_at, invalid_at } => {
            if fact.trim().is_empty() {
                return Err(constraint("fact must not be empty"));
            }
            let (outcome, status) = upsert_edge_tx(
                conn, group_id, id, source_id, target_id, relation_type, fact,
                valid_at.as_deref(), invalid_at.as_deref(), None, None, None, now,
            )
            .await?;
            OpResult { op: "edge", id: id.clone(), outcome, status: Some(status.to_owned()), possible_duplicates: Vec::new() }
        }
        BatchOp::Supersede { old_edge_id, new_edge_id, fact, at, source_id, target_id, relation_type } => {
            let status = supersede_tx(
                conn, group_id, old_edge_id, new_edge_id, fact, at, now,
                source_id.as_deref(), target_id.as_deref(), relation_type.as_deref(),
            )
            .await?;
            OpResult { op: "supersede", id: new_edge_id.clone(), outcome: "superseded", status: Some(status.to_owned()), possible_duplicates: Vec::new() }
        }
        BatchOp::Invalidate { id, at } => {
            invalidate_tx(conn, group_id, id, at, now).await?;
            OpResult { op: "invalidate", id: id.clone(), outcome: "invalidated", status: None, possible_duplicates: Vec::new() }
        }
        BatchOp::Episode { id, source_type, content, content_hash, reference_time } => {
            let outcome = episode_tx(conn, group_id, (id, source_type, content, content_hash, reference_time), now).await?;
            OpResult { op: "episode", id: id.clone(), outcome, status: None, possible_duplicates: Vec::new() }
        }
        BatchOp::Confirm { edge_id } => {
            confirm_tx(conn, group_id, edge_id, now).await?;
            OpResult { op: "confirm", id: edge_id.clone(), outcome: "confirmed", status: None, possible_duplicates: Vec::new() }
        }
    })
}

/// Which group holds this id (entity, edge, or episode), if any.
pub async fn item_group(pool: &GraphPool, id: &str) -> Result<Option<String>, StorageError> {
    sqlx::query_scalar(
        "SELECT group_id FROM entities WHERE id = ?1
         UNION ALL SELECT group_id FROM edges WHERE id = ?1
         UNION ALL SELECT group_id FROM episodes WHERE id = ?1
         LIMIT 1",
    )
    .bind(id)
    .fetch_optional(pool.sqlite())
    .await
    .map_err(map_sql)
}

/// The current `status` edge of a feature, if any.
pub async fn current_status_edge(pool: &GraphPool, feature_id: &str) -> Result<Option<(String, String)>, StorageError> {
    sqlx::query_as(
        "SELECT id, group_id FROM edges WHERE source_id = ?1 AND relation_type = 'status' AND invalid_at IS NULL
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(feature_id)
    .fetch_optional(pool.sqlite())
    .await
    .map_err(map_sql)
}

/// Current todo/bug/decision edges pointing at an item (to close it).
pub async fn open_links_to(pool: &GraphPool, item_id: &str) -> Result<Vec<String>, StorageError> {
    sqlx::query_scalar(
        "SELECT id FROM edges WHERE target_id = ?1 AND relation_type IN ('todo', 'bug', 'decision') AND invalid_at IS NULL ORDER BY id",
    )
    .bind(item_id)
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)
}

/// Current facts touching an entity (to confirm them all at once).
pub async fn current_edges_of(pool: &GraphPool, entity_id: &str) -> Result<Vec<String>, StorageError> {
    sqlx::query_scalar(
        "SELECT id FROM edges WHERE (source_id = ?1 OR target_id = ?1) AND invalid_at IS NULL ORDER BY id",
    )
    .bind(entity_id)
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)
}

// ---------- folders -> projects ----------

/// Lowercase, forward slashes, no trailing slash: c:\Work\App\ -> c:/work/app
pub fn folder_key(folder: &str) -> String {
    let mut key = folder.trim().replace('\\', "/").to_lowercase();
    while key.len() > 1 && key.ends_with('/') {
        key.pop();
    }
    key
}

/// Folder links belong to an account (`user_id`; '' for the legacy single token):
/// two people can link the same folder path to different projects.
pub async fn link_folder(
    pool: &GraphPool,
    user_id: &str,
    folder: &str,
    project_id: &str,
    group_id: &str,
    now: &str,
) -> Result<String, StorageError> {
    let key = folder_key(folder);
    if key.is_empty() {
        return Err(constraint("folder must not be empty"));
    }
    let mut tx = pool.begin_write().await?;
    ensure_group_tx(&mut tx, group_id, now).await?;
    sqlx::query(
        "INSERT INTO workspaces (user_id, folder_key, folder, project_id, group_id, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(user_id, folder_key) DO UPDATE SET folder = excluded.folder, project_id = excluded.project_id,
            group_id = excluded.group_id, updated_at = excluded.updated_at",
    )
    .bind(user_id)
    .bind(&key)
    .bind(folder.trim())
    .bind(project_id)
    .bind(group_id)
    .bind(now)
    .execute(&mut *tx)
    .await
    .map_err(map_sql)?;
    tx.commit().await.map_err(map_sql)?;
    Ok(key)
}

/// This account's project for a folder: an exact match, else the closest linked parent folder.
pub async fn resolve_folder(pool: &GraphPool, user_id: &str, folder: &str) -> Result<Option<(String, String, String)>, StorageError> {
    let mut key = folder_key(folder);
    loop {
        let found: Option<(String, String, String)> =
            sqlx::query_as("SELECT folder, project_id, group_id FROM workspaces WHERE user_id = ?1 AND folder_key = ?2")
                .bind(user_id)
                .bind(&key)
                .fetch_optional(pool.sqlite())
                .await
                .map_err(map_sql)?;
        if found.is_some() {
            return Ok(found);
        }
        match key.rfind('/') {
            Some(0) | None => return Ok(None),
            Some(index) => key.truncate(index),
        }
    }
}

pub async fn list_folders(pool: &GraphPool, user_id: &str) -> Result<Vec<(String, String, String)>, StorageError> {
    sqlx::query_as("SELECT folder, project_id, group_id FROM workspaces WHERE user_id = ?1 ORDER BY folder_key")
        .bind(user_id)
        .fetch_all(pool.sqlite())
        .await
        .map_err(map_sql)
}

#[cfg(test)]
mod tests {
    use super::folder_key;

    #[test]
    fn folder_keys_are_case_and_slash_insensitive() {
        assert_eq!(folder_key("C:\\Work\\App\\"), "c:/work/app");
        assert_eq!(folder_key("/home/u/proj/"), "/home/u/proj");
        assert_eq!(folder_key("  "), "");
    }
}
