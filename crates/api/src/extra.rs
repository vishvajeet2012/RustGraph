use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use graph_core::{EntityId, EntityRepository, GroupId, MergeId, MergeRequest, Resolver};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::{allow_group, principal};
use crate::state::AppState;
use crate::ApiError;

#[derive(Debug, Deserialize)]
pub(crate) struct MergeBody {
    group_id: String,
    loser_id: String,
    actor: String,
}

pub async fn merge_entity(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<MergeBody>,
) -> Result<Json<Value>, ApiError> {
    allow_group(&state, &body.group_id).await?;
    let request = MergeRequest::try_new(
        GroupId::new(&body.group_id).map_err(bad)?,
        EntityId::new(&id).map_err(bad)?,
        EntityId::new(&body.loser_id).map_err(bad)?,
        body.actor,
    )
    .map_err(bad)?;
    let merge_id = state.resolver.merge(request).await.map_err(from_resolver)?;
    let loser = state
        .entities
        .get(&EntityId::new(&body.loser_id).map_err(bad)?)
        .await?
        .ok_or(ApiError::NotFound)?;
    Ok(Json(json!({
        "merge_id": merge_id.as_str(),
        "loser_status": match loser.status {
            graph_core::EntityStatus::Merged => "merged",
            graph_core::EntityStatus::Active => "active",
        },
    })))
}

#[derive(Debug, Deserialize)]
pub(crate) struct UndoBody {
    group_id: String,
}

pub async fn undo_merge(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<UndoBody>,
) -> Result<Json<Value>, ApiError> {
    allow_group(&state, &body.group_id).await?;
    let merge_id = MergeId::new(&id).map_err(bad)?;
    state.resolver.undo(&merge_id).await.map_err(from_resolver)?;
    Ok(Json(json!({ "merge_id": id, "undone": true })))
}

#[derive(Debug, Deserialize)]
pub(crate) struct ReviewQuery {
    group_id: String,
}

pub async fn reviews(
    State(state): State<AppState>,
    Query(query): Query<ReviewQuery>,
) -> Result<Json<Value>, ApiError> {
    allow_group(&state, &query.group_id).await?;
    let rows = state.edges.list_reviews(&query.group_id).await?;
    let ids: Vec<_> = rows.into_iter().map(|edge| edge.id.as_str().to_owned()).collect();
    Ok(Json(json!({ "edge_ids": ids })))
}

#[derive(Debug, Deserialize)]
pub(crate) struct PageQuery {
    page: Option<u32>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct GraphQuery {
    group_id: String,
    page: Option<u32>,
}

/// Groups this token owns.
pub async fn groups(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let who = principal()?;
    let rows = if who.legacy {
        storage::list_groups(&state.pool).await?
    } else {
        storage::list_groups_for(&state.pool, &who.id, who.is_admin).await?
    };
    Ok(Json(json!({ "groups": rows, "default": crate::auth::default_group(&state.config.allowed_group_ids) })))
}

pub async fn graph(
    State(state): State<AppState>,
    Query(query): Query<GraphQuery>,
) -> Result<Json<Value>, ApiError> {
    allow_group(&state, &query.group_id).await?;
    let page = storage::graph_page(&state.pool, &query.group_id, query.page.unwrap_or(0)).await?;
    Ok(Json(page))
}

pub async fn neighborhood(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<PageQuery>,
) -> Result<Json<Value>, ApiError> {
    let entity = state
        .entities
        .get(&EntityId::new(&id).map_err(bad)?)
        .await?
        .ok_or(ApiError::NotFound)?;
    allow_group(&state, entity.group_id.as_str()).await?;
    let ids = storage::neighbor_ids(&state.pool, &id).await?;
    let page = query.page.unwrap_or(0);
    let (page_ids, next_page) = storage::paginate_ids(&ids, page);
    Ok(Json(json!({
        "node_ids": page_ids,
        "next_page": next_page,
        "page_size": storage::NEIGHBORHOOD_PAGE_SIZE,
    })))
}

#[derive(Debug, Deserialize)]
pub(crate) struct GroupQuery {
    group_id: String,
}

pub async fn export_group(
    State(state): State<AppState>,
    Query(query): Query<GroupQuery>,
) -> Result<String, ApiError> {
    allow_group(&state, &query.group_id).await?;
    storage::export_jsonl(&state.pool, &query.group_id)
        .await
        .map_err(ApiError::from)
}

pub async fn import_group(
    State(state): State<AppState>,
    Query(query): Query<GroupQuery>,
    body: String,
) -> Result<Json<Value>, ApiError> {
    allow_group(&state, &query.group_id).await?;
    let written = storage::import_jsonl(&state.pool, &query.group_id, &body).await?;
    Ok(Json(json!({ "written": written })))
}

pub async fn delete_group(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    allow_group(&state, &id).await?;
    let confirm = headers
        .get("x-confirm-delete")
        .and_then(|value| value.to_str().ok())
        == Some("true");
    storage::soft_delete_group(&state.pool, &id, confirm).await?;
    Ok(StatusCode::NO_CONTENT)
}





fn bad(err: impl std::fmt::Display) -> ApiError {
    ApiError::BadRequest(err.to_string())
}

fn from_resolver(err: graph_core::ResolverError) -> ApiError {
    match err {
        graph_core::ResolverError::Storage(err) => err.into(),
        graph_core::ResolverError::Rejected(message) => ApiError::BadRequest(message),
    }
}

