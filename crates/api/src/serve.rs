use std::path::Path;

use tokio::net::TcpListener;

use crate::config::AppConfig;
use crate::routes::router;
use crate::state::AppState;
use crate::ApiError;

pub async fn serve_listener(
    config: AppConfig,
    db_path: &Path,
    listener: TcpListener,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), ApiError> {
    let pool = storage::GraphPool::connect(db_path).await?;
    storage::migrate(&pool).await?;
    let mut config = config;
    let token_file = db_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("token.blake3");
    if let Some(hex) = read_token_override(&token_file) {
        config.token_blake3_hex = hex;
    }
    let stamp = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".into());
    storage::bootstrap_admin(
        &pool,
        &config.admin_id,
        &config.admin_name,
        &config.admin_email,
        &config.token_blake3_hex,
        &stamp,
    )
    .await?;
    let parent = db_path.parent().unwrap_or_else(|| Path::new("."));
    let mut state = AppState::new(config, pool.clone());
    state.token_file = token_file;
    state.backup_dir = parent.join("backups");
    state.backup_file = parent.join("backup.json");
    *state
        .backup_settings
        .write()
        .unwrap_or_else(|err| err.into_inner()) = crate::backup::load_settings(&state.backup_file);
    let app = router(state.clone());
    tokio::spawn(crate::backup::backup_loop(state));
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
        .map_err(|err| ApiError::BadRequest(format!("server stopped: {err}")))?;
    pool.checkpoint_and_close().await?;
    Ok(())
}

fn read_token_override(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let hex = text.trim().to_ascii_lowercase();
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex)
    } else {
        None
    }
}
