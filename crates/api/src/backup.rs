use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::{Path as UrlPath, State};
use axum::http::{header, HeaderValue};
use axum::response::Response;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use crate::state::AppState;
use crate::ApiError;

const KEEP: usize = 7;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupSettings {
    pub enabled: bool,
    pub every: u32,
    pub unit: String,
    #[serde(default)]
    pub last_ok: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
}

impl Default for BackupSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            every: 1,
            unit: "days".into(),
            last_ok: None,
            last_error: None,
        }
    }
}

pub fn load_settings(path: &Path) -> BackupSettings {
    let Ok(text) = std::fs::read_to_string(path) else {
        return BackupSettings::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

pub fn interval(settings: &BackupSettings) -> Result<Duration, ApiError> {
    let secs: u64 = match settings.unit.as_str() {
        "hours" if (1..=168).contains(&settings.every) => u64::from(settings.every) * 3600,
        "days" if (1..=30).contains(&settings.every) => u64::from(settings.every) * 86400,
        _ => {
            return Err(ApiError::BadRequest(
                "every must be 1-168 hours or 1-30 days".into(),
            ))
        }
    };
    Ok(Duration::from_secs(secs))
}

pub async fn backup_loop(state: AppState) {
    if state.backup_dir.as_os_str().is_empty() {
        return;
    }
    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(60)) => {}
            _ = state.backup_notify.notified() => {}
        }
        let Ok(accounts) = storage::list_accounts(&state.pool).await else {
            continue;
        };
        for account in accounts {
            let settings = load_user(&state, &account.id);
            if !settings.enabled {
                continue;
            }
            if !backup_due(&settings) {
                continue;
            }
            if let Err(err) = run_backup(&state, &account.id, account.is_admin).await {
                remember(&state, &account.id, None, Some(err.to_string()));
            }
        }
    }
}

fn backup_due(settings: &BackupSettings) -> bool {
    let Some(last) = settings.last_ok.as_deref() else {
        return true;
    };
    let Ok(stamp) = time::OffsetDateTime::parse(last, &time::format_description::well_known::Rfc3339) else {
        return true;
    };
    let wait = interval(settings).unwrap_or(Duration::from_secs(86400));
    (time::OffsetDateTime::now_utc() - stamp).whole_seconds() >= wait.as_secs() as i64
}

pub async fn get_backup(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let who = crate::auth::principal()?;
    let settings = load_user(&state, &who.id);
    Ok(Json(json!({
        "enabled": settings.enabled,
        "every": settings.every,
        "unit": settings.unit,
        "last_ok": settings.last_ok,
        "last_error": settings.last_error,
        "files": list_files(&state.backup_dir, &who.id),
    })))
}

#[derive(Debug, Deserialize)]
pub struct BackupBody {
    pub enabled: bool,
    pub every: u32,
    pub unit: String,
}

pub async fn set_backup(
    State(state): State<AppState>,
    Json(body): Json<BackupBody>,
) -> Result<Json<Value>, ApiError> {
    let who = crate::auth::principal()?;
    let mut settings = load_user(&state, &who.id);
    settings.enabled = body.enabled;
    settings.every = body.every;
    settings.unit = body.unit;
    interval(&settings)?;
    save_user(&state, &who.id, &settings)?;
    state.backup_notify.notify_waiters();
    Ok(Json(json!({ "ok": true })))
}

pub async fn run_backup_now(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let who = crate::auth::principal()?;
    let name = run_backup(&state, &who.id, who.is_admin || who.legacy).await?;
    Ok(Json(json!({ "name": name })))
}

#[derive(Debug, Deserialize)]
pub struct RestoreBody {
    pub name: String,
}

pub async fn restore_named(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(body): Json<RestoreBody>,
) -> Result<Json<Value>, ApiError> {
    confirm_restore(&headers)?;
    let who = crate::auth::principal()?;
    if !valid_name(&body.name, &who.id) {
        return Err(ApiError::BadRequest("unknown backup name".into()));
    }
    let path = state.backup_dir.join(&body.name);
    if !path.is_file() {
        return Err(ApiError::NotFound);
    }
    restore_file(&state, &path).await?;
    Ok(Json(json!({ "ok": true, "name": body.name })))
}

pub async fn restore_upload(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<Json<Value>, ApiError> {
    confirm_restore(&headers)?;
    if body.len() < 100 || body.len() > 32 * 1024 * 1024 || !body.starts_with(b"SQLite format 3\0") {
        return Err(ApiError::BadRequest("upload must be a SQLite vault file under 32 MB".into()));
    }
    std::fs::create_dir_all(&state.backup_dir)
        .map_err(|err| ApiError::BadRequest(format!("backup dir failed: {err}")))?;
    let path = state.backup_dir.join("restore-upload.sqlite");
    {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&path)
            .map_err(|err| ApiError::BadRequest(format!("upload save failed: {err}")))?;
        file.write_all(&body)
            .map_err(|err| ApiError::BadRequest(format!("upload save failed: {err}")))?;
    }
    restore_file(&state, &path).await?;
    Ok(Json(json!({ "ok": true })))
}

fn confirm_restore(headers: &axum::http::HeaderMap) -> Result<(), ApiError> {
    match headers.get("x-confirm-restore").and_then(|value| value.to_str().ok()) {
        Some("true") => Ok(()),
        _ => Err(ApiError::BadRequest(
            "send header X-Confirm-Restore: true".into(),
        )),
    }
}

