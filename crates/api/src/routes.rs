use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{from_fn_with_state, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use graph_core::{
    EdgeId, EdgeRepository, EntityId, EntityRepository, EpisodeId, EpisodeInsert, EpisodeRepository,
    GroupId, NewEdge, NewEntity, RetrievalEngine, SearchQuery, Timestamp,
};
use ingestion::{ingest_episode, IngestRequest};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::auth::{allow_group, check_bearer, principal, Principal, PRINCIPAL};
use crate::metrics::render_metrics;
use crate::state::AppState;
use crate::ApiError;

pub fn router(state: AppState) -> Router {
    let limit = state.config.body_limit_bytes;
    let open = Router::new()
        .route("/v1/health", get(health))
        .route("/v1/metrics", get(metrics))
        .route("/ui", get(crate::ui::ui_index))
        // No OAuth here: answer discovery probes with 404 so MCP clients keep using the bearer header.
        .route("/.well-known/{*path}", get(|| async { StatusCode::NOT_FOUND }))
        .route("/v1/login", post(login));
    let protected = Router::new()
        .route("/v1/episodes", post(create_episode))
        .route(
            "/v1/episodes/{id}",
            get(get_episode).delete(delete_episode),
        )
        .route("/v1/entities", post(create_entity))
        .route("/v1/edges", post(create_edge))
        .route("/v1/search", get(search))
        .route("/v1/entities/{id}/timeline", get(timeline))
        .route("/v1/entities/{id}/merge", post(crate::extra::merge_entity))
        .route("/v1/merges/{id}/undo", post(crate::extra::undo_merge))
        .route("/v1/reviews", get(crate::extra::reviews))
        .route("/v1/entities/{id}/neighborhood", get(crate::extra::neighborhood))
        .route("/v1/graph", get(crate::extra::graph))
        .route("/v1/groups", get(crate::extra::groups))
        .route("/v1/export", get(crate::extra::export_group))
        .route("/v1/import", post(crate::extra::import_group))
        .route("/v1/groups/{id}", axum::routing::delete(crate::extra::delete_group))
        .route("/mcp", post(crate::mcp::mcp))
        .route("/v1/auth/token", post(rotate_token))
        .route("/v1/me", get(me))
        .route("/v1/users", get(list_users).post(create_user_route))
        .route("/v1/users/{id}", axum::routing::delete(delete_user_route))
        .route(
            "/v1/backup",
            get(crate::backup::get_backup).post(crate::backup::set_backup),
        )
        .route("/v1/backup/run", post(crate::backup::run_backup_now))
        .route("/v1/backup/restore", post(crate::backup::restore_named))
        .route(
            "/v1/backup/files/{name}",
            get(crate::backup::download_backup),
        )
        .layer(from_fn_with_state(state.clone(), require_bearer));
    let restore_upload = Router::new()
        .route("/v1/backup/restore-upload", post(crate::backup::restore_upload))
        .layer(DefaultBodyLimit::max(32 * 1024 * 1024))
        .layer(from_fn_with_state(state.clone(), require_bearer));
    open.merge(protected)
        .layer(DefaultBodyLimit::max(limit))
        .merge(restore_upload)
        .with_state(state)
}

async fn require_bearer(
    State(state): State<AppState>,
    headers: HeaderMap,
    request: axum::extract::Request,
    next: Next,
) -> Result<Response, ApiError> {
    let header = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    let expected = state
        .token_hex
        .read()
        .unwrap_or_else(|err| err.into_inner())
        .clone();
    let token = bearer_token(header)?;
    let hex = blake3::hash(token.as_bytes()).to_hex().to_string();
    let account = storage::find_account_by_token(&state.pool, &hex).await?;
    let principal = if let Some(account) = account {
        Principal {
            id: account.id,
            is_admin: account.is_admin,
            legacy: false,
        }
    } else if storage::user_count(&state.pool).await? == 0 && check_bearer(header, &expected).is_ok() {
        Principal {
            id: "legacy".into(),
            is_admin: true,
            legacy: true,
        }
    } else {
        return Err(ApiError::Unauthorized);
    };
    let owner = if principal.legacy { String::new() } else { principal.id.clone() };
    Ok(storage::GROUP_OWNER.scope(owner, PRINCIPAL.scope(principal, next.run(request))).await)
}

fn bearer_token(header: Option<&str>) -> Result<&str, ApiError> {
    let Some(header) = header else {
        return Err(ApiError::Unauthorized);
    };
    let Some(token) = header.strip_prefix("Bearer ") else {
        return Err(ApiError::Unauthorized);
    };
    if token.is_empty() || token.chars().any(char::is_whitespace) {
        return Err(ApiError::Unauthorized);
    }
    Ok(token)
}

#[derive(Debug, Deserialize)]
struct RotateTokenBody {
    new_token: String,
}

async fn rotate_token(
    State(state): State<AppState>,
    Json(body): Json<RotateTokenBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let new_token = body.new_token;
    if new_token.len() < 8
        || new_token.len() > 200
        || new_token.chars().any(char::is_whitespace)
    {
        return Err(ApiError::BadRequest(
            "token must be 8 to 200 characters with no spaces".into(),
        ));
    }
    let who_first = principal()?;
    if (who_first.legacy || who_first.is_admin) && state.token_file.as_os_str().is_empty() {
        return Err(ApiError::BadRequest(
            "this server has no token file path".into(),
        ));
    }
    let hex = blake3::hash(new_token.as_bytes()).to_hex().to_string();
    let who = principal()?;
    if !who.legacy {
        let at = time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_else(|_| "1970-01-01T00:00:00Z".into());
        storage::set_token_hash(&state.pool, &who.id, &hex, &at).await?;
    }
    if who.legacy || who.is_admin {
        if !state.token_file.as_os_str().is_empty() {
            write_token_file(&state.token_file, &hex)?;
        }
        *state
            .token_hex
            .write()
            .unwrap_or_else(|err| err.into_inner()) = hex;
    }
    Ok(Json(json!({ "ok": true })))
}

async fn me(State(state): State<AppState>) -> Result<Json<serde_json::Value>, ApiError> {
    let who = principal()?;
    let account = if who.legacy {
        None
    } else {
        storage::list_accounts(&state.pool).await?.into_iter().find(|row| row.id == who.id)
    };
    Ok(Json(json!({
        "id": who.id,
        "is_admin": who.is_admin,
        "legacy": who.legacy,
        "name": account.as_ref().map(|row| row.name.clone()),
        "email": account.as_ref().map(|row| row.email.clone()),
    })))
}

#[derive(Debug, Deserialize)]
struct LoginBody {
    email: String,
    password: String,
}

type FailureMap = std::sync::Mutex<std::collections::HashMap<String, (u32, std::time::Instant)>>;

/// Failed logins per email. After LOGIN_LIMIT failures in LOGIN_WINDOW the email is
/// locked until the window has passed since its first failure.
static LOGIN_FAILURES: std::sync::OnceLock<FailureMap> = std::sync::OnceLock::new();
const LOGIN_LIMIT: u32 = 5;
const LOGIN_WINDOW: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// Dashboard login: the account's email and password (the password is its token).
/// Answers who it is; the dashboard then sends the password as the bearer token.
async fn login(
    State(state): State<AppState>,
    Json(body): Json<LoginBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let email = storage::normalize_email(&body.email).map_err(|_| ApiError::Unauthorized)?;
    let failures = LOGIN_FAILURES.get_or_init(Default::default);
    {
        let mut map = failures.lock().unwrap_or_else(|err| err.into_inner());
        if let Some((count, first)) = map.get(&email).copied() {
            if first.elapsed() >= LOGIN_WINDOW {
                map.remove(&email);
            } else if count >= LOGIN_LIMIT {
                return Err(ApiError::BadRequest(
                    "too many wrong passwords for this email; wait 15 minutes".into(),
                ));
            }
        }
    }
    let hex = blake3::hash(body.password.trim().as_bytes()).to_hex().to_string();
    let account = storage::find_account_by_token(&state.pool, &hex).await?;
    match account {
        Some(account) if account.email == email => {
            failures.lock().unwrap_or_else(|err| err.into_inner()).remove(&email);
            Ok(Json(json!({
                "id": account.id,
                "name": account.name,
                "email": account.email,
                "is_admin": account.is_admin,
            })))
        }
        _ => {
            let mut map = failures.lock().unwrap_or_else(|err| err.into_inner());
            let entry = map.entry(email).or_insert((0, std::time::Instant::now()));
            entry.0 += 1;
            Err(ApiError::Unauthorized)
        }
    }
}

fn require_admin() -> Result<Principal, ApiError> {
    let who = principal()?;
    if who.legacy || who.is_admin {
        Ok(who)
    } else {
        Err(ApiError::Forbidden)
    }
}

#[derive(Debug, Deserialize)]
struct CreateUserBody {
    name: String,
    email: String,
    password: String,
}

async fn list_users(State(state): State<AppState>) -> Result<Json<serde_json::Value>, ApiError> {
    require_admin()?;
    let rows = storage::list_accounts(&state.pool).await?;
    let users: Vec<_> = rows
        .into_iter()
        .map(|row| json!({ "id": row.id, "name": row.name, "email": row.email, "is_admin": row.is_admin }))
        .collect();
    Ok(Json(json!({ "users": users })))
}

async fn create_user_route(
    State(state): State<AppState>,
    Json(body): Json<CreateUserBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_admin()?;
    let password = body.password.trim();
    if password.len() < 8 || password.len() > 200 || password.chars().any(char::is_whitespace) {
        return Err(ApiError::BadRequest(
            "password must be 8 to 200 characters with no spaces".into(),
        ));
    }
    let email = storage::normalize_email(&body.email).map_err(|err| ApiError::BadRequest(err.to_string()))?;
    let name = body.name.trim();
    if name.is_empty() || name.len() > 80 {
        return Err(ApiError::BadRequest("name is required".into()));
    }
    let slug = email.split('@').next().unwrap_or("user");
    let mut id = String::new();
    for ch in slug.chars() {
        if id.len() >= 24 {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            id.push(ch.to_ascii_lowercase());
        }
    }
    if id.is_empty() {
        id = "user".into();
    }
    let suffix = blake3::hash(password.as_bytes()).to_hex().to_string();
    id = format!("{id}-{}", &suffix[..6]);
    let at = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".into());
    let hex = blake3::hash(password.as_bytes()).to_hex().to_string();
    let created = storage::create_account(&state.pool, &id, name, &email, &hex, &at)
        .await
        .map_err(|err| match err {
            graph_core::StorageError::Constraint(message) | graph_core::StorageError::Conflict(message) => {
                ApiError::Conflict(message)
            }
            other => other.into(),
        })?;
    Ok(Json(json!({
        "id": created.id,
        "name": created.name,
        "email": created.email,
        "token": password,
    })))
}

async fn delete_user_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let who = require_admin()?;
    if id == who.id {
        return Err(ApiError::BadRequest("delete the account from another admin".into()));
    }
    storage::delete_account(&state.pool, &id).await.map_err(|err| match err {
        graph_core::StorageError::NotFound => ApiError::NotFound,
        graph_core::StorageError::Constraint(message) => ApiError::BadRequest(message),
        other => other.into(),
    })?;
    Ok(Json(json!({ "ok": true })))
}

