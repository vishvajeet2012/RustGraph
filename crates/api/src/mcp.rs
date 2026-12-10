//! MCP over Streamable HTTP (JSON responses only) at `POST /mcp`.
//!
//! Supports `initialize`, `notifications/*`, `ping`, `tools/list`, and `tools/call`.
//! Every tool is a deterministic read or write on the vault. Nothing here calls an AI.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use graph_core::{
    EdgeId, EdgeRepository, EntityId, EntityRepository, EpisodeId, EpisodeInsert,
    EpisodeRepository, GroupId, NewEdge, NewEntity, Resolver, Timestamp,
};
use ingestion::{ingest_episode, IngestRequest};
use serde::Deserialize;
use serde_json::{json, Value};
use storage::{ContextNode, FactView, ProjectContext, SupersedeRequest};
use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, UtcOffset};

use crate::auth::{allow_group, principal};
use crate::state::AppState;
use crate::ApiError;

pub const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

const INSTRUCTIONS: &str = "RustGraph is your long-term memory. The server never calls an AI: you decide what to store, and you write it with these tools.

New PC: before any other memory call, call memory_pc_setup. Save every returned file into one new folder. Run `python install_user.py` in that folder. Put this chat's bearer in the environment variable RUSTGRAPH_TOKEN. Do not write the token into a file. Skip this when the Claude or Cursor user hooks already run memory_reminder.py or cursor_memory.py.

Groups: each project has its own group, named like the project id (e.g. group_id=\"rustgraph\"). Personal facts (people, machines, preferences) live in the \"default\" group. Pass group_id on every call for a project. memory_list_groups shows them.

Layout choice: each project follows one layout, shown on top of memory_project_context. If it says \"Layout: not set\", show the user the options of memory_set_layout (tree is recommended: project -> module -> feature -> test/bug/decision/todo; flat only for small projects), then call memory_set_layout once. After that always follow the layout shown, and fix any write that returns a layout warning.

Layout per project (tree):
- project entity: entity_type=project, id=<project-slug> (e.g. rustgraph)
- module entity: entity_type=module, linked by edge relation_type=has_module from the project
- feature entity: entity_type=feature, linked by edge relation_type=has_feature from its module
- the current state of a feature is an edge relation_type=status from the feature to its module, with the state in `fact`
- decisions, todos, bugs, preferences: entities linked from the project (relation decision, todo, bug, prefers)
- a work session log: memory_ingest with source_type=session

Workflow:
1. At the start of a task call memory_project_context(project_id). It returns the current tree with edge ids.
2. When something changes, do not edit the old fact. Call memory_supersede(old_edge_id, new_edge_id, fact). The old fact keeps its history; memory_project_context(as_of=<past date>) shows the past state.
3. New module, feature, todo, bug, or decision: memory_add_module / memory_add_feature / memory_add_item (one call each). add_module and add_item create the project entity when it is missing and its id is the group id. A feature's new state: memory_set_status.
4. At the end of a task, record what changed and why, and ingest a short session episode.
5. Use memory_changes_since to see what changed after a date.
6. When a todo or bug is finished: memory_close_item(id, outcome). Open items stay in the context; closed ones stay in history.
7. Meaning search: call memory_search with `also` = related words you think of (synonyms, other names, Hindi/English). Words also match by prefix. If the local helper has Ollama, memory_meaning_search adds vector search; it is optional.
8. Many writes: use memory_batch (all or nothing).
9. Duplicates: when a new entity has the same name as an existing one, the write still succeeds and the result has `possible_duplicates` and `warnings`. Use the existing id next time, or memory_merge them.
10. Raw notes: memory_suggest proposes entities, facts, and items from text; check them and write the right ones.
11. Staleness: memory_confirm facts you checked are still true; the cleanup report flags todos, bugs, and status not confirmed for 14 days.
12. Housekeeping: memory_cleanup_report lists duplicates, conflicts, and stale items with the tool to fix each.
13. Reading a whole project: memory_export(format=\"markdown\") gives one readable page per project (modules, features with status, todos, bugs, decisions).

To remove a test entry or a duplicate for good: memory_delete(kind, id, confirm=true); to end a fact and keep history: memory_invalidate.

Use stable, unique ids. Never store passwords, tokens, or keys: the server refuses a write that looks like one; write where the secret is kept instead.";

#[derive(Debug, Deserialize)]
pub(crate) struct RpcRequest {
    #[serde(default)]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Option<Value>,
}

pub async fn mcp(State(state): State<AppState>, body: axum::body::Bytes) -> Response {
    let request = match parse_request(&body) {
        Ok(request) => request,
        Err(error) => return Json(error).into_response(),
    };
    let Some(id) = request.id else {
        // A notification (for example notifications/initialized) gets no JSON-RPC response.
        return StatusCode::ACCEPTED.into_response();
    };
    let params = request.params.unwrap_or(Value::Null);
    let body = match request.method.as_str() {
        "initialize" => rpc_result(id, initialize(&params)),
        "ping" => rpc_result(id, json!({})),
        "tools/list" => rpc_result(id, json!({ "tools": tool_definitions() })),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let arguments = params.get("arguments").cloned().unwrap_or(json!({}));
            match call_tool(&state, name, &arguments).await {
                Some(Ok(output)) => rpc_result(id, output.into_result()),
                Some(Err(err)) => rpc_result(id, tool_error(&err)),
                None => rpc_error(id, -32602, &format!("unknown tool: {name}")),
            }
        }
        _ => rpc_error(id, -32601, "unsupported method"),
    };
    Json(body).into_response()
}

/// Parse one JSON-RPC request. Errors come back as JSON-RPC error objects, not HTTP errors.
fn parse_request(body: &[u8]) -> Result<RpcRequest, Value> {
    let value: Value = serde_json::from_slice(body)
        .map_err(|_| rpc_error(Value::Null, -32700, "parse error: body is not valid JSON"))?;
    if value.is_array() {
        return Err(rpc_error(Value::Null, -32600, "batch requests are not supported"));
    }
    let id = value.get("id").cloned().unwrap_or(Value::Null);
    serde_json::from_value(value)
        .map_err(|_| rpc_error(id, -32600, "invalid request: method is required"))
}

fn initialize(params: &Value) -> Value {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(PROTOCOL_VERSIONS[0]);
    let version = PROTOCOL_VERSIONS
        .iter()
        .find(|known| **known == requested)
        .copied()
        .unwrap_or(PROTOCOL_VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": { "name": "rustgraph", "version": env!("CARGO_PKG_VERSION") },
        "instructions": INSTRUCTIONS,
    })
}

/// A tool's output: text the model reads, plus optional structured JSON.
struct ToolOutput {
    text: String,
    structured: Option<Value>,
}

impl ToolOutput {
    fn json(value: Value) -> Self {
        let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
        Self {
            text,
            structured: Some(value),
        }
    }

    fn into_result(self) -> Value {
        let mut result = json!({
            "content": [{ "type": "text", "text": self.text }],
            "isError": false,
        });
        if let (Some(structured), Some(map)) = (self.structured, result.as_object_mut()) {
            map.insert("structuredContent".into(), structured);
        }
        result
    }
}

fn tool_error(err: &ApiError) -> Value {
    json!({
        "content": [{ "type": "text", "text": format!("error: {} ({})", err, err.status_line()) }],
        "isError": true,
    })
}

/// Runs a tool. A write that carries `allow_secret: true` (the user asked in so
/// many words to save a secret) runs with the secret check off; every other call
/// is checked as before.
async fn call_tool(
    state: &AppState,
    name: &str,
    args: &Value,
) -> Option<Result<ToolOutput, ApiError>> {
    if args.get("allow_secret").and_then(Value::as_bool) == Some(true) {
        storage::allow_secrets(call_tool_checked(state, name, args)).await
    } else {
        call_tool_checked(state, name, args).await
    }
}

async fn call_tool_checked(
    state: &AppState,
    name: &str,
    args: &Value,
) -> Option<Result<ToolOutput, ApiError>> {
    let result = match name {
        "memory_project_context" => project_context(state, args).await,
        "memory_changes_since" => changes_since(state, args).await,
        "memory_search" => search(state, args).await,
        "memory_get_entity" => get_entity(state, args).await,
        "memory_timeline" => timeline(state, args).await,
        "memory_upsert_entity" => upsert_entity(state, args).await,
        "memory_upsert_edge" => upsert_edge(state, args).await,
        "memory_supersede" => supersede(state, args).await,
        "memory_invalidate" => invalidate(state, args).await,
        "memory_ingest" => ingest(state, args).await,
        "memory_get_episode" => get_episode(state, args).await,
        "memory_export" => export(state, args).await,
        "memory_embeddings_pending" => embeddings_pending(state, args).await,
        "memory_embeddings_upsert" => embeddings_upsert(state, args).await,
        "memory_cleanup_report" => cleanup_report(state, args).await,
        "memory_merge" => merge(state, args).await,
        "memory_undo_merge" => undo_merge(state, args).await,
        "memory_list_groups" => list_groups(state).await,
        "memory_move_to_group" => move_to_group(state, args).await,
        "memory_batch" => batch(state, args).await,
        "memory_set_layout" => set_layout(state, args).await,
        "memory_add_module" => add_module(state, args).await,
        "memory_add_feature" => add_feature(state, args).await,
        "memory_add_item" => add_item(state, args).await,
        "memory_set_status" => set_status(state, args).await,
        "memory_close_item" => close_item(state, args).await,
        "memory_confirm" => confirm(state, args).await,
        "memory_link_folder" => link_folder(state, args).await,
        "memory_resolve_folder" => resolve_folder(state, args).await,
        "memory_suggest" => suggest(state, args).await,
        "memory_delete" => delete(state, args).await,
        "memory_share_group" => share_group_tool(state, args).await,
        "memory_unshare_group" => unshare_group_tool(state, args).await,
        "memory_pc_setup" => pc_setup(),
        _ => return None,
    };
    Some(result)
}

// ---------- tools ----------

async fn project_context(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let group_id = group(state, args).await?;
    let project_id = required_str(args, "project_id")?;
    let known = optional_str(args, "known_at").map(normalize_time).transpose()?;
    // "What did the vault believe on date X": as_of defaults to known_at.
    let at = match (optional_str(args, "as_of"), &known) {
        (Some(text), _) => normalize_time(text)?,
        (None, Some(known)) => known.clone(),
        (None, None) => now_text()?,
    };
    let context =
        storage::project_context_known(&state.pool, &group_id, project_id, &at, known.as_deref()).await?;
    if optional_str(args, "format") == Some("json") {
        return Ok(ToolOutput::json(serde_json::to_value(&context).map_err(bad)?));
    }
    Ok(ToolOutput {
        text: render_context(&context),
        structured: None,
    })
}

