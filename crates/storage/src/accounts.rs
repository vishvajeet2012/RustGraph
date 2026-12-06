//! Accounts, group ownership, and per-user snapshot cleanup.
//! The bearer token is stored only as a blake3 hex. This crate does not hash it.

use std::path::Path;

use graph_core::normalize_name;
use sqlx::Connection;
use graph_core::StorageError;

use crate::{map_sql, GraphPool};

tokio::task_local! {
    pub static GROUP_OWNER: String;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub id: String,
    pub name: String,
    pub email: String,
    pub is_admin: bool,
}

pub async fn claim_group(conn: &mut sqlx::SqliteConnection, id: &str) -> Result<(), StorageError> {
    let Ok(owner) = GROUP_OWNER.try_with(|value| value.clone()) else {
        return Ok(());
    };
    if owner.is_empty() {
        return Ok(());
    }
    sqlx::query("UPDATE groups SET owner_user_id = ?1 WHERE id = ?2 AND owner_user_id IS NULL")
        .bind(owner)
        .bind(id)
        .execute(&mut *conn)
        .await
        .map_err(map_sql)?;
    Ok(())
}

/// Insert the first admin when this token hash is not already an account.
/// Existing groups with no owner become that admin's groups. The plaintext token is not needed.
pub async fn bootstrap_admin(
    pool: &GraphPool,
    id: &str,
    name: &str,
    email: &str,
    token_blake3: &str,
    at: &str,
) -> Result<(), StorageError> {
    let token_blake3 = token_blake3.trim().to_ascii_lowercase();
    if token_blake3.len() != 64 {
        return Ok(());
    }
    if find_account_by_token(pool, &token_blake3).await?.is_some() {
        return Ok(());
    }
    let email_normalized = normalize_email(email)?;
    let name_normalized = normalize_name(name).map_err(|err| StorageError::Constraint(err.to_string()))?;
    let existing: Option<String> = sqlx::query_scalar("SELECT id FROM users WHERE email_normalized = ?1")
        .bind(&email_normalized)
        .fetch_optional(pool.sqlite())
        .await
        .map_err(map_sql)?;
    let mut tx = pool.begin_write().await?;
    let admin_id = if let Some(existing_id) = existing {
        sqlx::query(
            "UPDATE users
             SET token_blake3 = ?1, is_admin = 1, updated_at = ?2
             WHERE id = ?3 AND token_blake3 IS NULL",
        )
        .bind(&token_blake3)
        .bind(at)
        .bind(&existing_id)
        .execute(&mut *tx)
        .await
        .map_err(map_sql)?;
        existing_id
    } else {
        sqlx::query(
            "INSERT INTO users (
                id, name, name_normalized, password_hash, created_at, updated_at, disabled_at,
                email, email_normalized, token_blake3, is_admin
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?5, NULL, ?6, ?7, ?4, 1)",
        )
        .bind(id)
        .bind(name)
        .bind(&name_normalized)
        .bind(&token_blake3)
        .bind(at)
        .bind(email.trim())
        .bind(&email_normalized)
        .execute(&mut *tx)
        .await
        .map_err(map_sql)?;
        id.to_owned()
    };
    sqlx::query("UPDATE groups SET owner_user_id = ?1 WHERE owner_user_id IS NULL")
        .bind(&admin_id)
        .execute(&mut *tx)
        .await
        .map_err(map_sql)?;
    tx.commit().await.map_err(map_sql)?;
    Ok(())
}

