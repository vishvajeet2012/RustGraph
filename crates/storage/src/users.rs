//! User accounts. The HTTP login still uses the single config token.
//! Signup will use this table later. Passwords are stored as Argon2id hashes.

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use graph_core::{normalize_name, StorageError};

use crate::{map_sql, GraphPool};

const MIN_PASSWORD_LEN: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserAccount {
    pub id: String,
    pub name: String,
    pub name_normalized: String,
    pub created_at: String,
    pub updated_at: String,
    pub disabled_at: Option<String>,
}

pub async fn create_user(
    pool: &GraphPool,
    id: &str,
    name: &str,
    password: &str,
    at: &str,
) -> Result<UserAccount, StorageError> {
    let id = id.trim();
    if id.is_empty() {
        return Err(StorageError::Constraint("user id is blank".into()));
    }
    if password.chars().count() < MIN_PASSWORD_LEN {
        return Err(StorageError::Constraint(
            "password must be at least 8 characters".into(),
        ));
    }
    let name_normalized = normalize_name(name).map_err(|err| StorageError::Constraint(err.to_string()))?;
    let password_hash = hash_password(password)?;
    let mut tx = pool.begin_write().await?;
    sqlx::query(
        "INSERT INTO users (id, name, name_normalized, password_hash, created_at, updated_at, disabled_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5, NULL)",
    )
    .bind(id)
    .bind(name.trim())
    .bind(&name_normalized)
    .bind(&password_hash)
    .bind(at)
    .execute(&mut *tx)
    .await
    .map_err(map_sql)?;
    tx.commit().await.map_err(map_sql)?;
    Ok(UserAccount {
        id: id.to_owned(),
        name: name.trim().to_owned(),
        name_normalized,
        created_at: at.to_owned(),
        updated_at: at.to_owned(),
        disabled_at: None,
    })
}

pub async fn find_user_by_name(pool: &GraphPool, name: &str) -> Result<Option<UserAccount>, StorageError> {
    let Ok(name_normalized) = normalize_name(name) else {
        return Ok(None);
    };
    let row: Option<(String, String, String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT id, name, name_normalized, created_at, updated_at, disabled_at
         FROM users WHERE name_normalized = ?1",
    )
    .bind(name_normalized)
    .fetch_optional(pool.sqlite())
    .await
    .map_err(map_sql)?;
    Ok(row.map(|(id, name, name_normalized, created_at, updated_at, disabled_at)| UserAccount {
        id,
        name,
        name_normalized,
        created_at,
        updated_at,
        disabled_at,
    }))
}

pub async fn verify_user(
    pool: &GraphPool,
    name: &str,
    password: &str,
) -> Result<Option<UserAccount>, StorageError> {
    let Ok(name_normalized) = normalize_name(name) else {
        return Ok(None);
    };
    let row: Option<(String, String, String, String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT id, name, name_normalized, password_hash, created_at, updated_at, disabled_at
         FROM users WHERE name_normalized = ?1",
    )
    .bind(name_normalized)
    .fetch_optional(pool.sqlite())
    .await
    .map_err(map_sql)?;
    let Some((id, name, name_normalized, password_hash, created_at, updated_at, disabled_at)) = row else {
        return Ok(None);
    };
    if disabled_at.is_some() || !password_matches(password, &password_hash)? {
        return Ok(None);
    }
    Ok(Some(UserAccount {
        id,
        name,
        name_normalized,
        created_at,
        updated_at,
        disabled_at,
    }))
}

fn hash_password(password: &str) -> Result<String, StorageError> {
    let mut raw = [0u8; 16];
    getrandom::getrandom(&mut raw).map_err(|err| StorageError::Unavailable(err.to_string()))?;
    let salt = SaltString::encode_b64(&raw).map_err(|err| StorageError::Unavailable(err.to_string()))?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|err| StorageError::Unavailable(err.to_string()))
}

fn password_matches(password: &str, encoded: &str) -> Result<bool, StorageError> {
    let parsed = PasswordHash::new(encoded).map_err(|err| StorageError::Unavailable(err.to_string()))?;
    Ok(Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok())
}