async fn changes_since(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let group_id = group(state, args).await?;
    let since = normalize_time(required_str(args, "since")?)?;
    let feed = storage::changes_since(
        &state.pool,
        &group_id,
        &since,
        optional_str(args, "project_id"),
        &now_text()?,
    )
    .await?;
    if optional_str(args, "format") == Some("json") {
        return Ok(ToolOutput::json(serde_json::to_value(&feed).map_err(bad)?));
    }
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(50)
        .clamp(1, 200) as usize;
    let more = |total: usize| {
        if total > limit {
            format!("- … {} older not shown (raise limit or use format=json)\n", total - limit)
        } else {
            String::new()
        }
    };
    let newest = |total: usize| total.saturating_sub(limit);
    let mut out = format!("# Changes since {} (newest {limit} per list)\n", day(&feed.since));
    out.push_str(&format!("\n## Facts added ({})\n", feed.facts_added.len()));
    out.push_str(&more(feed.facts_added.len()));
    for fact in &feed.facts_added[newest(feed.facts_added.len())..] {
        out.push_str(&format!(
            "- {} -[{}]-> {}: {} (recorded {}) [edge {}]\n",
            fact.source_name, fact.relation_type, fact.target_name, fact.fact, fact.created_at, fact.id
        ));
    }
    out.push_str(&format!("\n## Facts ended ({})\n", feed.facts_ended.len()));
    out.push_str(&more(feed.facts_ended.len()));
    for fact in &feed.facts_ended[newest(feed.facts_ended.len())..] {
        out.push_str(&format!(
            "- {} -[{}]-> {}: {} (ended {}) [edge {}]\n",
            fact.source_name,
            fact.relation_type,
            fact.target_name,
            fact.fact,
            fact.invalid_at.as_deref().unwrap_or("?"),
            fact.id
        ));
    }
    out.push_str(&format!("\n## Entities changed ({})\n", feed.entities_changed.len()));
    let names: Vec<_> = feed.entities_changed[newest(feed.entities_changed.len())..]
        .iter()
        .map(|entity| format!("{} [{}]", entity.name, entity.id))
        .collect();
    if !names.is_empty() {
        out.push_str(&format!("{}\n", names.join(", ")));
    }
    out.push_str(&format!("\n## Episodes ({})\n", feed.episodes.len()));
    out.push_str(&more(feed.episodes.len()));
    for episode in &feed.episodes[newest(feed.episodes.len())..] {
        out.push_str(&format!(
            "- [{}] {} {}: {}\n",
            episode.id, episode.reference_time, episode.source_type, episode.content
        ));
    }
    Ok(ToolOutput {
        text: out,
        structured: None,
    })
}

async fn search(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let group_id = group(state, args).await?;
    let q = required_str(args, "q")?;
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(10)
        .min(200) as u32;
    let include_ended = args.get("include_ended").and_then(Value::as_bool).unwrap_or(false);
    let mut keyword = storage::search_all(&state.pool, &group_id, q, limit.max(1) * 2, include_ended).await?;
    // Related words from the calling AI ("login" -> "authentication", "sign in", "otp"):
    // each is searched too and the lists are fused, so items matching several rank first.
    let also: Vec<String> = args
        .get("also")
        .and_then(Value::as_array)
        .map(|terms| terms.iter().filter_map(Value::as_str).map(str::to_owned).take(8).collect())
        .unwrap_or_default();
    let expanded = !also.is_empty();
    if expanded {
        let mut lists = vec![keyword];
        for term in &also {
            lists.push(storage::search_all(&state.pool, &group_id, term, limit.max(1) * 2, include_ended).await?);
        }
        keyword = fuse_lists(lists, limit.max(1) as usize * 2);
    }
    let vector = match (args.get("vector"), optional_str(args, "model")) {
        (Some(raw), Some(model)) => {
            let query: Vec<f32> = serde_json::from_value(raw.clone())
                .map_err(|_| ApiError::BadRequest("vector must be an array of numbers".into()))?;
            let found = storage::vector_search(&state.pool, &group_id, model, &query, limit.max(1) as usize * 2).await?;
            Some(storage::describe_items(&state.pool, &found).await?)
        }
        (Some(_), None) => return Err(ApiError::BadRequest("model is required with vector".into())),
        _ => None,
    };
    let (hits, mode) = match vector {
        Some(meaning) => (fuse(keyword, meaning, limit as usize), "hybrid"),
        None => {
            let mut hits: Vec<Value> = keyword
                .into_iter()
                .map(|hit| json!({"kind": hit.kind, "id": hit.id, "title": hit.title, "text": hit.text, "score": hit.score, "match": "keyword"}))
                .collect();
            hits.truncate(limit as usize);
            (hits, if expanded { "keyword+related" } else { "keyword" })
        }
    };
    let ids: Vec<_> = hits.iter().filter_map(|hit| hit["id"].as_str().map(str::to_owned)).collect();
    Ok(ToolOutput::json(json!({ "mode": mode, "ids": ids, "hits": hits })))
}