pub async fn create_account(
    pool: &GraphPool,
    id: &str,
    name: &str,
    email: &str,
    token_blake3: &str,
    at: &str,
) -> Result<Account, StorageError> {
    let token_blake3 = token_blake3.trim().to_ascii_lowercase();
    if token_blake3.len() != 64 {
        return Err(StorageError::Constraint("token hash is not blake3 hex".into()));
    }
    let email_normalized = normalize_email(email)?;
    let name_normalized = normalize_name(name).map_err(|err| StorageError::Constraint(err.to_string()))?;
    if id.is_empty() || id.len() > 64 {
        return Err(StorageError::Constraint("user id is invalid".into()));
    }
    let mut tx = pool.begin_write().await?;
    sqlx::query(
        "INSERT INTO users (
            id, name, name_normalized, password_hash, created_at, updated_at, disabled_at,
            email, email_normalized, token_blake3, is_admin
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?5, NULL, ?6, ?7, ?4, 0)",
    )
    .bind(id)
    .bind(name.trim())
    .bind(&name_normalized)
    .bind(&token_blake3)
    .bind(at)
    .bind(email.trim())
    .bind(&email_normalized)
    .execute(&mut *tx)
    .await
    .map_err(map_sql)?;
    tx.commit().await.map_err(map_sql)?;
    Ok(Account {
        id: id.to_owned(),
        name: name.trim().to_owned(),
        email: email.trim().to_owned(),
        is_admin: false,
    })
}

pub async fn find_account_by_token(pool: &GraphPool, token_blake3: &str) -> Result<Option<Account>, StorageError> {
    let row: Option<(String, String, String, i64, Option<String>)> = sqlx::query_as(
        "SELECT id, name, email, is_admin, disabled_at
         FROM users WHERE token_blake3 = ?1",
    )
    .bind(token_blake3)
    .fetch_optional(pool.sqlite())
    .await
    .map_err(map_sql)?;
    Ok(row.and_then(|(id, name, email, is_admin, disabled_at)| {
        if disabled_at.is_some() {
            return None;
        }
        Some(Account {
            id,
            name,
            email,
            is_admin: is_admin == 1,
        })
    }))
}

pub async fn list_accounts(pool: &GraphPool) -> Result<Vec<Account>, StorageError> {
    let rows: Vec<(String, String, String, i64)> = sqlx::query_as(
        "SELECT id, name, COALESCE(email, ''), is_admin
         FROM users WHERE disabled_at IS NULL ORDER BY name",
    )
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)?;
    Ok(rows
        .into_iter()
        .map(|(id, name, email, is_admin)| Account {
            id,
            name,
            email,
            is_admin: is_admin == 1,
        })
        .collect())
}

pub async fn user_count(pool: &GraphPool) -> Result<i64, StorageError> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(pool.sqlite())
        .await
        .map_err(map_sql)?;
    Ok(count)
}

pub async fn set_token_hash(pool: &GraphPool, id: &str, token_blake3: &str, at: &str) -> Result<(), StorageError> {
    let changed = sqlx::query("UPDATE users SET token_blake3 = ?1, password_hash = ?1, updated_at = ?2 WHERE id = ?3")
        .bind(token_blake3)
        .bind(at)
        .bind(id)
        .execute(pool.sqlite())
        .await
        .map_err(map_sql)?;
    if changed.rows_affected() == 0 {
        return Err(StorageError::NotFound);
    }
    Ok(())
}

