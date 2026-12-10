//! SQLite pool, pragmas, and migrations.

mod batch;
mod delete;
mod context;
mod hygiene;
mod vectors;
mod jobs;
mod accounts;
mod users;
mod episodes;
mod graph;
mod pool;
mod resolver;
mod secrets;
mod suggest;
mod transfer;

pub use context::{
    changes_since, entity_view, fact_history, facts_at, facts_known_at, fts_query, project_context, project_context_known, search_all,
    supersede_edge, ChangeFeed, ContextNode, EntityView, EpisodeView, FactView, ProjectContext,
    SearchItem, SupersedeRequest, SupersedeResult, CONTEXT_NODE_CAP, RELATION_HAS_FEATURE,
    RELATION_HAS_MODULE,
};
pub use batch::{
    apply_batch, current_edges_of, current_status_edge, folder_key, item_group, link_folder, list_folders,
    open_links_to, possible_duplicates, projects_in_group, resolve_folder, BatchOp, DuplicateRef, OpResult, MAX_BATCH_OPS,
};
pub use delete::{delete_item, DeleteResult};
pub use secrets::{allow_secrets, find_secret, refuse_secret};
pub use suggest::{suggest, FactCandidate, ItemCandidate, KnownMention, NewCandidate, Suggestions};
pub use hygiene::{
    cleanup_report, list_groups, list_groups_for, move_to_group, CleanupReport, FactRef, GroupInfo, MoveResult, NamedRef,
};
pub use vectors::{
    describe_items, embedding_stats, embedding_texts, normalize, pending_embeddings, text_hash,
    upsert_embeddings, vector_search, EmbeddingInput, EmbeddingStats, PendingItem,
};
pub use episodes::SqliteEpisodes;
pub use graph::{SqliteEdges, SqliteEntities, SqliteSearch};
pub use pool::GraphPool;
pub use resolver::SqliteResolver;
pub use jobs::index_episode;
pub use accounts::{
    bootstrap_admin, claim_group, create_account, delete_account, find_account_by_email, find_account_by_token,
    group_owner, group_shared_with, list_accounts, normalize_email, set_token_hash, share_group, strip_snapshot,
    unshare_group, user_count, Account, GROUP_OWNER,
};
pub use users::{create_user, find_user_by_name, verify_user, UserAccount};
pub use transfer::{
    export_jsonl, graph_page, import_jsonl, neighbor_ids, paginate_ids, restore_from_file,
    soft_delete_group, vacuum_into,
    NEIGHBORHOOD_PAGE_SIZE,
};

use graph_core::StorageError;
use sqlx::sqlite::SqlitePool;

pub async fn ensure_group(pool: &GraphPool, id: &str, created_at: &str) -> Result<(), StorageError> {
    let mut tx = pool.begin_write().await?;
    sqlx::query(
        "INSERT INTO groups (id, name, created_at) VALUES (?1, ?1, ?2)
         ON CONFLICT(id) DO NOTHING",
    )
    .bind(id)
    .bind(created_at)
    .execute(&mut *tx)
    .await
    .map_err(map_sql)?;
    claim_group(&mut *tx, id).await?;
    tx.commit().await.map_err(map_sql)?;
    Ok(())
}

pub async fn insert_group(pool: &GraphPool, id: &str, name: &str) -> Result<(), StorageError> {
    let mut tx = pool.begin_write().await?;
    sqlx::query("INSERT INTO groups (id, name, created_at) VALUES (?1, ?2, '2020-01-01T00:00:00Z')")
        .bind(id)
        .bind(name)
        .execute(&mut *tx)
        .await
        .map_err(map_sql)?;
    tx.commit().await.map_err(map_sql)?;
    Ok(())
}

pub async fn migrate(pool: &GraphPool) -> Result<(), StorageError> {
    sqlx::migrate!("../../migrations")
        .run(pool.sqlite())
        .await
        .map_err(|err| StorageError::Unavailable(err.to_string()))
}

pub fn map_sql(err: sqlx::Error) -> StorageError {
    match &err {
        sqlx::Error::Database(db) => {
            let message = db.message().to_owned();
            let busy = db.code().as_deref() == Some("5")
                || message.contains("database is locked")
                || message.contains("SQLITE_BUSY");
            if busy {
                StorageError::Busy
            } else {
                StorageError::Constraint(message)
            }
        }
        _ => StorageError::Unavailable(err.to_string()),
    }
}

pub async fn pragma_text(pool: &SqlitePool, pragma: &'static str) -> Result<String, StorageError> {
    let sql = format!("PRAGMA {pragma}");
    sqlx::query_scalar(&sql)
        .fetch_one(pool)
        .await
        .map_err(map_sql)
}

pub async fn pragma_i64(pool: &SqlitePool, pragma: &'static str) -> Result<i64, StorageError> {
    let sql = format!("PRAGMA {pragma}");
    sqlx::query_scalar(&sql)
        .fetch_one(pool)
        .await
        .map_err(map_sql)
}