fn write_token_file(path: &std::path::Path, hex: &str) -> Result<(), ApiError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|err| ApiError::BadRequest(format!("token dir failed: {err}")))?;
        }
    }
    let tmp = path.with_extension("tmp");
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
            .map_err(|err| ApiError::BadRequest(format!("token write failed: {err}")))?;
        file.write_all(hex.as_bytes())
            .map_err(|err| ApiError::BadRequest(format!("token write failed: {err}")))?;
    }
    std::fs::rename(&tmp, path)
        .map_err(|err| ApiError::BadRequest(format!("token save failed: {err}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

async fn health(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(json!({
        "llm_enabled": state.config.llm_enabled,
        "mode": state.config.mode,
    }))
}

async fn metrics(State(state): State<AppState>) -> String {
    render_metrics(
        state.pool.pool_size(),
        0,
        0,
        &state.extraction_failures,
        state.config.llm_enabled,
        &state.config.mode,
    )
}

#[derive(Debug, Deserialize)]
struct CreateEpisodeBody {
    id: String,
    group_id: String,
    source_type: String,
    content: String,
    reference_time: String,
}

async fn create_episode(
    State(state): State<AppState>,
    Json(body): Json<CreateEpisodeBody>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    allow_group(&state, &body.group_id).await?;
    let reference_time = parse_time(&body.reference_time)?;
    let created_at = now_stamp()?;
    let created_text = created_at
        .to_rfc3339()
        .map_err(|err| ApiError::BadRequest(err.to_string()))?;
    storage::ensure_group(&state.pool, &body.group_id, &created_text).await?;
    let inserted = ingest_episode(
        state.episodes.as_ref(),
        IngestRequest {
            id: EpisodeId::new(&body.id).map_err(bad)?,
            group_id: GroupId::new(&body.group_id).map_err(bad)?,
            source_type: body.source_type,
            content: body.content,
            reference_time,
            created_at,
            vault: !state.config.llm_enabled,
        },
        None,
    )
    .await?;
    let (status, episode) = match inserted {
        EpisodeInsert::Created(episode) => {
            let code = if state.config.llm_enabled {
                StatusCode::ACCEPTED
            } else {
                StatusCode::CREATED
            };
            (code, episode)
        }
        EpisodeInsert::Existing(episode) => (StatusCode::OK, episode),
    };
    Ok((
        status,
        Json(json!({
            "id": episode.id.as_str(),
            "extraction_status": episode.extraction_status.as_str(),
        })),
    ))
}

async fn get_episode(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let episode_id = EpisodeId::new(&id).map_err(bad)?;
    let episode = state
        .episodes
        .get(&episode_id)
        .await?
        .ok_or(ApiError::NotFound)?;
    allow_group(&state, episode.group_id.as_str()).await?;
    Ok(Json(json!({
        "id": episode.id.as_str(),
        "group_id": episode.group_id.as_str(),
        "content": episode.content,
        "extraction_status": episode.extraction_status.as_str(),
    })))
}

async fn delete_episode(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let episode_id = EpisodeId::new(&id).map_err(bad)?;
    let existing = state
        .episodes
        .get(&episode_id)
        .await?
        .ok_or(ApiError::NotFound)?;
    allow_group(&state, existing.group_id.as_str()).await?;
    state
        .episodes
        .soft_delete(&episode_id, now_stamp()?)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
struct CreateEntityBody {
    id: String,
    group_id: String,
    name: String,
    entity_type: String,
    summary: Option<String>,
}

async fn create_entity(
    State(state): State<AppState>,
    Json(body): Json<CreateEntityBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    allow_group(&state, &body.group_id).await?;
    let now = now_stamp()?;
    let now_text = now
        .to_rfc3339()
        .map_err(|err| ApiError::BadRequest(err.to_string()))?;
    storage::ensure_group(&state.pool, &body.group_id, &now_text).await?;
    let entity = state
        .entities
        .upsert(NewEntity {
            id: EntityId::new(&body.id).map_err(bad)?,
            group_id: GroupId::new(&body.group_id).map_err(bad)?,
            name: body.name,
            entity_type: body.entity_type,
            summary: body.summary,
            created_at: now,
            updated_at: now,
        })
        .await?;
    Ok(Json(json!({
        "id": entity.id.as_str(),
        "normalized_name": entity.normalized_name,
        "summary": entity.summary,
    })))
}

#[derive(Debug, Deserialize)]
struct CreateEdgeBody {
    id: String,
    group_id: String,
    source_id: String,
    target_id: String,
    relation_type: String,
    fact: String,
    valid_at: Option<String>,
    invalid_at: Option<String>,
}

async fn create_edge(
    State(state): State<AppState>,
    Json(body): Json<CreateEdgeBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    allow_group(&state, &body.group_id).await?;
    let now = now_stamp()?;
    let edge = state
        .edges
        .upsert(NewEdge {
            id: EdgeId::new(&body.id).map_err(bad)?,
            group_id: GroupId::new(&body.group_id).map_err(bad)?,
            source_id: EntityId::new(&body.source_id).map_err(bad)?,
            target_id: EntityId::new(&body.target_id).map_err(bad)?,
            relation_type: body.relation_type,
            fact: body.fact,
            valid_at: body.valid_at.as_deref().map(parse_time).transpose()?,
            invalid_at: body.invalid_at.as_deref().map(parse_time).transpose()?,
            created_at: now,
            expired_at: None,
            episode_id: None,
            confidence: None,
        })
        .await?;
    Ok(Json(json!({
        "id": edge.id.as_str(),
        "status": edge.status.as_str(),
        "fact": edge.fact,
    })))
}

#[derive(Debug, Deserialize)]
struct SearchParams {
    q: String,
    group_id: String,
    mode: Option<String>,
    limit: Option<u32>,
}

async fn search(
    State(state): State<AppState>,
    Query(params): Query<SearchParams>,
) -> Result<Json<serde_json::Value>, ApiError> {
    allow_group(&state, &params.group_id).await?;
    if params.group_id.trim().is_empty() {
        return Err(ApiError::BadRequest("group_id is required".into()));
    }
    let mode = params.mode.unwrap_or_else(|| "keyword".into());
    if mode != "keyword" {
        return Err(ApiError::BadRequest(
            "only keyword search is enabled".into(),
        ));
    }
    let query = SearchQuery::try_new(
        params.q,
        GroupId::new(&params.group_id).map_err(bad)?,
        params.limit.unwrap_or(10),
    )
    .map_err(bad)?;
    let page = state
        .search
        .search(query)
        .await
        .map_err(|err| ApiError::BadRequest(err.to_string()))?;
    let hits: Vec<_> = page
        .hits
        .into_iter()
        .map(|hit| {
            json!({
                "kind": "episode",
                "id": hit.id,
                "episode_id": hit.episode_id.as_ref().map(|id| id.as_str().to_owned()),
            })
        })
        .collect();
    Ok(Json(json!({ "hits": hits })))
}

#[derive(Debug, Deserialize)]
struct TimelineParams {
    valid_at: Option<String>,
    system_at: Option<String>,
}

#[derive(Debug, Serialize)]
struct TimelineEdge {
    id: String,
    fact: String,
    status: String,
    valid_at: Option<String>,
    invalid_at: Option<String>,
}

async fn timeline(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(params): Query<TimelineParams>,
) -> Result<Json<Vec<TimelineEdge>>, ApiError> {
    let entity_id = EntityId::new(&id).map_err(bad)?;
    let entity = state
        .entities
        .get(&entity_id)
        .await?
        .ok_or(ApiError::NotFound)?;
    allow_group(&state, entity.group_id.as_str()).await?;
    let rows = state
        .edges
        .timeline(
            &entity_id,
            params.valid_at.as_deref().map(parse_time).transpose()?,
            params.system_at.as_deref().map(parse_time).transpose()?,
        )
        .await?;
    let body = rows
        .into_iter()
        .map(|edge| TimelineEdge {
            id: edge.id.as_str().to_owned(),
            fact: edge.fact,
            status: edge.status.as_str().to_owned(),
            valid_at: edge.valid_at.and_then(|stamp| stamp.to_rfc3339().ok()),
            invalid_at: edge.invalid_at.and_then(|stamp| stamp.to_rfc3339().ok()),
        })
        .collect();
    Ok(Json(body))
}

fn parse_time(value: &str) -> Result<Timestamp, ApiError> {
    Timestamp::parse_rfc3339(value).map_err(|err| ApiError::BadRequest(err.to_string()))
}

fn now_stamp() -> Result<Timestamp, ApiError> {
    // Whole seconds in UTC so stored times compare correctly as text.
    crate::mcp::now_stamp()
}

fn bad(err: impl std::fmt::Display) -> ApiError {
    ApiError::BadRequest(err.to_string())
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match self {
            Self::Unauthorized => StatusCode::UNAUTHORIZED,
            Self::Forbidden => StatusCode::FORBIDDEN,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::Storage(graph_core::StorageError::Busy) => StatusCode::SERVICE_UNAVAILABLE,
            Self::Storage(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let body = json!({ "error": self.to_string() });
        (status, Json(body)).into_response()
    }
}
