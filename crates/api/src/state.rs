use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, RwLock};

use tokio::sync::{Mutex, Notify};

use storage::{
    GraphPool, SqliteEdges, SqliteEntities, SqliteEpisodes, SqliteResolver, SqliteSearch,
};

use crate::config::AppConfig;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<AppConfig>,
    /// Live vault-token hash. Updated when the token is changed from /ui.
    pub token_hex: Arc<RwLock<String>>,
    /// Blake3 hex file next to the database. Wins over config.toml after a change.
    pub token_file: PathBuf,
    pub backup_dir: PathBuf,
    pub backup_file: PathBuf,
    pub backup_settings: Arc<RwLock<crate::backup::BackupSettings>>,
    pub backup_notify: Arc<Notify>,
    pub backup_lock: Arc<Mutex<()>>,
    pub pool: GraphPool,
    pub episodes: Arc<SqliteEpisodes>,
    pub entities: Arc<SqliteEntities>,
    pub edges: Arc<SqliteEdges>,
    pub search: Arc<SqliteSearch>,
    pub resolver: Arc<SqliteResolver>,
    pub extraction_failures: Arc<AtomicU64>,
    pub outbound_calls: Arc<AtomicU64>,
}

impl AppState {
    pub fn new(config: AppConfig, pool: GraphPool) -> Self {
        Self {
            episodes: Arc::new(SqliteEpisodes::new(pool.clone())),
            entities: Arc::new(SqliteEntities::new(pool.clone())),
            edges: Arc::new(SqliteEdges::new(pool.clone())),
            search: Arc::new(SqliteSearch::new(pool.clone())),
            resolver: Arc::new(SqliteResolver::new(pool.clone())),
            token_hex: Arc::new(RwLock::new(config.token_blake3_hex.clone())),
            token_file: PathBuf::new(),
            backup_dir: PathBuf::new(),
            backup_file: PathBuf::new(),
            backup_settings: Arc::new(RwLock::new(crate::backup::BackupSettings::default())),
            backup_notify: Arc::new(Notify::new()),
            backup_lock: Arc::new(Mutex::new(())),
            config: Arc::new(config),
            pool,
            extraction_failures: Arc::new(AtomicU64::new(0)),
            outbound_calls: Arc::new(AtomicU64::new(0)),
        }
    }
}