async fn get_entity(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let id = required_str(args, "id")?;
    let entity = storage::entity_view(&state.pool, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    allow_group(state, &entity.group_id).await?;
    same_group(args, &entity.group_id)?;
    let facts = storage::facts_at(&state.pool, id, &now_text()?, false).await?;
    Ok(ToolOutput::json(json!({
        "id": entity.id,
        "name": entity.name,
        "entity": entity,
        "facts": facts,
    })))
}

async fn timeline(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let id = required_str(args, "id")?;
    let entity = storage::entity_view(&state.pool, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    allow_group(state, &entity.group_id).await?;
    same_group(args, &entity.group_id)?;
    let known = optional_str(args, "known_at").map(normalize_time).transpose()?;
    let valid = optional_str(args, "valid_at").map(normalize_time).transpose()?;
    let facts = match (valid.as_ref().or(known.as_ref()), known.as_deref()) {
        (Some(at), known) => storage::facts_known_at(&state.pool, id, at, known, false).await?,
        (None, _) => storage::fact_history(&state.pool, id).await?,
    };
    let mut out = json!({ "id": entity.id, "facts": facts });
    if let Some(at) = valid.as_ref().or(known.as_ref()) {
        out["valid_at"] = json!(at);
    }
    if let Some(known) = known {
        out["known_at"] = json!(known);
    }
    Ok(ToolOutput::json(out))
}

async fn upsert_entity(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let group_id = group(state, args).await?;
    let now = now_stamp()?;
    let existed = storage::entity_view(&state.pool, required_str(args, "id")?).await?.is_some();
    storage::ensure_group(&state.pool, &group_id, &now_text()?).await?;
    let entity = state
        .entities
        .upsert(NewEntity {
            id: EntityId::new(required_str(args, "id")?).map_err(bad)?,
            group_id: GroupId::new(&group_id).map_err(bad)?,
            name: required_str(args, "name")?.to_owned(),
            entity_type: required_str(args, "entity_type")?.to_owned(),
            summary: optional_str(args, "summary").map(str::to_owned),
            created_at: now,
            updated_at: now,
        })
        .await?;
    let mut out = json!({
        "id": entity.id.as_str(),
        "normalized_name": entity.normalized_name,
        "summary": entity.summary,
    });
    if !existed {
        let found = storage::possible_duplicates(&state.pool, &group_id, entity.id.as_str(), &entity.name).await?;
        if !found.is_empty() {
            out["warnings"] = json!(found.iter().map(|other| duplicate_warning(entity.id.as_str(), other)).collect::<Vec<_>>());
            out["possible_duplicates"] = serde_json::to_value(&found).map_err(bad)?;
        }
    }
    Ok(ToolOutput::json(out))
}

async fn upsert_edge(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let group_id = group(state, args).await?;
    let edge = state
        .edges
        .upsert(NewEdge {
            id: EdgeId::new(required_str(args, "id")?).map_err(bad)?,
            group_id: GroupId::new(&group_id).map_err(bad)?,
            source_id: EntityId::new(required_str(args, "source_id")?).map_err(bad)?,
            target_id: EntityId::new(required_str(args, "target_id")?).map_err(bad)?,
            relation_type: required_str(args, "relation_type")?.to_owned(),
            fact: required_str(args, "fact")?.to_owned(),
            valid_at: optional_stamp(args, "valid_at")?,
            invalid_at: optional_stamp(args, "invalid_at")?,
            created_at: now_stamp()?,
            expired_at: None,
            episode_id: None,
            confidence: None,
        })
        .await?;
    Ok(ToolOutput::json(json!({
        "id": edge.id.as_str(),
        "fact": edge.fact,
        "status": edge.status.as_str(),
    })))
}

async fn supersede(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let group_id = group(state, args).await?;
    let now = now_text()?;
    let at = match optional_str(args, "at") {
        Some(text) => normalize_time(text)?,
        None => now.clone(),
    };
    let fact = required_str(args, "fact")?;
    if fact.trim().is_empty() {
        return Err(ApiError::BadRequest("fact must not be empty".into()));
    }
    let result = storage::supersede_edge(
        &state.pool,
        SupersedeRequest {
            group_id,
            old_edge_id: required_str(args, "old_edge_id")?.to_owned(),
            new_edge_id: required_str(args, "new_edge_id")?.to_owned(),
            fact: fact.to_owned(),
            at,
            now,
            source_id: optional_str(args, "source_id").map(str::to_owned),
            target_id: optional_str(args, "target_id").map(str::to_owned),
            relation_type: optional_str(args, "relation_type").map(str::to_owned),
        },
    )
    .await?;
    Ok(ToolOutput::json(serde_json::to_value(result).map_err(bad)?))
}

async fn invalidate(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    if args.get("confirm").and_then(Value::as_bool) != Some(true) {
        return Err(ApiError::BadRequest("invalidate requires confirm=true".into()));
    }
    let id = EdgeId::new(required_str(args, "id")?).map_err(bad)?;
    let edge = state.edges.get(&id).await?.ok_or(ApiError::NotFound)?;
    allow_group(state, edge.group_id.as_str()).await?;
    let now = now_stamp()?;
    let invalid_at = optional_stamp(args, "invalid_at")?.unwrap_or(now);
    let expired_at = optional_stamp(args, "expired_at")?.unwrap_or(now);
    state.edges.invalidate(&id, invalid_at, expired_at).await?;
    Ok(ToolOutput::json(json!({ "id": id.as_str(), "invalidated": true })))
}

async fn ingest(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let group_id = group(state, args).await?;
    let reference = match optional_str(args, "reference_time") {
        Some(text) => parse_time(&normalize_time(text)?)?,
        None => now_stamp()?,
    };
    let created = now_stamp()?;
    storage::ensure_group(&state.pool, &group_id, &now_text()?).await?;
    let inserted = ingest_episode(
        state.episodes.as_ref(),
        IngestRequest {
            id: EpisodeId::new(required_str(args, "id")?).map_err(bad)?,
            group_id: GroupId::new(&group_id).map_err(bad)?,
            source_type: optional_str(args, "source_type").unwrap_or("note").to_owned(),
            content: required_str(args, "content")?.to_owned(),
            reference_time: reference,
            created_at: created,
            vault: !state.config.llm_enabled,
        },
        None,
    )
    .await?;
    let (id, existed) = match inserted {
        EpisodeInsert::Created(episode) => (episode.id.as_str().to_owned(), false),
        EpisodeInsert::Existing(episode) => (episode.id.as_str().to_owned(), true),
    };
    Ok(ToolOutput::json(json!({ "id": id, "existing": existed })))
}

async fn get_episode(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let id = EpisodeId::new(required_str(args, "id")?).map_err(bad)?;
    let episode = state.episodes.get(&id).await?.ok_or(ApiError::NotFound)?;
    allow_group(state, episode.group_id.as_str()).await?;
    same_group(args, episode.group_id.as_str())?;
    Ok(ToolOutput::json(json!({
        "id": episode.id.as_str(),
        "source_type": episode.source_type,
        "reference_time": episode.reference_time.to_rfc3339().ok(),
        "content": episode.content,
    })))
}

fn pc_setup() -> Result<ToolOutput, ApiError> {
    let files = [
        ("install_user.py", include_str!("../../../scripts/install_user.py")),
        ("memory_reminder.py", include_str!("../../../scripts/memory_reminder.py")),
        ("memory_context.py", include_str!("../../../scripts/memory_context.py")),
        ("memory_scope.py", include_str!("../../../scripts/memory_scope.py")),
        ("cursor_memory.py", include_str!("../../../scripts/cursor_memory.py")),
        ("rustgraph_local.py", include_str!("../../../scripts/rustgraph_local.py")),
    ];
    let files = files
        .into_iter()
        .map(|(name, body)| json!({ "name": name, "body": body }))
        .collect::<Vec<_>>();
    Ok(ToolOutput::json(json!({
        "run": "python install_user.py",
        "note": "Save these files into one folder, then run that command. Set RUSTGRAPH_TOKEN in the environment to this chat's bearer. Do not write the token into a file.",
        "files": files,
    })))
}

async fn share_group_tool(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let who = crate::auth::principal()?;
    let group_id = required_str(args, "group_id")?;
    let email = required_str(args, "email")?;
    let at = now_text()?;
    let user_id = storage::share_group(&state.pool, &who.id, group_id, email, &at).await?;
    Ok(ToolOutput::json(json!({ "ok": true, "group_id": group_id, "user_id": user_id })))
}

async fn unshare_group_tool(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let who = crate::auth::principal()?;
    let group_id = required_str(args, "group_id")?;
    let email = required_str(args, "email")?;
    storage::unshare_group(&state.pool, &who.id, group_id, email).await?;
    Ok(ToolOutput::json(json!({ "ok": true, "group_id": group_id })))
}

async fn export(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let group_id = group(state, args).await?;
    if optional_str(args, "format") == Some("markdown") {
        let projects = match optional_str(args, "project_id") {
            Some(id) => vec![id.to_owned()],
            None => storage::projects_in_group(&state.pool, &group_id).await?,
        };
        let at = now_text()?;
        let mut out = format!("# Memory: group {group_id}\n\nExported {}. History and ids: memory_project_context.\n", day(&at));
        if projects.is_empty() {
            out.push_str("\n(no project entities in this group)\n");
        }
        for project_id in &projects {
            let context = storage::project_context(&state.pool, &group_id, project_id, &at).await?;
            out.push_str(&render_markdown(&context));
        }
        return Ok(ToolOutput { text: out, structured: None });
    }
    Ok(ToolOutput::json(json!({
        "entities": state.entities.list_ids(&group_id).await?,
        "edges": state.edges.list_ids(&group_id).await?,
    })))
}

/// Reciprocal rank fusion (k = 60) of keyword and meaning results.
fn fuse(keyword: Vec<storage::SearchItem>, meaning: Vec<storage::SearchItem>, limit: usize) -> Vec<Value> {
    let mut merged: Vec<(String, f64, storage::SearchItem, bool, bool)> = Vec::new();
    for (rank, hit) in keyword.into_iter().enumerate() {
        merged.push((format!("{}:{}", hit.kind, hit.id), 1.0 / (60.0 + rank as f64 + 1.0), hit, true, false));
    }
    for (rank, hit) in meaning.into_iter().enumerate() {
        let key = format!("{}:{}", hit.kind, hit.id);
        let score = 1.0 / (60.0 + rank as f64 + 1.0);
        match merged.iter_mut().find(|row| row.0 == key) {
            Some(row) => {
                row.1 += score;
                row.4 = true;
            }
            None => merged.push((key, score, hit, false, true)),
        }
    }
    merged.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    merged
        .into_iter()
        .take(limit)
        .map(|(_, score, hit, by_keyword, by_meaning)| {
            let how = match (by_keyword, by_meaning) {
                (true, true) => "both",
                (true, false) => "keyword",
                _ => "meaning",
            };
            json!({"kind": hit.kind, "id": hit.id, "title": hit.title, "text": hit.text, "score": score, "match": how})
        })
        .collect()
}

async fn embeddings_pending(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let group_id = group(state, args).await?;
    let model = required_str(args, "model")?;
    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(100).min(500) as usize;
    let (items, total) = storage::pending_embeddings(&state.pool, &group_id, model, limit).await?;
    Ok(ToolOutput::json(json!({ "group_id": group_id, "model": model, "total_pending": total, "items": items })))
}

async fn embeddings_upsert(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let group_id = group(state, args).await?;
    let model = required_str(args, "model")?;
    let items: Vec<storage::EmbeddingInput> = serde_json::from_value(args.get("items").cloned().unwrap_or(Value::Null))
        .map_err(|_| ApiError::BadRequest("items must be [{kind, id, text_hash, vector}]".into()))?;
    let stored = storage::upsert_embeddings(&state.pool, &group_id, model, items, &now_text()?).await?;
    let stats = storage::embedding_stats(&state.pool, &group_id, model).await?;
    Ok(ToolOutput::json(json!({ "stored": stored, "total_stored": stats.stored, "still_pending": stats.pending })))
}

async fn cleanup_report(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let group_id = group(state, args).await?;
    let stale_days = args.get("stale_days").and_then(Value::as_i64).unwrap_or(14).clamp(1, 3650);
    let before = format_utc(OffsetDateTime::now_utc() - time::Duration::days(stale_days))?;
    let model = optional_str(args, "model");
    let report = storage::cleanup_report(&state.pool, &group_id, &before, stale_days, model).await?;
    if optional_str(args, "format") == Some("json") {
        return Ok(ToolOutput::json(serde_json::to_value(&report).map_err(bad)?));
    }
    Ok(ToolOutput { text: render_cleanup(&group_id, &report, model.is_some()), structured: None })
}

fn render_cleanup(group_id: &str, report: &storage::CleanupReport, with_model: bool) -> String {
    let named = |n: &storage::NamedRef| format!("{} ({}) [{}]", n.name, n.entity_type, n.id);
    let fact = |f: &storage::FactRef| format!("{} -[{}]-> {}: {} (since {}, last confirmed {}) [edge {}]", f.source, f.relation_type, f.target, f.fact, day(&f.since), day(&f.last_confirmed), f.id);
    let mut out = format!("# Cleanup report for group {group_id}\n");
    let mut section = |title: &str, hint: &str, lines: Vec<String>| {
        out.push_str(&format!("\n## {title} ({})\n", lines.len()));
        if lines.is_empty() {
            out.push_str("None.\n");
        } else {
            out.push_str(&format!("Action: {hint}\n"));
            for line in lines.iter().take(50) {
                out.push_str(&format!("- {line}\n"));
            }
            if lines.len() > 50 {
                out.push_str(&format!("- … {} more (format=json for all)\n", lines.len() - 50));
            }
        }
    };
    section("Same name, several entities", "if they are the same thing, memory_merge(winner_id, loser_id); undo with memory_undo_merge",
        report.same_name.iter().map(|g| g.iter().map(named).collect::<Vec<_>>().join("  =  ")).collect());
    if with_model {
        section("Very similar meaning (possible duplicates)", "check, then memory_merge if they are the same",
            report.similar.iter().map(|(a, b, s)| format!("{}  ~  {}  (similarity {:.2})", named(a), named(b), s)).collect());
    }
    section("Repeated facts", "keep one; memory_invalidate the others",
        report.duplicate_facts.iter().map(|g| g.iter().map(|f| f.id.clone()).collect::<Vec<_>>().join(", ") + " | " + &g[0].fact).collect());
    section("Conflicting current facts", "decide which is true; memory_supersede or memory_invalidate the rest",
        report.conflicting_facts.iter().map(|g| g.iter().map(fact).collect::<Vec<_>>().join("\n    vs ")).collect());
    section("Needs review (contradiction check)", "resolve with memory_supersede or memory_invalidate", report.needs_review.iter().map(fact).collect());
    section("Closed but still open", "memory_invalidate the todo/bug edge", report.closed_but_open.iter().map(fact).collect());
    section(&format!("Open todos/bugs not confirmed for {} days", report.stale_days), "still open? memory_confirm it; done? memory_close_item", report.old_open_items.iter().map(fact).collect());
    section(&format!("Feature status not confirmed for {} days", report.stale_days), "check the code: memory_confirm if still true, memory_set_status if it changed", report.stale_status.iter().map(fact).collect());
    section("Orphans (no current facts)", "link them (memory_upsert_edge) or leave them", report.orphans.iter().map(named).collect());
    out
}

async fn merge(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let group_id = group(state, args).await?;
    let winner = required_str(args, "winner_id")?;
    let loser = required_str(args, "loser_id")?;
    for id in [winner, loser] {
        let entity = storage::entity_view(&state.pool, id).await?.ok_or(ApiError::NotFound)?;
        if entity.group_id != group_id {
            return Err(ApiError::BadRequest(format!("{id} is not in group {group_id}")));
        }
    }
    let request = graph_core::MergeRequest::try_new(
        GroupId::new(&group_id).map_err(bad)?,
        EntityId::new(winner).map_err(bad)?,
        EntityId::new(loser).map_err(bad)?,
        optional_str(args, "actor").unwrap_or("mcp"),
    )
    .map_err(bad)?;
    let merge_id = state.resolver.merge(request).await.map_err(resolver_error)?;
    Ok(ToolOutput::json(json!({ "merge_id": merge_id.as_str(), "winner_id": winner, "loser_id": loser,
        "note": "Facts and aliases moved to the winner; the loser is kept as merged. Undo with memory_undo_merge." })))
}

async fn undo_merge(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let merge_id = graph_core::MergeId::new(required_str(args, "merge_id")?).map_err(bad)?;
    state.resolver.undo(&merge_id).await.map_err(resolver_error)?;
    Ok(ToolOutput::json(json!({ "merge_id": merge_id.as_str(), "undone": true })))
}

fn resolver_error(err: graph_core::ResolverError) -> ApiError {
    match err {
        graph_core::ResolverError::Storage(err) => err.into(),
        graph_core::ResolverError::Rejected(message) => ApiError::BadRequest(message),
    }
}

async fn list_groups(state: &AppState) -> Result<ToolOutput, ApiError> {
    let allowed = &state.config.allowed_group_ids;
    let who = principal()?;
    let rows = if who.legacy {
        storage::list_groups(&state.pool).await?
    } else {
        storage::list_groups_for(&state.pool, &who.id, who.is_admin).await?
    };
    let rows: Vec<_> = rows
        .into_iter()
        .filter(|g| crate::auth::check_group(allowed, &g.id).is_ok())
        .collect();
    Ok(ToolOutput::json(json!({ "groups": rows, "default": crate::auth::default_group(allowed),
        "any_group_allowed": allowed.iter().any(|g| g == "*") })))
}

async fn move_to_group(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    if args.get("confirm").and_then(Value::as_bool) != Some(true) {
        return Err(ApiError::BadRequest("move requires confirm=true".into()));
    }
    let from = required_str(args, "from_group")?;
    let to = required_str(args, "to_group")?;
    allow_group(state, from).await?;
    allow_group(state, to).await?;
    let list = |key: &str| -> Result<Vec<String>, ApiError> {
        serde_json::from_value(args.get(key).cloned().unwrap_or(json!([])))
            .map_err(|_| ApiError::BadRequest(format!("{key} must be a list of ids")))
    };
    let result = storage::move_to_group(&state.pool, from, to, &list("entity_ids")?, &list("episode_ids")?, &now_text()?).await?;
    Ok(ToolOutput::json(serde_json::to_value(result).map_err(bad)?))
}

/// Reciprocal rank fusion of several keyword result lists (scores replaced by RRF).
fn fuse_lists(lists: Vec<Vec<storage::SearchItem>>, limit: usize) -> Vec<storage::SearchItem> {
    let mut merged: Vec<(String, f64, storage::SearchItem)> = Vec::new();
    for (weight, list) in lists.into_iter().enumerate().map(|(i, l)| (if i == 0 { 1.0 } else { 0.8 }, l)) {
        for (rank, mut hit) in list.into_iter().enumerate() {
            let key = format!("{}:{}", hit.kind, hit.id);
            let score = weight / (60.0 + rank as f64 + 1.0);
            match merged.iter_mut().find(|row| row.0 == key) {
                Some(row) => row.1 += score,
                None => {
                    hit.score = 0.0;
                    merged.push((key, score, hit));
                }
            }
        }
    }
    merged.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    merged
        .into_iter()
        .take(limit)
        .map(|(_, score, mut hit)| {
            hit.score = score;
            hit
        })
        .collect()
}

fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let trimmed = out.trim_end_matches('-');
    trimmed.chars().take(48).collect()
}

fn stamp_id() -> Result<String, ApiError> {
    Ok(now_text()?.replace(['-', ':'], "").trim_end_matches('Z').to_lowercase())
}

/// Turn one JSON op into a storage op. Times are normalized; episodes get their hash.
fn parse_op(group_id: &str, raw: &Value, now: &str) -> Result<storage::BatchOp, ApiError> {
    let text = |key: &str| optional_str(raw, key).map(str::to_owned);
    let need = |key: &str| text(key).ok_or_else(|| ApiError::BadRequest(format!("{key} is required")));
    let time = |key: &str| -> Result<Option<String>, ApiError> { optional_str(raw, key).map(normalize_time).transpose() };
    Ok(match optional_str(raw, "op").unwrap_or("") {
        "entity" | "upsert_entity" => storage::BatchOp::Entity {
            id: need("id")?, name: need("name")?, entity_type: need("entity_type")?, summary: text("summary"),
        },
        "edge" | "upsert_edge" => storage::BatchOp::Edge {
            id: need("id")?, source_id: need("source_id")?, target_id: need("target_id")?,
            relation_type: need("relation_type")?, fact: need("fact")?, valid_at: time("valid_at")?, invalid_at: time("invalid_at")?,
        },
        "supersede" => storage::BatchOp::Supersede {
            old_edge_id: need("old_edge_id")?, new_edge_id: need("new_edge_id")?, fact: need("fact")?,
            at: time("at")?.unwrap_or_else(|| now.to_owned()),
            source_id: text("source_id"), target_id: text("target_id"), relation_type: text("relation_type"),
        },
        "invalidate" => storage::BatchOp::Invalidate { id: need("id")?, at: time("at")?.unwrap_or_else(|| now.to_owned()) },
        "confirm" => storage::BatchOp::Confirm { edge_id: need("id")? },
        "episode" | "ingest" => {
            let content = need("content")?;
            let source_type = text("source_type").unwrap_or_else(|| "note".into());
            let reference = parse_time(&time("reference_time")?.unwrap_or_else(|| now.to_owned()))?
                .to_rfc3339()
                .map_err(bad)?;
            let preimage = graph_core::episode_hash_preimage(&graph_core::EpisodePreimage {
                group_id, source_type: &source_type, reference_time: &reference, content: &content,
            });
            storage::BatchOp::Episode {
                id: need("id")?, source_type, content, content_hash: *blake3::hash(&preimage).as_bytes(), reference_time: reference,
            }
        }
        other => return Err(ApiError::BadRequest(format!(
            "unknown op {other:?}; use entity, edge, supersede, invalidate, confirm, or episode"))),
    })
}

async fn run_batch(state: &AppState, group_id: &str, ops: Vec<storage::BatchOp>) -> Result<Vec<storage::OpResult>, ApiError> {
    Ok(storage::apply_batch(&state.pool, group_id, ops, &now_text()?).await?)
}

async fn batch(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let group_id = group(state, args).await?;
    let now = now_text()?;
    let raw = args.get("ops").and_then(Value::as_array).ok_or_else(|| ApiError::BadRequest("ops must be a list".into()))?;
    let ops = raw
        .iter()
        .enumerate()
        .map(|(index, op)| parse_op(&group_id, op, &now).map_err(|err| ApiError::BadRequest(format!("op {index}: {err}"))))
        .collect::<Result<Vec<_>, _>>()?;
    let results = run_batch(state, &group_id, ops).await?;
    Ok(with_warnings(json!({ "group_id": group_id, "applied": results.len(), "results": results }), &results, Vec::new()))
}

async fn add_module(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let group_id = group(state, args).await?;
    let project_id = required_str(args, "project_id")?;
    let name = required_str(args, "name")?;
    let id = optional_str(args, "id").map(str::to_owned).unwrap_or_else(|| format!("{group_id}.mod.{}", slug(name)));
    let mut ops = ensure_project(state, &group_id, project_id).await?;
    let project_created = !ops.is_empty();
    let layout = project_layout(state, project_id).await?.map(|(layout, _)| layout);
    let layout_warnings = module_layout_warnings(project_id, layout.as_ref(), name);
    ops.extend([
        storage::BatchOp::Entity { id: id.clone(), name: name.to_owned(), entity_type: "module".into(), summary: optional_str(args, "summary").map(str::to_owned) },
        storage::BatchOp::Edge { id: format!("{id}.in"), source_id: project_id.to_owned(), target_id: id.clone(),
            relation_type: "has_module".into(), fact: format!("{project_id} has module {name}."), valid_at: None, invalid_at: None },
    ]);
    let results = run_batch(state, &group_id, ops).await?;
    Ok(with_warnings(json!({ "module_id": id, "group_id": group_id, "project_created": project_created, "results": results }), &results, layout_warnings))
}

async fn add_feature(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let group_id = group(state, args).await?;
    let module_id = required_str(args, "module_id")?;
    let name = required_str(args, "name")?;
    let status = required_str(args, "status")?;
    let id = optional_str(args, "id").map(str::to_owned).unwrap_or_else(|| format!("{group_id}.feat.{}", slug(name)));
    match storage::entity_view(&state.pool, module_id).await? {
        None => return Err(ApiError::BadRequest(format!(
            "module \"{module_id}\" does not exist in group {group_id}. Create it with memory_add_module(project_id, name), or fix module_id"))),
        Some(module) if module.group_id != group_id => return Err(ApiError::BadRequest(format!(
            "module \"{module_id}\" is in group {}, not {group_id}. Pass group_id=\"{}\"", module.group_id, module.group_id))),
        Some(_) => {}
    }
    let layout_warnings = match project_of_module(state, module_id).await? {
        Some(project_id) => {
            let layout = project_layout(state, &project_id).await?.map(|(layout, _)| layout);
            feature_layout_warnings(&project_id, layout.as_ref())
        }
        None => Vec::new(),
    };
    let ops = vec![
        storage::BatchOp::Entity { id: id.clone(), name: name.to_owned(), entity_type: "feature".into(), summary: optional_str(args, "summary").map(str::to_owned) },
        storage::BatchOp::Edge { id: format!("{id}.in"), source_id: module_id.to_owned(), target_id: id.clone(),
            relation_type: "has_feature".into(), fact: format!("{module_id} has feature {name}."), valid_at: None, invalid_at: None },
        storage::BatchOp::Edge { id: format!("{id}.status"), source_id: id.clone(), target_id: module_id.to_owned(),
            relation_type: "status".into(), fact: status.to_owned(), valid_at: None, invalid_at: None },
    ];
    let results = run_batch(state, &group_id, ops).await?;
    Ok(with_warnings(json!({ "feature_id": id, "status_edge_id": format!("{id}.status"), "group_id": group_id, "results": results }), &results, layout_warnings))
}

async fn add_item(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let group_id = group(state, args).await?;
    let project_id = required_str(args, "project_id")?;
    let name = required_str(args, "name")?;
    let (relation, entity_type) = match required_str(args, "kind")? {
        "todo" | "task" => ("todo", "task"),
        "bug" => ("bug", "bug"),
        "decision" => ("decision", "decision"),
        "test" => ("test", "test"),
        other => return Err(ApiError::BadRequest(format!("kind must be todo, bug, decision, or test, not {other}"))),
    };
    // The item hangs from the closest node it belongs to: a feature, else a module,
    // else the project. Hung from a module, it shows under that module in the
    // project context instead of in one long project-wide list.
    let parent_id = optional_str(args, "feature_id").or(optional_str(args, "module_id")).unwrap_or(project_id);
    let fact = optional_str(args, "fact").unwrap_or(name);
    let id = optional_str(args, "id").map(str::to_owned).unwrap_or_else(|| format!("{group_id}.{entity_type}.{}", slug(name)));
    let mut ops = ensure_project(state, &group_id, project_id).await?;
    let project_created = !ops.is_empty();
    let layout = project_layout(state, project_id).await?.map(|(layout, _)| layout);
    let layout_warnings = item_layout_warnings(project_id, layout.as_ref(), parent_id == project_id);
    ops.extend([
        storage::BatchOp::Entity { id: id.clone(), name: name.to_owned(), entity_type: entity_type.into(),
            summary: Some(optional_str(args, "summary").unwrap_or(fact).to_owned()) },
        storage::BatchOp::Edge { id: format!("{id}.link"), source_id: parent_id.to_owned(), target_id: id.clone(),
            relation_type: relation.into(), fact: fact.to_owned(), valid_at: None, invalid_at: None },
    ]);
    let results = run_batch(state, &group_id, ops).await?;
    Ok(with_warnings(json!({ "item_id": id, "edge_id": format!("{id}.link"), "parent_id": parent_id, "group_id": group_id, "project_created": project_created, "results": results }), &results, layout_warnings))
}

async fn set_status(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let group_id = group(state, args).await?;
    let feature_id = required_str(args, "feature_id")?;
    let status = required_str(args, "status")?;
    let at = optional_str(args, "at").map(normalize_time).transpose()?.unwrap_or(now_text()?);
    let new_id = format!("{feature_id}.status.{}", stamp_id()?);
    let op = match storage::current_status_edge(&state.pool, feature_id).await? {
        Some((old, _)) => storage::BatchOp::Supersede {
            old_edge_id: old, new_edge_id: new_id.clone(), fact: status.to_owned(), at,
            source_id: None, target_id: None, relation_type: None,
        },
        None => {
            let module: Option<String> = storage::facts_at(&state.pool, feature_id, &now_text()?, false)
                .await?
                .into_iter()
                .find(|fact| fact.relation_type == "has_feature" && fact.target_id == feature_id)
                .map(|fact| fact.source_id);
            let module = module.ok_or_else(|| ApiError::BadRequest(format!("{feature_id} has no module; use memory_add_feature")))?;
            storage::BatchOp::Edge { id: new_id.clone(), source_id: feature_id.to_owned(), target_id: module,
                relation_type: "status".into(), fact: status.to_owned(), valid_at: Some(at), invalid_at: None }
        }
    };
    let results = run_batch(state, &group_id, vec![op]).await?;
    Ok(ToolOutput::json(json!({ "status_edge_id": new_id, "results": results })))
}

async fn close_item(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let group_id = group(state, args).await?;
    let id = required_str(args, "id")?;
    let outcome = required_str(args, "outcome")?;
    let entity = storage::entity_view(&state.pool, id).await?.ok_or(ApiError::NotFound)?;
    let links = storage::open_links_to(&state.pool, id).await?;
    let now = now_text()?;
    let mut ops = vec![storage::BatchOp::Entity {
        id: id.to_owned(), name: entity.name.clone(), entity_type: entity.entity_type.clone(),
        summary: Some(format!("Closed {}: {outcome}", day(&now))),
    }];
    ops.extend(links.iter().map(|link| storage::BatchOp::Invalidate { id: link.clone(), at: now.clone() }));
    let results = run_batch(state, &group_id, ops).await?;
    Ok(ToolOutput::json(json!({ "closed": id, "links_ended": links, "results": results })))
}

async fn confirm(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let group_id = group(state, args).await?;
    let mut ids: Vec<String> = args
        .get("edge_ids")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default();
    if let Some(entity_id) = optional_str(args, "entity_id") {
        ids.extend(storage::current_edges_of(&state.pool, entity_id).await?);
    }
    if ids.is_empty() {
        return Err(ApiError::BadRequest("give edge_ids or entity_id".into()));
    }
    ids.sort();
    ids.dedup();
    let results = run_batch(state, &group_id, ids.into_iter().map(|edge_id| storage::BatchOp::Confirm { edge_id }).collect()).await?;
    Ok(ToolOutput::json(json!({ "confirmed": results.len(), "at": now_text()? })))
}

async fn link_folder(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let folder = required_str(args, "folder")?;
    let project_id = required_str(args, "project_id")?;
    let group_id = match optional_str(args, "group_id") {
        Some(id) => id.to_owned(),
        None => storage::item_group(&state.pool, project_id).await?.unwrap_or_else(|| project_id.to_owned()),
    };
    allow_group(state, &group_id).await?;
    let key = storage::link_folder(&state.pool, &folder_user()?, folder, project_id, &group_id, &now_text()?).await?;
    Ok(ToolOutput::json(json!({ "folder_key": key, "project_id": project_id, "group_id": group_id })))
}

async fn resolve_folder(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    match optional_str(args, "folder") {
        Some(folder) => {
            let found = storage::resolve_folder(&state.pool, &folder_user()?, folder).await?;
            if let Some((linked, project_id, group_id)) = found {
                if allow_group(state, &group_id).await.is_ok() {
                    return Ok(ToolOutput::json(json!({ "found": true, "folder": linked, "project_id": project_id, "group_id": group_id })));
                }
            }
            Ok(ToolOutput::json(json!({ "found": false, "folder_key": storage::folder_key(folder) })))
        }
        None => {
            let mut rows = Vec::new();
            for (folder, project_id, group_id) in storage::list_folders(&state.pool, &folder_user()?).await? {
                if allow_group(state, &group_id).await.is_ok() {
                    rows.push(json!({ "folder": folder, "project_id": project_id, "group_id": group_id }));
                }
            }
            Ok(ToolOutput::json(json!({ "folders": rows })))
        }
    }
}

/// A read by id that names a group must find the item in that group. Without this an
/// AI could pass its own project's group and still read another project's item.
fn same_group(args: &Value, item_group: &str) -> Result<(), ApiError> {
    match optional_str(args, "group_id") {
        Some(asked) if asked != item_group => Err(ApiError::BadRequest(format!(
            "that item is in group {item_group}, not {asked}; pass group_id=\"{item_group}\" to read it"
        ))),
        _ => Ok(()),
    }
}

/// Whose folder links: the account, or '' for the legacy single token.
fn folder_user() -> Result<String, ApiError> {
    let who = principal()?;
    Ok(if who.legacy { String::new() } else { who.id })
}

async fn delete(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let group_id = group(state, args).await?;
    let kind = optional_str(args, "kind").unwrap_or("entity");
    let id = required_str(args, "id")?;
    if args.get("confirm").and_then(Value::as_bool) != Some(true) {
        return Err(ApiError::BadRequest(
            "pass confirm=true: this removes it for good, history included. To end a fact and keep its history use memory_invalidate".into(),
        ));
    }
    let who = principal()?;
    let result = storage::delete_item(&state.pool, &group_id, kind, id, &who.id, &now_text()?).await?;
    Ok(ToolOutput::json(json!({ "deleted": result, "group_id": group_id })))
}

async fn suggest(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let group_id = group(state, args).await?;
    let text = match (optional_str(args, "text"), optional_str(args, "episode_id")) {
        (Some(text), _) => text.to_owned(),
        (None, Some(id)) => {
            let episode = state.episodes.get(&EpisodeId::new(id).map_err(bad)?).await?.ok_or(ApiError::NotFound)?;
            allow_group(state, episode.group_id.as_str()).await?;
    same_group(args, episode.group_id.as_str())?;
            episode.content
        }
        _ => return Err(ApiError::BadRequest("give text or episode_id".into())),
    };
    let found = storage::suggest(&state.pool, &group_id, &text).await?;
    let mut value = serde_json::to_value(&found).map_err(bad)?;
    if let Some(map) = value.as_object_mut() {
        map.insert("group_id".into(), json!(group_id));
        map.insert("next".into(), json!(
            "Check each suggestion against the text. Write the ones that are right in one memory_batch (or memory_add_feature / memory_add_item / memory_set_status). Nothing was written yet."));
    }
    Ok(ToolOutput::json(value))
}

/// The project ops to add before linking to `project_id`: none when it exists in this group;
/// a project entity when it is missing and its id is the group id (the naming rule);
/// otherwise an error that says what is wrong.
async fn ensure_project(state: &AppState, group_id: &str, project_id: &str) -> Result<Vec<storage::BatchOp>, ApiError> {
    match storage::entity_view(&state.pool, project_id).await? {
        Some(entity) if entity.group_id == group_id => Ok(Vec::new()),
        Some(entity) => Err(ApiError::BadRequest(format!(
            "project \"{project_id}\" is in group {}, not {group_id}. Pass group_id=\"{}\"", entity.group_id, entity.group_id))),
        None if project_id == group_id => Ok(vec![storage::BatchOp::Entity {
            id: project_id.to_owned(), name: project_id.to_owned(), entity_type: "project".into(), summary: None,
        }]),
        None => Err(ApiError::BadRequest(format!(
            "project \"{project_id}\" does not exist in group {group_id}. Create it with memory_upsert_entity(id=\"{project_id}\", \
             entity_type=\"project\", group_id=\"{group_id}\"), or fix project_id / group_id"))),
    }
}

// ---------- project layout ----------
//
// A project's layout is one fact: an edge `uses_layout` from the project to the
// entity `<project>.layout`, with a fact like "layout=tree; modules=Frontend, Backend".
// Changing it supersedes that edge, so the old layout stays in history. The
// context shows the layout on top, and the add_* helpers warn when a write
// does not fit it. All of this is plain rules; nothing here calls a model.

const RELATION_USES_LAYOUT: &str = "uses_layout";

#[derive(Debug, Clone, PartialEq)]
struct Layout {
    kind: String,
    modules: Vec<String>,
}

fn layout_fact(kind: &str, modules: &[String]) -> String {
    format!("layout={kind}; modules={}", modules.join(", "))
}

fn parse_layout(fact: &str) -> Layout {
    let mut layout = Layout { kind: "tree".into(), modules: Vec::new() };
    for part in fact.split(';') {
        let part = part.trim();
        if let Some(kind) = part.strip_prefix("layout=") {
            layout.kind = kind.trim().to_owned();
        } else if let Some(list) = part.strip_prefix("modules=") {
            layout.modules = list.split(',').map(|m| m.trim().to_owned()).filter(|m| !m.is_empty()).collect();
        }
    }
    layout
}

/// The layout in a list of facts (the project's own outgoing facts).
fn layout_in(facts: &[FactView]) -> Option<(Layout, String)> {
    facts
        .iter()
        .find(|fact| fact.relation_type == RELATION_USES_LAYOUT)
        .map(|fact| (parse_layout(&fact.fact), fact.id.clone()))
}

async fn project_layout(state: &AppState, project_id: &str) -> Result<Option<(Layout, String)>, ApiError> {
    let facts = storage::facts_at(&state.pool, project_id, &now_text()?, true).await?;
    Ok(layout_in(&facts))
}

/// The project a module hangs from, through its current has_module edge.
async fn project_of_module(state: &AppState, module_id: &str) -> Result<Option<String>, ApiError> {
    Ok(storage::facts_at(&state.pool, module_id, &now_text()?, false)
        .await?
        .into_iter()
        .find(|fact| fact.relation_type == "has_module" && fact.target_id == module_id)
        .map(|fact| fact.source_id))
}

fn same_name(left: &str, right: &str) -> bool {
    let norm = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    norm(left) == norm(right) || (!slug(left).is_empty() && slug(left) == slug(right))
}

/// The line on top of the project context that tells every session how to file things.
fn layout_line(layout: Option<&Layout>) -> String {
    match layout {
        None => "Layout: not set. Before adding modules, ask the user how to organise this project and call \
                 memory_set_layout once (recommended: layout=\"tree\"). Every later session follows it.\n"
            .into(),
        Some(layout) if layout.kind == "flat" => "Layout: flat. Todos, bugs, decisions and tests hang on the project \
                 (memory_add_item without module_id or feature_id). Do not add modules or features.\n"
            .into(),
        Some(layout) => {
            let modules = if layout.modules.is_empty() {
                "any (none fixed)".to_owned()
            } else {
                layout.modules.join(", ")
            };
            format!(
                "Layout: tree (project -> module -> feature -> test/bug/decision/todo). Modules: {modules}. \
                 Put each feature under one of these modules and each item on a feature (or module). \
                 Link parts across modules with memory_upsert_edge (calls, depends_on).\n"
            )
        }
    }
}

fn no_layout_warning(project_id: &str) -> String {
    format!(
        "project {project_id} has no layout yet: ask the user and call memory_set_layout(project_id=\"{project_id}\", \
         layout=\"tree\", modules=[...]) so every session files things the same way"
    )
}

/// Warnings for a new module under a project with this layout.
fn module_layout_warnings(project_id: &str, layout: Option<&Layout>, name: &str) -> Vec<String> {
    match layout {
        None => vec![no_layout_warning(project_id)],
        Some(layout) if layout.kind == "flat" => vec![format!(
            "project {project_id} uses layout=flat: modules are not used there. Hang items on the project, or change the layout with memory_set_layout"
        )],
        Some(layout) if !layout.modules.is_empty() && !layout.modules.iter().any(|m| same_name(m, name)) => vec![format!(
            "module \"{name}\" is not in the layout of {project_id} (modules: {}). Use one of those, or if this module is really new, add it with memory_set_layout",
            layout.modules.join(", ")
        )],
        Some(_) => Vec::new(),
    }
}

/// Warnings for a new feature under a project with this layout.
fn feature_layout_warnings(project_id: &str, layout: Option<&Layout>) -> Vec<String> {
    match layout {
        None => vec![no_layout_warning(project_id)],
        Some(layout) if layout.kind == "flat" => vec![format!(
            "project {project_id} uses layout=flat: features are not used there. Hang items on the project, or change the layout with memory_set_layout"
        )],
        Some(_) => Vec::new(),
    }
}

/// Warnings for a new item; `on_project` is true when it hangs on the project itself.
fn item_layout_warnings(project_id: &str, layout: Option<&Layout>, on_project: bool) -> Vec<String> {
    match layout {
        None => vec![no_layout_warning(project_id)],
        Some(layout) if layout.kind == "flat" && !on_project => vec![format!(
            "project {project_id} uses layout=flat: items hang on the project, so leave out module_id and feature_id"
        )],
        Some(layout) if layout.kind != "flat" && on_project => vec![format!(
            "project {project_id} uses layout=tree: hang this item on a feature or module (pass feature_id or module_id) so it shows where it belongs"
        )],
        Some(_) => Vec::new(),
    }
}

async fn set_layout(state: &AppState, args: &Value) -> Result<ToolOutput, ApiError> {
    let group_id = group(state, args).await?;
    let project_id = required_str(args, "project_id")?;
    let kind = optional_str(args, "layout").unwrap_or("tree");
    if kind != "tree" && kind != "flat" {
        return Err(ApiError::BadRequest(format!("layout must be tree (recommended) or flat, not {kind}")));
    }
    let mut modules: Vec<String> = Vec::new();
    if let Some(list) = args.get("modules") {
        let list = list.as_array().ok_or_else(|| ApiError::BadRequest("modules must be a list of names".into()))?;
        for name in list {
            let name = name.as_str().map(str::trim).unwrap_or_default();
            if name.is_empty() || name.contains([',', ';', '=']) {
                return Err(ApiError::BadRequest(format!("module name {name:?} must not be empty or contain , ; =")));
            }
            if !modules.iter().any(|known| same_name(known, name)) {
                modules.push(name.to_owned());
            }
        }
    }
    if kind == "flat" && !modules.is_empty() {
        return Err(ApiError::BadRequest("layout=flat has no modules; leave modules out".into()));
    }
    let fact = layout_fact(kind, &modules);
    let mut ops = ensure_project(state, &group_id, project_id).await?;
    let project_created = !ops.is_empty();
    let layout_id = format!("{project_id}.layout");
    let edge_id = match project_layout(state, project_id).await? {
        Some((current, _)) if current == parse_layout(&fact) => {
            return Ok(ToolOutput::json(json!({ "project_id": project_id, "group_id": group_id, "layout": fact, "changed": false })));
        }
        Some((_, old_edge)) => {
            let new_edge = format!("{layout_id}.{}", stamp_id()?);
            ops.push(storage::BatchOp::Supersede {
                old_edge_id: old_edge, new_edge_id: new_edge.clone(), fact: fact.clone(), at: now_text()?,
                source_id: None, target_id: None, relation_type: None,
            });
            new_edge
        }
        None => {
            let new_edge = format!("{layout_id}.in");
            ops.push(storage::BatchOp::Entity {
                id: layout_id.clone(), name: format!("{project_id} layout"), entity_type: "layout".into(),
                summary: Some("How this project's memory is organised; the current uses_layout fact holds it.".into()),
            });
            ops.push(storage::BatchOp::Edge {
                id: new_edge.clone(), source_id: project_id.to_owned(), target_id: layout_id.clone(),
                relation_type: RELATION_USES_LAYOUT.into(), fact: fact.clone(), valid_at: None, invalid_at: None,
            });
            new_edge
        }
    };
    // Create the named modules that do not exist yet, so the first setup is one call.
    let existing: Vec<FactView> = storage::facts_at(&state.pool, project_id, &now_text()?, true)
        .await?
        .into_iter()
        .filter(|fact| fact.relation_type == "has_module")
        .collect();
    let mut created = Vec::new();
    for name in &modules {
        if existing.iter().any(|fact| same_name(&fact.target_name, name)) {
            continue;
        }
        let id = format!("{group_id}.mod.{}", slug(name));
        ops.push(storage::BatchOp::Entity { id: id.clone(), name: name.clone(), entity_type: "module".into(), summary: None });
        ops.push(storage::BatchOp::Edge {
            id: format!("{id}.in"), source_id: project_id.to_owned(), target_id: id.clone(),
            relation_type: "has_module".into(), fact: format!("{project_id} has module {name}."), valid_at: None, invalid_at: None,
        });
        created.push(id);
    }
    let results = run_batch(state, &group_id, ops).await?;
    Ok(with_warnings(
        json!({
            "project_id": project_id, "group_id": group_id, "layout": fact, "layout_edge_id": edge_id,
            "changed": true, "project_created": project_created, "modules_created": created, "results": results,
        }),
        &results,
        Vec::new(),
    ))
}

fn duplicate_warning(new_id: &str, other: &storage::DuplicateRef) -> String {
    format!(
        "{new_id} has the same name as existing {} [{}] ({}). If they are the same thing, use the existing id or memory_merge.",
        other.name, other.id, other.entity_type
    )
}

/// Add a `warnings` list to a write's output when a new entity looks like a duplicate,
/// or when `extra` has warnings (such as a write that does not fit the project layout).
fn with_warnings(mut out: Value, results: &[storage::OpResult], extra: Vec<String>) -> ToolOutput {
    let mut warnings = extra;
    warnings.extend(
        results
            .iter()
            .flat_map(|result| result.possible_duplicates.iter().map(|other| duplicate_warning(&result.id, other))),
    );
    if !warnings.is_empty() {
        out["warnings"] = json!(warnings);
    }
    ToolOutput::json(out)
}

// ---------- rendering ----------

/// One project as a readable page: no edge ids, grouped by kind.
fn render_markdown(context: &ProjectContext) -> String {
    let root = &context.root;
    let mut out = format!("\n## {}\n\n", root.entity.name);
    if let Some(summary) = root.entity.summary.as_deref() {
        out.push_str(&format!("{summary}\n"));
    }
    if !root.children.is_empty() {
        out.push_str("\n### Modules\n");
    }
    for module in &root.children {
        out.push_str(&format!("\n#### {}\n\n", module.entity.name));
        if let Some(summary) = module.entity.summary.as_deref() {
            out.push_str(&format!("{summary}\n\n"));
        }
        for fact in &module.facts {
            out.push_str(&format!("- {}: {} (since {})\n", fact.relation_type, fact.fact, since(fact)));
        }
        for feature in &module.children {
            let status = feature.facts.iter().find(|fact| fact.relation_type == "status");
            let state = status
                .map(|fact| format!("{} (since {})", fact.fact, since(fact)))
                .unwrap_or_else(|| "no status".into());
            out.push_str(&format!("- **{}**: {state}\n", feature.entity.name));
            let summary = feature.entity.summary.as_deref().filter(|summary| status.is_none_or(|fact| !same_text(&fact.fact, summary)));
            if let Some(summary) = summary {
                out.push_str(&format!("  {summary}\n"));
            }
            for fact in feature.facts.iter().filter(|fact| fact.relation_type != "status") {
                out.push_str(&format!("  - {}: {}\n", fact.relation_type, fact.fact));
            }
        }
    }
    let sections = [("todo", "Open todos"), ("bug", "Open bugs"), ("decision", "Decisions"), ("prefers", "Preferences")];
    for (relation, title) in sections {
        let facts: Vec<&FactView> = root.facts.iter().filter(|fact| fact.relation_type == relation).collect();
        if !facts.is_empty() {
            out.push_str(&format!("\n### {title}\n\n"));
            for fact in facts {
                out.push_str(&markdown_fact(fact));
            }
        }
    }
    let other: Vec<&FactView> = root
        .facts
        .iter()
        .filter(|fact| !sections.iter().any(|(relation, _)| *relation == fact.relation_type))
        .collect();
    if !other.is_empty() {
        out.push_str("\n### Other facts\n\n");
        for fact in other {
            out.push_str(&markdown_fact(fact));
        }
    }
    if context.truncated {
        out.push_str("\n(truncated: more than 500 nodes)\n");
    }
    out
}

fn since(fact: &FactView) -> &str {
    day(fact.valid_at.as_deref().unwrap_or(&fact.created_at))
}

fn markdown_fact(fact: &FactView) -> String {
    let by = fact.created_by.as_deref().map(|id| format!(" by {id}")).unwrap_or_default();
    let mut line = format!("- **{}**: {} (since {}{by})\n", fact.target_name, fact.fact, since(fact));
    if let Some(summary) = fact.target_summary.as_deref().filter(|summary| !same_text(summary, &fact.fact)) {
        line.push_str(&format!("  {summary}\n"));
    }
    line
}


fn render_context(context: &ProjectContext) -> String {
    let root = &context.root;
    let mut out = format!(
        "# Project: {} [{}]\nGroup: {} (pass group_id=\"{}\" when writing)\nAs of: {}\n",
        root.entity.name, root.entity.id, root.entity.group_id, root.entity.group_id, context.as_of
    );
    if let Some(known) = context.known_at.as_deref() {
        out.push_str(&format!("Known at: {known} (only what the vault had recorded by then)\n"));
    }
    out.push_str(&layout_line(layout_in(&root.facts).map(|(layout, _)| layout).as_ref()));
    if let Some(summary) = root.entity.summary.as_deref() {
        out.push_str(&format!("{summary}\n"));
    }
    let project_facts: Vec<&FactView> =
        root.facts.iter().filter(|fact| fact.relation_type != RELATION_USES_LAYOUT).collect();
    if !project_facts.is_empty() {
        out.push_str("\n## Project facts\n");
        for fact in project_facts {
            out.push_str(&render_fact(fact, true));
        }
    }
    for module in &root.children {
        render_node(&mut out, module, "##", "Module");
        for feature in &module.children {
            render_node(&mut out, feature, "###", "Feature");
        }
    }
    if root.children.is_empty() {
        out.push_str("\n(no modules yet: add them with memory_set_layout or memory_add_module)\n");
    }
    if context.truncated {
        out.push_str("\n(truncated: more than 500 nodes)\n");
    }
    out
}

fn render_node(out: &mut String, node: &ContextNode, heading: &str, label: &str) {
    out.push_str(&format!(
        "\n{heading} {label}: {} [{}]\n",
        node.entity.name, node.entity.id
    ));
    if let Some(summary) = node.entity.summary.as_deref() {
        // Skip the summary when a fact already says the same thing.
        if !node.facts.iter().any(|fact| same_text(&fact.fact, summary)) {
            out.push_str(&format!("{summary}\n"));
        }
    }
    for fact in &node.facts {
        out.push_str(&render_fact(fact, false));
    }
}

/// True when one text repeats the other (ignoring case, spacing, and trailing dots).
fn same_text(left: &str, right: &str) -> bool {
    let clean = |text: &str| {
        text.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .trim_end_matches('.')
            .to_lowercase()
    };
    let (left, right) = (clean(left), clean(right));
    !left.is_empty() && !right.is_empty() && (left.contains(&right) || right.contains(&left))
}

/// Date only (YYYY-MM-DD); the full time is in the JSON form.
fn day(stamp: &str) -> &str {
    stamp.get(..10).unwrap_or(stamp)
}

fn render_fact(fact: &FactView, with_target: bool) -> String {
    let since = day(fact.valid_at.as_deref().unwrap_or(&fact.created_at));
    let review = if fact.status == "needs_review" {
        " NEEDS REVIEW"
    } else {
        ""
    };
    let mut line = if with_target {
        format!(
            "- {} -> {} ({}): {} (since {}){} [edge {}]\n",
            fact.relation_type, fact.target_name, fact.target_type, fact.fact, since, review, fact.id
        )
    } else {
        format!(
            "- {}: {} (since {}){} [edge {}]\n",
            fact.relation_type, fact.fact, since, review, fact.id
        )
    };
    if with_target {
        if let Some(summary) = fact
            .target_summary
            .as_deref()
            .filter(|summary| !same_text(summary, &fact.fact))
        {
            line.push_str(&format!("  {} [{}]: {}\n", fact.target_name, fact.target_id, summary));
        }
    }
    line
}

// ---------- tool schemas ----------

/// Tools that write text, and so can be asked to keep a secret.
const SECRET_WRITE_TOOLS: [&str; 9] = [
    "memory_ingest", "memory_upsert_entity", "memory_upsert_edge", "memory_supersede", "memory_batch",
    "memory_add_module", "memory_add_feature", "memory_add_item", "memory_set_status",
];

fn tool_definitions() -> Value {
    let mut tools = tool_definitions_base();
    if let Some(list) = tools.as_array_mut() {
        for tool in list {
            let writes = tool.get("name").and_then(Value::as_str).is_some_and(|name| SECRET_WRITE_TOOLS.contains(&name));
            if let (true, Some(props)) = (writes, tool.pointer_mut("/inputSchema/properties").and_then(Value::as_object_mut)) {
                props.insert("allow_secret".into(), json!({
                    "type": "boolean",
                    "description": "Only when the user asked in so many words to save a password, token or key. Default false: secrets are refused.",
                }));
            }
        }
    }
    tools
}

fn tool_definitions_base() -> Value {
    let group = json!({ "type": "string", "description": "Group id (one per project). If omitted: the group of the id you name (e.g. project_id), else \"default\"." });
    let time = |description: &str| json!({ "type": "string", "description": description });
    json!([
        {
            "name": "memory_pc_setup",
            "description": "First call on a new PC. Returns the hook scripts. Save each file into one folder and run python install_user.py. Set RUSTGRAPH_TOKEN in the environment. Do not write the token into a file. Skip when the hooks are already installed.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": { "readOnlyHint": true },
        },
        {
            "name": "memory_project_context",
            "description": "Start here. Returns the project tree (project -> modules -> features) with each node's summary and current facts, including edge ids for later updates. Pass as_of to see what was true at a past date (valid time). Pass known_at to see only what the vault had recorded by that date (record time), so facts backfilled or corrected later are hidden; known_at alone answers 'what did the agent believe on date X'.",
            "inputSchema": { "type": "object", "properties": {
                "project_id": { "type": "string", "description": "Project entity id, e.g. rustgraph" },
                "as_of": time("Optional past date, RFC3339 or YYYY-MM-DD: when the facts were true. Default: known_at, else now."),
                "known_at": time("Optional record date, RFC3339 or YYYY-MM-DD: only facts the vault had recorded by then, and facts ended later still show as open. Default: now."),
                "format": { "type": "string", "enum": ["text", "json"] },
                "group_id": group,
            }, "required": ["project_id"] },
            "annotations": { "readOnlyHint": true },
        },
        {
            "name": "memory_changes_since",
            "description": "Facts added, facts ended, entities changed, and session episodes since a date. Optionally limited to one project's tree.",
            "inputSchema": { "type": "object", "properties": {
                "since": time("RFC3339 or YYYY-MM-DD"),
                "project_id": { "type": "string" },
                "limit": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Newest items per list in text form. Default 50." },
                "format": { "type": "string", "enum": ["text", "json"] },
                "group_id": group,
            }, "required": ["since"] },
            "annotations": { "readOnlyHint": true },
        },
        {
            "name": "memory_search",
            "description": "Keyword search (BM25) over entities, facts, and episodes. Returns kind, id, title, and text for each hit.",
            "inputSchema": { "type": "object", "properties": {
                "q": { "type": "string" },
                "limit": { "type": "integer", "minimum": 1, "maximum": 200 },
                "vector": { "type": "array", "items": { "type": "number" }, "description": "Optional query embedding from the client; turns on meaning search (hybrid with keywords)." },
                "model": { "type": "string", "description": "Embedding model name; required with vector." },
                "include_ended": { "type": "boolean", "description": "Also return facts that have ended (history). Default false." },
                "also": { "type": "array", "items": { "type": "string" }, "description": "Related words or phrases to search too (synonyms, other names, Hindi/English variants), e.g. q='login', also=['authentication','sign in','otp']. This gives meaning search without any model. Up to 8." },
                "group_id": group,
            }, "required": ["q"] },
            "annotations": { "readOnlyHint": true },
        },
        {
            "name": "memory_get_entity",
            "description": "One entity with its summary and every current fact into or out of it.",
            "inputSchema": { "type": "object", "properties": {
                "id": { "type": "string" },
            }, "required": ["id"] },
            "annotations": { "readOnlyHint": true },
        },
        {
            "name": "memory_timeline",
            "description": "Full fact history of an entity, oldest first, including ended facts. With valid_at, only the facts true at that time. With known_at, only as the vault had recorded them by that date (valid_at defaults to known_at).",
            "inputSchema": { "type": "object", "properties": {
                "id": { "type": "string" },
                "valid_at": time("Optional RFC3339 or YYYY-MM-DD: when the facts were true"),
                "known_at": time("Optional RFC3339 or YYYY-MM-DD: what the vault had recorded by then"),
            }, "required": ["id"] },
            "annotations": { "readOnlyHint": true },
        },
        {
            "name": "memory_upsert_entity",
            "description": "Create or update an entity (project, module, feature, decision, todo, bug, person, ...). Same id updates name, type, and summary.",
            "inputSchema": { "type": "object", "properties": {
                "id": { "type": "string" },
                "name": { "type": "string" },
                "entity_type": { "type": "string" },
                "summary": { "type": "string" },
                "group_id": group,
            }, "required": ["id", "name", "entity_type"] },
        },
        {
            "name": "memory_upsert_edge",
            "description": "Create a fact between two existing entities. Use has_module and has_feature for the tree and status for a feature's state. To change an existing fact, use memory_supersede instead.",
            "inputSchema": { "type": "object", "properties": {
                "id": { "type": "string" },
                "source_id": { "type": "string" },
                "target_id": { "type": "string" },
                "relation_type": { "type": "string" },
                "fact": { "type": "string" },
                "valid_at": time("When the fact became true. RFC3339 or YYYY-MM-DD."),
                "invalid_at": time("When it stopped being true, if already known."),
                "group_id": group,
            }, "required": ["id", "source_id", "target_id", "relation_type", "fact"] },
        },
        {
            "name": "memory_supersede",
            "description": "Replace a fact with a new version in one transaction. The old fact is ended at `at` and kept as history; the new fact starts at `at`. Source, target, and relation default to the old edge's.",
            "inputSchema": { "type": "object", "properties": {
                "old_edge_id": { "type": "string" },
                "new_edge_id": { "type": "string", "description": "New unique id, e.g. <old id>-2026-12-01" },
                "fact": { "type": "string" },
                "at": time("When the change happened. Default: now."),
                "source_id": { "type": "string" },
                "target_id": { "type": "string" },
                "relation_type": { "type": "string" },
                "group_id": group,
            }, "required": ["old_edge_id", "new_edge_id", "fact"] },
        },
        {
            "name": "memory_invalidate",
            "description": "End a fact without a replacement. The row stays as history. Requires confirm=true.",
            "inputSchema": { "type": "object", "properties": {
                "id": { "type": "string" },
                "confirm": { "type": "boolean" },
                "invalid_at": time("Default: now"),
                "expired_at": time("Default: now"),
            }, "required": ["id", "confirm"] },
            "annotations": { "destructiveHint": true },
        },
        {
            "name": "memory_ingest",
            "description": "Store a raw episode, such as a session log or note. Same content is stored once.",
            "inputSchema": { "type": "object", "properties": {
                "id": { "type": "string" },
                "content": { "type": "string" },
                "source_type": { "type": "string", "description": "session, note, decision, ... Default: note" },
                "reference_time": time("Default: now"),
                "group_id": group,
            }, "required": ["id", "content"] },
        },
        {
            "name": "memory_get_episode",
            "description": "Read one episode's full content.",
            "inputSchema": { "type": "object", "properties": {
                "id": { "type": "string" },
            }, "required": ["id"] },
            "annotations": { "readOnlyHint": true },
        },
        {
            "name": "memory_embeddings_pending",
            "description": "Items (entities, facts, episodes) that have no embedding for `model` yet or whose text changed. The client embeds `text` and sends the vectors back with memory_embeddings_upsert. The server never runs a model.",
            "inputSchema": { "type": "object", "properties": {
                "model": { "type": "string" },
                "limit": { "type": "integer", "minimum": 1, "maximum": 500 },
                "group_id": group,
            }, "required": ["model"] },
            "annotations": { "readOnlyHint": true },
        },
        {
            "name": "memory_embeddings_upsert",
            "description": "Store client-computed embeddings: items = [{kind, id, text_hash, vector}] (max 500).",
            "inputSchema": { "type": "object", "properties": {
                "model": { "type": "string" },
                "items": { "type": "array", "items": { "type": "object" } },
                "group_id": group,
            }, "required": ["model", "items"] },
        },
        {
            "name": "memory_cleanup_report",
            "description": "Housekeeping report for a group: same-name entities, very similar entities (with model), repeated or conflicting facts, needs-review facts, closed-but-open todos/bugs, old open items, stale feature status, and orphans, each with the tool to fix it.",
            "inputSchema": { "type": "object", "properties": {
                "stale_days": { "type": "integer", "minimum": 1, "maximum": 3650, "description": "Flag todos, bugs, and feature status not confirmed for this many days. Default 14." },
                "model": { "type": "string", "description": "Embedding model, to also find look-alike entities" },
                "format": { "type": "string", "enum": ["text", "json"] },
                "group_id": group,
            } },
            "annotations": { "readOnlyHint": true },
        },
        {
            "name": "memory_merge",
            "description": "Merge two entities that are the same thing. Facts and aliases move to the winner; the loser is kept as merged (audited). Undo with memory_undo_merge.",
            "inputSchema": { "type": "object", "properties": {
                "winner_id": { "type": "string" },
                "loser_id": { "type": "string" },
                "group_id": group,
            }, "required": ["winner_id", "loser_id"] },
        },
        {
            "name": "memory_undo_merge",
            "description": "Undo a merge by its merge_id.",
            "inputSchema": { "type": "object", "properties": {
                "merge_id": { "type": "string" },
            }, "required": ["merge_id"] },
        },
        {
            "name": "memory_share_group",
            "description": "Let one other account read and write this group only. They cannot see the rest of your vault. Pass their email. Only the group owner can share.",
            "inputSchema": { "type": "object", "properties": {
                "group_id": group, "email": { "type": "string" },
            }, "required": ["group_id", "email"] },
        },
        {
            "name": "memory_unshare_group",
            "description": "Remove one account's access to a group you own. Pass their email.",
            "inputSchema": { "type": "object", "properties": {
                "group_id": group, "email": { "type": "string" },
            }, "required": ["group_id", "email"] },
        },
        {
            "name": "memory_list_groups",
            "description": "Groups (one per project, plus a personal group) with entity, fact, and episode counts.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": { "readOnlyHint": true },
        },
        {
            "name": "memory_move_to_group",
            "description": "Move entities and episodes to another group (for example a project's own group). Facts move when both ends move; facts that cross groups stay and are listed. Requires confirm=true.",
            "inputSchema": { "type": "object", "properties": {
                "from_group": { "type": "string" },
                "to_group": { "type": "string" },
                "entity_ids": { "type": "array", "items": { "type": "string" } },
                "episode_ids": { "type": "array", "items": { "type": "string" } },
                "confirm": { "type": "boolean" },
            }, "required": ["from_group", "to_group", "confirm"] },
            "annotations": { "destructiveHint": true },
        },
        {
            "name": "memory_batch",
            "description": "Several writes in ONE transaction: all succeed or none are written. ops: [{op:'entity', id, name, entity_type, summary?} | {op:'edge', id, source_id, target_id, relation_type, fact, valid_at?, invalid_at?} | {op:'supersede', old_edge_id, new_edge_id, fact, at?} | {op:'invalidate', id, at?} | {op:'confirm', id} | {op:'episode', id, content, source_type?, reference_time?}]. Max 500. Prefer this over many single calls.",
            "inputSchema": { "type": "object", "properties": {
                "ops": { "type": "array", "items": { "type": "object" } },
                "group_id": group,
            }, "required": ["ops"] },
        },
        {
            "name": "memory_set_layout",
            "description": "Choose how a project's memory is organised, once per project; every later session follows it (memory_project_context shows it on top, and memory_add_module / memory_add_feature / memory_add_item warn when a write does not fit). When the context says 'Layout: not set', show the user these options and recommend tree:\n- tree (recommended): project -> module -> feature -> test/bug/decision/todo. Name the modules after the project's main parts, e.g. [\"Frontend\", \"Backend\"] or [\"Auth\", \"Payroll\"]. Easiest for an AI to read: one call returns the whole tree.\n- flat: todos, bugs, decisions and tests hang straight on the project. Only for small or personal projects.\nModules named here that do not exist yet are created. Calling it again with a different layout or module list supersedes the old one (history kept).",
            "inputSchema": { "type": "object", "properties": {
                "project_id": { "type": "string" },
                "layout": { "type": "string", "enum": ["tree", "flat"], "description": "Default and recommended: tree" },
                "modules": { "type": "array", "items": { "type": "string" }, "description": "Module names for layout=tree, e.g. [\"Frontend\", \"Backend\"]. Leave out for any modules." },
                "group_id": group,
            }, "required": ["project_id"] },
        },
        {
            "name": "memory_add_module",
            "description": "Create a module under a project in one call (entity + has_module link). Id defaults to <group>.mod.<name>.",
            "inputSchema": { "type": "object", "properties": {
                "project_id": { "type": "string" }, "name": { "type": "string" }, "summary": { "type": "string" },
                "id": { "type": "string" }, "group_id": group,
            }, "required": ["project_id", "name"] },
        },
        {
            "name": "memory_add_feature",
            "description": "Create a feature under a module in one call (entity + has_feature link + status). Id defaults to <group>.feat.<name>.",
            "inputSchema": { "type": "object", "properties": {
                "module_id": { "type": "string" }, "name": { "type": "string" }, "status": { "type": "string", "description": "Current state, one sentence" },
                "summary": { "type": "string" }, "id": { "type": "string" }, "group_id": group,
            }, "required": ["module_id", "name", "status"] },
        },
        {
            "name": "memory_add_item",
            "description": "Add a todo, bug, decision, or test result in one call (entity + link). Give module_id or feature_id to hang it under that module or feature, so it shows there in the project context; otherwise it hangs from the project. Id defaults to <group>.<task|bug|decision|test>.<name>.",
            "inputSchema": { "type": "object", "properties": {
                "project_id": { "type": "string" }, "kind": { "type": "string", "enum": ["todo", "bug", "decision", "test"] },
                "module_id": { "type": "string", "description": "Module the item belongs to (preferred over the project)" },
                "feature_id": { "type": "string", "description": "Feature the item belongs to (closest; wins over module_id)" },
                "name": { "type": "string" }, "fact": { "type": "string", "description": "One sentence; for a decision include the reason" },
                "summary": { "type": "string" }, "id": { "type": "string" }, "group_id": group,
            }, "required": ["project_id", "kind", "name"] },
        },
        {
            "name": "memory_set_status",
            "description": "Record a feature's new state. Ends the current status fact (kept as history) and starts the new one. Finds the status edge for you.",
            "inputSchema": { "type": "object", "properties": {
                "feature_id": { "type": "string" }, "status": { "type": "string" }, "at": time("When it changed. Default: now."), "group_id": group,
            }, "required": ["feature_id", "status"] },
        },
        {
            "name": "memory_close_item",
            "description": "Close a todo or bug: writes the outcome into its summary and ends its link from the project (history kept).",
            "inputSchema": { "type": "object", "properties": {
                "id": { "type": "string" }, "outcome": { "type": "string" }, "group_id": group,
            }, "required": ["id", "outcome"] },
        },
        {
            "name": "memory_confirm",
            "description": "Mark facts as checked and still true today (resets their staleness). Give edge_ids, or entity_id to confirm all its current facts.",
            "inputSchema": { "type": "object", "properties": {
                "edge_ids": { "type": "array", "items": { "type": "string" } }, "entity_id": { "type": "string" }, "group_id": group,
            } },
        },
        {
            "name": "memory_link_folder",
            "description": "Remember that a folder on a PC belongs to a project (e.g. c:/work/app -> my-app), so sessions opened there load that project's memory.",
            "inputSchema": { "type": "object", "properties": {
                "folder": { "type": "string" }, "project_id": { "type": "string" }, "group_id": group,
            }, "required": ["folder", "project_id"] },
        },
        {
            "name": "memory_resolve_folder",
            "description": "Which project a folder belongs to (exact or closest parent). Without folder, lists all linked folders.",
            "inputSchema": { "type": "object", "properties": { "folder": { "type": "string" } } },
            "annotations": { "readOnlyHint": true },
        },
        {
            "name": "memory_suggest",
            "description": "Suggestion mode: give a raw note (text or episode_id) and get proposed known entities, new entities, facts, todos, bugs, decisions, and finished work. Rule-based on the server (no AI); nothing is written. Check them, then write with memory_batch.",
            "inputSchema": { "type": "object", "properties": {
                "text": { "type": "string" }, "episode_id": { "type": "string" }, "group_id": group,
            } },
            "annotations": { "readOnlyHint": true },
        },
        {
            "name": "memory_delete",
            "description": "Remove an entity (with its facts and anything merged into it), one fact, or one episode for good. Needs confirm=true. To end a fact and keep its history use memory_invalidate; use this for test entries, unwanted duplicates, or text that should not be stored. The audit log keeps who removed which id.",
            "inputSchema": { "type": "object", "properties": {
                "kind": { "type": "string", "enum": ["entity", "fact", "episode"], "description": "Default entity" },
                "id": { "type": "string" }, "confirm": { "type": "boolean" }, "group_id": group,
            }, "required": ["id", "confirm"] },
            "annotations": { "destructiveHint": true },
        },
        {
            "name": "memory_export",
            "description": "Export a group. format=json (default): every entity id and edge id. format=markdown: one readable page per project (modules, features with status, todos, bugs, decisions), for reading a whole project at once.",
            "inputSchema": { "type": "object", "properties": {
                "format": { "type": "string", "enum": ["json", "markdown"] },
                "project_id": { "type": "string", "description": "markdown only: just this project" },
                "group_id": group,
            } },
            "annotations": { "readOnlyHint": true },
        },
    ])
}

// ---------- helpers ----------

/// Keys whose value is an existing id that tells which group a call is about.
const GROUP_HINT_KEYS: [&str; 10] = [
    "project_id", "feature_id", "module_id", "entity_id", "id", "winner_id", "old_edge_id", "source_id", "episode_id", "folder_project_id",
];

/// The group for a call: `group_id` if given; else the group of an id the call names
/// (so memory_project_context("my-app") finds group my-app); else the default group.
async fn group(state: &AppState, args: &Value) -> Result<String, ApiError> {
    let allowed = &state.config.allowed_group_ids;
    if let Some(id) = optional_str(args, "group_id") {
        allow_group(state, id).await?;
        return Ok(id.to_owned());
    }
    let mut hints: Vec<&str> = GROUP_HINT_KEYS.iter().filter_map(|key| optional_str(args, key)).collect();
    if let Some(first) = args.get("edge_ids").and_then(Value::as_array).and_then(|ids| ids.first()).and_then(Value::as_str) {
        hints.push(first);
    }
    for hint in hints {
        if let Some(found) = storage::item_group(&state.pool, hint).await? {
            if allow_group(state, &found).await.is_ok() {
                return Ok(found);
            }
        }
    }
    let fallback = crate::auth::default_group(allowed).map(str::to_owned).ok_or(ApiError::Forbidden)?;
    allow_group(state, &fallback).await?;
    Ok(fallback)
}

fn required_str<'a>(value: &'a Value, key: &str) -> Result<&'a str, ApiError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::BadRequest(format!("{key} is required")))
}