/// Delete one account and the groups they own. Refuses the last admin.
pub async fn delete_account(pool: &GraphPool, id: &str) -> Result<(), StorageError> {
    let row: Option<(i64,)> = sqlx::query_as("SELECT is_admin FROM users WHERE id = ?1")
        .bind(id)
        .fetch_optional(pool.sqlite())
        .await
        .map_err(map_sql)?;
    let Some((is_admin,)) = row else {
        return Err(StorageError::NotFound);
    };
    if is_admin == 1 {
        let admins: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE is_admin = 1 AND disabled_at IS NULL")
            .fetch_one(pool.sqlite())
            .await
            .map_err(map_sql)?;
        if admins <= 1 {
            return Err(StorageError::Constraint("the last admin cannot be deleted".into()));
        }
    }
    let groups: Vec<String> = sqlx::query_scalar("SELECT id FROM groups WHERE owner_user_id = ?1")
        .bind(id)
        .fetch_all(pool.sqlite())
        .await
        .map_err(map_sql)?;
    let mut conn = pool.sqlite().acquire().await.map_err(map_sql)?;
    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&mut *conn)
        .await
        .map_err(map_sql)?;
    let mut tx = conn.begin().await.map_err(map_sql)?;
    for group_id in &groups {
        delete_group_rows(&mut tx, group_id).await?;
    }
    sqlx::query("DELETE FROM workspaces WHERE user_id = ?1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(map_sql)?;
    sqlx::query("DELETE FROM users WHERE id = ?1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(map_sql)?;
    tx.commit().await.map_err(map_sql)?;
    Ok(())
}

async fn delete_group_rows(conn: &mut sqlx::SqliteConnection, group_id: &str) -> Result<(), StorageError> {
    let statements = [
        "DELETE FROM entity_aliases WHERE entity_id IN (SELECT id FROM entities WHERE group_id = ?1)",
        "DELETE FROM community_members WHERE community_id IN (SELECT id FROM communities WHERE group_id = ?1)",
        "DELETE FROM saga_episodes WHERE saga_id IN (SELECT id FROM sagas WHERE group_id = ?1)",
        "DELETE FROM edges WHERE group_id = ?1",
        "DELETE FROM embeddings WHERE group_id = ?1",
        "DELETE FROM merge_log WHERE group_id = ?1",
        "DELETE FROM audit_log WHERE group_id = ?1",
        "DELETE FROM communities WHERE group_id = ?1",
        "DELETE FROM sagas WHERE group_id = ?1",
        "DELETE FROM workspaces WHERE group_id = ?1",
        "DELETE FROM episodes WHERE group_id = ?1",
        "DELETE FROM entities WHERE group_id = ?1",
        "DELETE FROM group_shares WHERE group_id = ?1",
        "DELETE FROM groups WHERE id = ?1",
    ];
    for statement in statements {
        sqlx::query(statement)
            .bind(group_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sql)?;
    }
    Ok(())
}

/// `None` when the group does not exist. `Some(None)` when it has no owner.
pub async fn group_owner(pool: &GraphPool, id: &str) -> Result<Option<Option<String>>, StorageError> {
    let row: Option<(Option<String>,)> = sqlx::query_as("SELECT owner_user_id FROM groups WHERE id = ?1")
        .bind(id)
        .fetch_optional(pool.sqlite())
        .await
        .map_err(map_sql)?;
    Ok(row.map(|(owner,)| owner))
}

pub async fn find_account_by_email(pool: &GraphPool, email: &str) -> Result<Option<Account>, StorageError> {
    let email_normalized = normalize_email(email)?;
    let row: Option<(String, String, String, i64)> = sqlx::query_as(
        "SELECT id, name, email, is_admin FROM users WHERE email_normalized = ?1 AND disabled_at IS NULL",
    )
    .bind(email_normalized)
    .fetch_optional(pool.sqlite())
    .await
    .map_err(map_sql)?;
    Ok(row.map(|(id, name, email, is_admin)| Account {
        id,
        name,
        email,
        is_admin: is_admin == 1,
    }))
}

pub async fn group_shared_with(pool: &GraphPool, group_id: &str, user_id: &str) -> Result<bool, StorageError> {
    let found: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM group_shares WHERE group_id = ?1 AND user_id = ?2",
    )
    .bind(group_id)
    .bind(user_id)
    .fetch_optional(pool.sqlite())
    .await
    .map_err(map_sql)?;
    Ok(found.is_some())
}

/// The owner grants one other account access to this group only.
pub async fn share_group(
    pool: &GraphPool,
    owner_id: &str,
    group_id: &str,
    email: &str,
    at: &str,
) -> Result<String, StorageError> {
    let owner = group_owner(pool, group_id).await?;
    if owner.as_ref().and_then(|value| value.as_deref()) != Some(owner_id) {
        return Err(StorageError::Constraint("only the group owner can share it".into()));
    }
    let Some(account) = find_account_by_email(pool, email).await? else {
        return Err(StorageError::NotFound);
    };
    if account.id == owner_id {
        return Err(StorageError::Constraint("a group is already visible to its owner".into()));
    }
    sqlx::query(
        "INSERT INTO group_shares (group_id, user_id, created_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(group_id, user_id) DO NOTHING",
    )
    .bind(group_id)
    .bind(&account.id)
    .bind(at)
    .execute(pool.sqlite())
    .await
    .map_err(map_sql)?;
    Ok(account.id)
}

