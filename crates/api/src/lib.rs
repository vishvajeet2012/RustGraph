//! REST surface for memory-vault mode. This crate does not construct an LLM client.

mod auth;
mod backup;
mod config;
mod extra;
mod mcp;
mod metrics;
mod routes;
mod ui;
mod serve;
mod state;

pub use config::{load_config_file, load_config_str, AppConfig};
pub use routes::router;
pub use serve::serve_listener;
pub use state::AppState;

use graph_core::StorageError;

#[derive(Debug)]
pub enum ApiError {
    Unauthorized,
    Forbidden,
    NotFound,
    BadRequest(String),
    Conflict(String),
    Storage(StorageError),
}

impl ApiError {
    pub fn status_line(&self) -> &'static str {
        match self {
            Self::Unauthorized => "unauthorized",
            Self::Forbidden => "forbidden",
            Self::NotFound => "not found",
            Self::BadRequest(_) => "bad request",
            Self::Conflict(_) => "conflict",
            Self::Storage(_) => "storage",
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadRequest(message) | Self::Conflict(message) => write!(f, "{message}"),
            Self::Storage(err) => write!(f, "{err}"),
            other => write!(f, "{}", other.status_line()),
        }
    }
}

impl From<StorageError> for ApiError {
    fn from(err: StorageError) -> Self {
        match err {
            StorageError::NotFound => Self::NotFound,
            StorageError::Constraint(message) => Self::BadRequest(message),
            StorageError::Conflict(message) => Self::Conflict(message),
            other => Self::Storage(other),
        }
    }
}