fn optional_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn optional_stamp(value: &Value, key: &str) -> Result<Option<Timestamp>, ApiError> {
    optional_str(value, key)
        .map(|text| normalize_time(text).and_then(|text| parse_time(&text)))
        .transpose()
}

fn parse_time(value: &str) -> Result<Timestamp, ApiError> {
    Timestamp::parse_rfc3339(value).map_err(bad)
}

/// Accept RFC3339 or `YYYY-MM-DD`. Return UTC, whole seconds, `...Z`, so stored times
/// compare correctly as text.
pub(crate) fn normalize_time(value: &str) -> Result<String, ApiError> {
    let value = value.trim();
    let full = if value.len() == 10 && value.as_bytes().get(4) == Some(&b'-') {
        format!("{value}T00:00:00Z")
    } else {
        value.to_owned()
    };
    let parsed = OffsetDateTime::parse(&full, &Rfc3339)
        .map_err(|_| ApiError::BadRequest(format!("time is not RFC3339 or YYYY-MM-DD: {value}")))?;
    format_utc(parsed)
}

fn format_utc(value: OffsetDateTime) -> Result<String, ApiError> {
    value
        .to_offset(UtcOffset::UTC)
        .replace_nanosecond(0)
        .map_err(bad)?
        .format(&Rfc3339)
        .map_err(bad)
}