pub async fn unshare_group(pool: &GraphPool, owner_id: &str, group_id: &str, email: &str) -> Result<(), StorageError> {
    let owner = group_owner(pool, group_id).await?;
    if owner.as_ref().and_then(|value| value.as_deref()) != Some(owner_id) {
        return Err(StorageError::Constraint("only the group owner can remove a share".into()));
    }
    let Some(account) = find_account_by_email(pool, email).await? else {
        return Err(StorageError::NotFound);
    };
    sqlx::query("DELETE FROM group_shares WHERE group_id = ?1 AND user_id = ?2")
        .bind(group_id)
        .bind(&account.id)
        .execute(pool.sqlite())
        .await
        .map_err(map_sql)?;
    Ok(())
}

pub fn normalize_email(email: &str) -> Result<String, StorageError> {
    let email = email.trim().to_ascii_lowercase();
    let Some(at) = email.find('@') else {
        return Err(StorageError::Constraint("email needs an @".into()));
    };
    if at == 0 || at != email.rfind('@').unwrap_or(at) || at + 1 >= email.len() || email.contains(' ') || email.len() > 200
    {
        return Err(StorageError::Constraint("email is not valid".into()));
    }
    Ok(email)
}

/// Remove every group that this account does not own from a snapshot file.
pub async fn strip_snapshot(path: &Path, user_id: &str, include_unowned: bool) -> Result<(), StorageError> {
    let pool = GraphPool::connect(path).await?;
    let mut conn = pool.sqlite().acquire().await.map_err(map_sql)?;
    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&mut *conn)
        .await
        .map_err(map_sql)?;
    let mut tx = conn.begin().await.map_err(map_sql)?;
    sqlx::query("CREATE TEMP TABLE keep_groups (id TEXT PRIMARY KEY)")
        .execute(&mut *tx)
        .await
        .map_err(map_sql)?;
    sqlx::query(
        "INSERT INTO keep_groups
         SELECT id FROM groups
         WHERE owner_user_id = ?1 OR (?2 = 1 AND owner_user_id IS NULL)",
    )
    .bind(user_id)
    .bind(i64::from(include_unowned))
    .execute(&mut *tx)
    .await
    .map_err(map_sql)?;
    let statements = [
        "DELETE FROM entity_aliases WHERE entity_id IN (SELECT id FROM entities WHERE group_id NOT IN (SELECT id FROM keep_groups))",
        "DELETE FROM community_members WHERE community_id IN (SELECT id FROM communities WHERE group_id NOT IN (SELECT id FROM keep_groups))",
        "DELETE FROM saga_episodes WHERE saga_id IN (SELECT id FROM sagas WHERE group_id NOT IN (SELECT id FROM keep_groups))",
        "DELETE FROM edges WHERE group_id NOT IN (SELECT id FROM keep_groups)",
        "DELETE FROM embeddings WHERE group_id NOT IN (SELECT id FROM keep_groups)",
        "DELETE FROM merge_log WHERE group_id NOT IN (SELECT id FROM keep_groups)",
        "DELETE FROM audit_log WHERE group_id NOT IN (SELECT id FROM keep_groups)",
        "DELETE FROM communities WHERE group_id NOT IN (SELECT id FROM keep_groups)",
        "DELETE FROM sagas WHERE group_id NOT IN (SELECT id FROM keep_groups)",
        "DELETE FROM workspaces WHERE group_id NOT IN (SELECT id FROM keep_groups)",
        "DELETE FROM episodes WHERE group_id NOT IN (SELECT id FROM keep_groups)",
        "DELETE FROM entities WHERE group_id NOT IN (SELECT id FROM keep_groups)",
        "DELETE FROM group_shares WHERE group_id NOT IN (SELECT id FROM keep_groups)",
        "DELETE FROM groups WHERE id NOT IN (SELECT id FROM keep_groups)",
    ];
    for statement in statements {
        sqlx::query(statement)
            .execute(&mut *tx)
            .await
            .map_err(map_sql)?;
    }
    sqlx::query("DELETE FROM users WHERE id <> ?1")
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(map_sql)?;
    tx.commit().await.map_err(map_sql)?;
    pool.close().await;
    Ok(())
}
