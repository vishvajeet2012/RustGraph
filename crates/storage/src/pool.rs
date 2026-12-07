use std::path::Path;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use graph_core::StorageError;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions};
use sqlx::ConnectOptions;

use crate::map_sql;

const MAX_CONNECTIONS: u32 = 2;

#[derive(Clone)]
pub struct GraphPool {
    pool: SqlitePool,
    /// Set when a write failed: the next connection given back to the pool is
    /// closed instead of kept. A failed write (a disk I/O error, say) can leave
    /// its connection inside a transaction that never rolled back; kept, it
    /// refused every later write with "begin_with at non-zero transaction depth"
    /// until the service was restarted.
    discard_next: Arc<AtomicBool>,
}

impl GraphPool {
    pub async fn connect(path: &Path) -> Result<Self, StorageError> {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true);
        Self::open(options).await
    }

    pub async fn connect_memory() -> Result<Self, StorageError> {
        let options = SqliteConnectOptions::from_str("sqlite::memory:")
            .map_err(|err| StorageError::Unavailable(err.to_string()))?;
        Self::open(options).await
    }

    pub fn max_connections(&self) -> u32 {
        MAX_CONNECTIONS
    }

    pub fn sqlite(&self) -> &SqlitePool {
        &self.pool
    }

    pub async fn begin_write(&self) -> Result<sqlx::Transaction<'static, sqlx::Sqlite>, StorageError> {
        self.pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(map_sql)
    }

    /// Close the next connection released to the pool instead of reusing it.
    /// Call before rolling back a failed write. Closing a healthy connection by
    /// mistake costs one reconnect; keeping a broken one stops every write.
    pub fn discard_next_release(&self) {
        self.discard_next.store(true, Ordering::SeqCst);
    }

    pub fn pool_size(&self) -> u32 {
        self.pool.size()
    }

    pub async fn checkpoint_and_close(&self) -> Result<(), StorageError> {
        sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        self.pool.close().await;
        Ok(())
    }

    pub async fn close(&self) {
        self.pool.close().await;
    }

    async fn open(options: SqliteConnectOptions) -> Result<Self, StorageError> {
        let discard_next = Arc::new(AtomicBool::new(false));
        let discard = discard_next.clone();
        let pool = SqlitePoolOptions::new()
            .max_connections(MAX_CONNECTIONS)
            .min_connections(1)
            .acquire_timeout(Duration::from_secs(5))
            .after_connect(|conn, _meta| {
                Box::pin(async move {
                    apply_pragmas(&mut *conn).await?;
                    Ok(())
                })
            })
            .after_release(move |_conn, _meta| {
                let keep = !discard.swap(false, Ordering::SeqCst);
                Box::pin(async move { Ok(keep) })
            })
            .connect_with(options.disable_statement_logging())
            .await
            .map_err(map_sql)?;
        Ok(Self { pool, discard_next })
    }
}

async fn apply_pragmas(conn: &mut sqlx::sqlite::SqliteConnection) -> Result<(), sqlx::Error> {
    for statement in [
        "PRAGMA journal_mode=WAL",
        "PRAGMA synchronous=NORMAL",
        "PRAGMA busy_timeout=5000",
        "PRAGMA cache_size=-16384",
        "PRAGMA mmap_size=67108864",
        "PRAGMA temp_store=MEMORY",
        "PRAGMA journal_size_limit=33554432",
        "PRAGMA wal_autocheckpoint=1000",
        "PRAGMA foreign_keys=ON",
    ] {
        sqlx::query(statement).execute(&mut *conn).await?;
    }
    Ok(())
}