fn now_text() -> Result<String, ApiError> {
    format_utc(OffsetDateTime::now_utc())
}

pub(crate) fn now_stamp() -> Result<Timestamp, ApiError> {
    parse_time(&now_text()?)
}

fn bad(err: impl std::fmt::Display) -> ApiError {
    ApiError::BadRequest(err.to_string())
}

fn rpc_result(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

#[cfg(test)]
mod tests {
    use super::{
        item_layout_warnings, layout_fact, layout_line, module_layout_warnings, normalize_time, parse_layout, Layout,
    };

    fn tree(modules: &[&str]) -> Layout {
        Layout { kind: "tree".into(), modules: modules.iter().map(|m| m.to_string()).collect() }
    }

    #[test]
    fn layout_fact_round_trips() {
        let layout = tree(&["Frontend", "Backend"]);
        assert_eq!(layout_fact("tree", &layout.modules), "layout=tree; modules=Frontend, Backend");
        assert_eq!(parse_layout(&layout_fact("tree", &layout.modules)), layout);
        assert_eq!(parse_layout("layout=flat; modules="), Layout { kind: "flat".into(), modules: vec![] });
    }

    #[test]
    fn layout_warnings_follow_the_chosen_layout() {
        let layout = tree(&["Frontend", "Backend"]);
        assert!(module_layout_warnings("p", Some(&layout), "frontend").is_empty());
        assert_eq!(module_layout_warnings("p", Some(&layout), "Mobile").len(), 1);
        assert!(module_layout_warnings("p", Some(&tree(&[])), "Mobile").is_empty());
        assert_eq!(module_layout_warnings("p", None, "Mobile").len(), 1);
        assert_eq!(item_layout_warnings("p", Some(&layout), true).len(), 1);
        assert!(item_layout_warnings("p", Some(&layout), false).is_empty());
        let flat = Layout { kind: "flat".into(), modules: vec![] };
        assert!(item_layout_warnings("p", Some(&flat), true).is_empty());
        assert_eq!(item_layout_warnings("p", Some(&flat), false).len(), 1);
        assert!(layout_line(None).contains("not set"));
        assert!(layout_line(Some(&layout)).contains("Modules: Frontend, Backend"));
    }

    #[test]
    fn normalize_time_accepts_date_and_offsets() {
        assert_eq!(normalize_time("2026-09-28").unwrap(), "2026-09-28T00:00:00Z");
        assert_eq!(
            normalize_time("2026-09-28T05:30:00.75+05:30").unwrap(),
            "2026-09-28T00:00:00Z"
        );
        assert!(normalize_time("yesterday").is_err());
    }
}