async fn restore_file(state: &AppState, path: &std::path::Path) -> Result<(), ApiError> {
    let who = crate::auth::principal()?;
    let _guard = state.backup_lock.lock().await;
    let safety_name = stamp_name(&who.id);
    let safety = state.backup_dir.join(&safety_name);
    write_user_snapshot(state, &safety, &who.id, who.is_admin || who.legacy).await?;
    storage::restore_from_file(&state.pool, path, &who.id)
        .await
        .map_err(ApiError::from)?;
    remember(state, &who.id, Some(safety_name), None);
    Ok(())
}

pub async fn download_backup(
    State(state): State<AppState>,
    UrlPath(name): UrlPath<String>,
) -> Result<Response, ApiError> {
    let who = crate::auth::principal()?;
    if !valid_name(&name, &who.id) {
        return Err(ApiError::NotFound);
    }
    let path = state.backup_dir.join(&name);
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|_| ApiError::NotFound)?;
    let disposition = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")).unwrap();
    Ok(Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_DISPOSITION, disposition)
        .body(Body::from(bytes))
        .unwrap())
}

async fn run_backup(state: &AppState, user_id: &str, include_unowned: bool) -> Result<String, ApiError> {
    if state.backup_dir.as_os_str().is_empty() {
        return Err(ApiError::BadRequest("backup folder is not set".into()));
    }
    let _guard = state.backup_lock.lock().await;
    std::fs::create_dir_all(&state.backup_dir)
        .map_err(|err| ApiError::BadRequest(format!("backup dir failed: {err}")))?;
    let name = stamp_name(user_id);
    let dest = state.backup_dir.join(&name);
    write_user_snapshot(state, &dest, user_id, include_unowned).await?;
    prune(&state.backup_dir, user_id);
    remember(state, user_id, Some(name.clone()), None);
    Ok(name)
}

async fn write_user_snapshot(
    state: &AppState,
    dest: &Path,
    user_id: &str,
    include_unowned: bool,
) -> Result<(), ApiError> {
    if dest.exists() {
        let _ = std::fs::remove_file(dest);
    }
    storage::vacuum_into(&state.pool, dest)
        .await
        .map_err(ApiError::from)?;
    if let Err(err) = storage::strip_snapshot(dest, user_id, include_unowned).await {
        let _ = std::fs::remove_file(dest);
        return Err(ApiError::from(err));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dest, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn remember(state: &AppState, user_id: &str, ok: Option<String>, err: Option<String>) {
    let mut settings = load_user(state, user_id);
    if ok.is_some() {
        settings.last_ok = ok;
        settings.last_error = None;
    }
    if err.is_some() {
        settings.last_error = err;
    }
    let _ = save_user(state, user_id, &settings);
}

fn user_settings_path(state: &AppState, user_id: &str) -> std::path::PathBuf {
    let dir = state.backup_file.parent().unwrap_or_else(|| Path::new("."));
    dir.join(format!("backup-{user_id}.json"))
}

fn load_user(state: &AppState, user_id: &str) -> BackupSettings {
    let path = user_settings_path(state, user_id);
    if path.is_file() {
        return load_settings(&path);
    }
    if user_id == state.config.admin_id.as_str() {
        return load_settings(&state.backup_file);
    }
    BackupSettings::default()
}

fn save_user(state: &AppState, user_id: &str, settings: &BackupSettings) -> Result<(), ApiError> {
    write_json(&user_settings_path(state, user_id), settings)
}

fn write_json(path: &Path, settings: &BackupSettings) -> Result<(), ApiError> {
    if path.as_os_str().is_empty() {
        return Err(ApiError::BadRequest("backup settings path is not set".into()));
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|err| ApiError::BadRequest(format!("backup settings dir failed: {err}")))?;
        }
    }
    let text = serde_json::to_string(settings)
        .map_err(|err| ApiError::BadRequest(format!("backup settings encode failed: {err}")))?;
    let tmp = path.with_extension("json.tmp");
    {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp)
            .map_err(|err| ApiError::BadRequest(format!("backup settings write failed: {err}")))?;
        file.write_all(text.as_bytes())
            .map_err(|err| ApiError::BadRequest(format!("backup settings write failed: {err}")))?;
    }
    std::fs::rename(&tmp, path)
        .map_err(|err| ApiError::BadRequest(format!("backup settings save failed: {err}")))?;
    Ok(())
}

fn list_files(dir: &Path, user_id: &str) -> Vec<Value> {
    let mut rows = Vec::new();
    let Ok(read) = std::fs::read_dir(dir) else {
        return rows;
    };
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !valid_name(&name, user_id) {
            continue;
        }
        let bytes = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
        rows.push(json!({ "name": name, "bytes": bytes }));
    }
    rows.sort_by(|a, b| b["name"].as_str().cmp(&a["name"].as_str()));
    rows
}

fn prune(dir: &Path, user_id: &str) {
    let mut names: Vec<String> = list_files(dir, user_id)
        .into_iter()
        .filter_map(|row| row["name"].as_str().map(str::to_string))
        .collect();
    names.sort();
    names.reverse();
    for name in names.into_iter().skip(KEEP) {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

fn valid_name(name: &str, user_id: &str) -> bool {
    let prefix = format!("vault-{user_id}-");
    let tail = "YYYY-MM-DDTHHMMZ.sqlite";
    name.starts_with(&prefix)
        && name.len() == prefix.len() + tail.len()
        && name.ends_with("Z.sqlite")
        && !name.contains("..")
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | 'T' | '_' | '.'))
}

fn stamp_name(user_id: &str) -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let days = secs.div_euclid(86400);
    let tod = secs.rem_euclid(86400);
    let (year, month, day) = civil_from_days(days);
    let hour = tod / 3600;
    let minute = (tod % 3600) / 60;
    format!("vault-{user_id}-{year:04}-{month:02}-{day:02}T{hour:02}{minute:02}Z.sqlite")
}

fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    (year as i32, month as u32, day as u32)
}
