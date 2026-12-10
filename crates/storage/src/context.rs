//! Read models for AI context: project tree, rich entity view, multi-table search,
//! change feed, and atomic fact supersede. All deterministic SQL. No AI calls.

use std::collections::BTreeSet;

use graph_core::StorageError;
use serde::Serialize;
use sqlx::FromRow;

use crate::{map_sql, GraphPool};

/// Relation types that form the project tree. They are not listed as facts.
pub const RELATION_HAS_MODULE: &str = "has_module";
pub const RELATION_HAS_FEATURE: &str = "has_feature";

/// Upper bound on tree nodes returned by one context call.
pub const CONTEXT_NODE_CAP: usize = 500;
/// Upper bound on rows per list in search and change feeds.
pub const LIST_CAP: i64 = 200;

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct EntityView {
    pub id: String,
    pub group_id: String,
    pub name: String,
    pub entity_type: String,
    pub summary: Option<String>,
    pub status: String,
    pub merged_into: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct FactView {
    pub id: String,
    pub relation_type: String,
    pub fact: String,
    pub source_id: String,
    pub source_name: String,
    pub target_id: String,
    pub target_name: String,
    pub target_type: String,
    pub target_summary: Option<String>,
    pub valid_at: Option<String>,
    pub invalid_at: Option<String>,
    pub created_at: String,
    pub expired_at: Option<String>,
    pub status: String,
    pub created_by: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ContextNode {
    pub entity: EntityView,
    pub facts: Vec<FactView>,
    pub children: Vec<ContextNode>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectContext {
    pub as_of: String,
    /// Record time: only what the vault had recorded by then. `None` means now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub known_at: Option<String>,
    pub root: ContextNode,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchItem {
    pub kind: &'static str,
    pub id: String,
    pub title: String,
    pub text: String,
    pub score: f64,
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct EpisodeView {
    pub id: String,
    pub source_type: String,
    pub reference_time: String,
    pub created_at: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChangeFeed {
    pub since: String,
    pub facts_added: Vec<FactView>,
    pub facts_ended: Vec<FactView>,
    pub entities_changed: Vec<EntityView>,
    pub episodes: Vec<EpisodeView>,
}

#[derive(Debug, Clone)]
pub struct SupersedeRequest {
    pub group_id: String,
    pub old_edge_id: String,
    pub new_edge_id: String,
    pub fact: String,
    /// World time when the old fact stopped and the new one started.
    pub at: String,
    /// System time of the write.
    pub now: String,
    pub source_id: Option<String>,
    pub target_id: Option<String>,
    pub relation_type: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SupersedeResult {
    pub old_edge_id: String,
    pub new_edge_id: String,
    pub new_status: String,
    pub at: String,
}

const FACT_SELECT: &str = "SELECT e.id, e.relation_type, e.fact,
        e.source_id, s.name AS source_name,
        e.target_id, t.name AS target_name, t.entity_type AS target_type, t.summary AS target_summary,
        e.valid_at, e.invalid_at, e.created_at, e.expired_at, e.status, e.created_by
     FROM edges e
     JOIN entities s ON s.id = e.source_id
     JOIN entities t ON t.id = e.target_id";

/// Valid at world time `?2` (a fact without `valid_at` counts from `created_at`),
/// as the vault knew it at record time `?k` (NULL = now).
/// A fact recorded after `?k` is hidden. A fact ended after `?k` (its `expired_at`
/// is later) still counts as open, because at `?k` nobody had ended it yet.
fn valid_known_at(k: u8) -> String {
    format!(
        "COALESCE(e.valid_at, e.created_at) <= ?2
         AND (?{k} IS NULL OR e.created_at <= ?{k})
         AND (e.invalid_at IS NULL OR e.invalid_at > ?2
              OR (?{k} IS NOT NULL AND e.expired_at IS NOT NULL AND e.expired_at > ?{k}))"
    )
}

pub async fn entity_view(pool: &GraphPool, id: &str) -> Result<Option<EntityView>, StorageError> {
    sqlx::query_as("SELECT id, group_id, name, entity_type, summary, status, merged_into, created_at, updated_at FROM entities WHERE id = ?1")
        .bind(id)
        .fetch_optional(pool.sqlite())
        .await
        .map_err(map_sql)
}

/// Facts that touch `entity_id` and are valid at world time `at`.
/// `outgoing_only` limits to edges where the entity is the source.
pub async fn facts_at(
    pool: &GraphPool,
    entity_id: &str,
    at: &str,
    outgoing_only: bool,
) -> Result<Vec<FactView>, StorageError> {
    facts_known_at(pool, entity_id, at, None, outgoing_only).await
}

/// Like [`facts_at`], but as the vault knew it at record time `known` (None = now).
pub async fn facts_known_at(
    pool: &GraphPool,
    entity_id: &str,
    at: &str,
    known: Option<&str>,
    outgoing_only: bool,
) -> Result<Vec<FactView>, StorageError> {
    let direction = if outgoing_only {
        "e.source_id = ?1"
    } else {
        "(e.source_id = ?1 OR e.target_id = ?1)"
    };
    let sql = format!(
        "{FACT_SELECT} WHERE {direction} AND {} ORDER BY e.relation_type, t.name, e.id LIMIT {LIST_CAP}",
        valid_known_at(3)
    );
    sqlx::query_as(&sql)
        .bind(entity_id)
        .bind(at)
        .bind(known)
        .fetch_all(pool.sqlite())
        .await
        .map_err(map_sql)
}

/// Every fact that ever touched `entity_id`, oldest first. Includes ended facts.
pub async fn fact_history(pool: &GraphPool, entity_id: &str) -> Result<Vec<FactView>, StorageError> {
    let sql = format!(
        "{FACT_SELECT} WHERE (e.source_id = ?1 OR e.target_id = ?1)
         ORDER BY COALESCE(e.valid_at, e.created_at), e.created_at, e.id LIMIT {LIST_CAP}"
    );
    sqlx::query_as(&sql)
        .bind(entity_id)
        .fetch_all(pool.sqlite())
        .await
        .map_err(map_sql)
}

async fn children_at(
    pool: &GraphPool,
    parent_id: &str,
    relation: &str,
    at: &str,
    known: Option<&str>,
) -> Result<Vec<EntityView>, StorageError> {
    let sql = format!(
        "SELECT t.id, t.group_id, t.name, t.entity_type, t.summary, t.status, t.merged_into, t.created_at, t.updated_at
         FROM edges e JOIN entities t ON t.id = e.target_id
         WHERE e.source_id = ?1 AND e.relation_type = ?3 AND t.status = 'active' AND {}
         ORDER BY t.name, t.id",
        valid_known_at(4)
    );
    sqlx::query_as(&sql)
        .bind(parent_id)
        .bind(at)
        .bind(relation)
        .bind(known)
        .fetch_all(pool.sqlite())
        .await
        .map_err(map_sql)
}

fn without_structure(facts: Vec<FactView>) -> Vec<FactView> {
    facts
        .into_iter()
        .filter(|fact| {
            fact.relation_type != RELATION_HAS_MODULE && fact.relation_type != RELATION_HAS_FEATURE
        })
        .collect()
}

fn strip_target_summary(mut facts: Vec<FactView>) -> Vec<FactView> {
    for fact in &mut facts {
        fact.target_summary = None;
    }
    facts
}

/// Project -> has_module -> module -> has_feature -> feature, as of world time `at`.
/// Each node carries its outgoing non-structural facts valid at `at`.
pub async fn project_context(
    pool: &GraphPool,
    group_id: &str,
    project_id: &str,
    at: &str,
) -> Result<ProjectContext, StorageError> {
    project_context_known(pool, group_id, project_id, at, None).await
}

/// Like [`project_context`], but as the vault knew it at record time `known` (None = now).
pub async fn project_context_known(
    pool: &GraphPool,
    group_id: &str,
    project_id: &str,
    at: &str,
    known: Option<&str>,
) -> Result<ProjectContext, StorageError> {
    let root = entity_view(pool, project_id).await?.ok_or(StorageError::NotFound)?;
    if root.group_id != group_id {
        return Err(StorageError::NotFound);
    }
    let mut count = 1usize;
    let mut truncated = false;
    let root_facts = without_structure(facts_known_at(pool, project_id, at, known, true).await?);
    let mut modules = Vec::new();
    for module in children_at(pool, project_id, RELATION_HAS_MODULE, at, known).await? {
        if count >= CONTEXT_NODE_CAP {
            truncated = true;
            break;
        }
        count += 1;
        let module_facts =
            strip_target_summary(without_structure(facts_known_at(pool, &module.id, at, known, true).await?));
        let mut features = Vec::new();
        for feature in children_at(pool, &module.id, RELATION_HAS_FEATURE, at, known).await? {
            if count >= CONTEXT_NODE_CAP {
                truncated = true;
                break;
            }
            count += 1;
            let feature_facts = strip_target_summary(without_structure(
                facts_known_at(pool, &feature.id, at, known, true).await?,
            ));
            features.push(ContextNode {
                entity: feature,
                facts: feature_facts,
                children: Vec::new(),
            });
        }
        modules.push(ContextNode {
            entity: module,
            facts: module_facts,
            children: features,
        });
    }
    Ok(ProjectContext {
        as_of: at.to_owned(),
        known_at: known.map(str::to_owned),
        root: ContextNode {
            entity: root,
            facts: root_facts,
            children: modules,
        },
        truncated,
    })
}

fn collect_ids(node: &ContextNode, out: &mut BTreeSet<String>) {
    out.insert(node.entity.id.clone());
    for fact in &node.facts {
        out.insert(fact.target_id.clone());
    }
    for child in &node.children {
        collect_ids(child, out);
    }
}

/// Turn free text into a safe FTS5 query: each token quoted, joined with OR.
/// Words a question is made of that say nothing about what it asks: matched with a
/// prefix, "you" also finds "your" and "the" finds "then", and that noise pushed the
/// right session down on short questions (LongMemEval-S preference questions,
/// recall@1 0.43 on 2026-11-30). Dropped unless the query is nothing but them.
const STOP_WORDS: &[&str] = &[
    "a", "about", "after", "all", "also", "am", "an", "and", "any", "are", "as", "at", "be", "been", "before",
    "but", "by", "can", "could", "did", "do", "does", "for", "from", "had", "has", "have", "how", "i", "if",
    "in", "into", "is", "it", "its", "just", "like", "me", "more", "most", "my", "of", "on", "or", "our",
    "should", "so", "some", "suggest", "that", "the", "their", "them", "then", "there", "these", "they",
    "this", "to", "us", "was", "we", "were", "what", "when", "where", "which", "who", "why", "will", "with",
    "would", "you", "your", "recommend", "recommendations", "tips", "ideas", "any", "get", "give", "know",
    "think", "want", "need", "help", "find", "tell", "kya", "hai", "ka", "ki", "ke", "ko", "se", "mein",
    "me", "aur", "bhi", "tha", "thi", "kaun", "kab", "kahan", "kaise",
];

pub fn fts_query(text: &str) -> Option<String> {
    let words: Vec<&str> = text
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|token| !token.is_empty())
        .collect();
    let meaningful: Vec<&str> = words
        .iter()
        .copied()
        .filter(|word| !STOP_WORDS.contains(&word.to_lowercase().as_str()))
        .collect();
    let chosen = if meaningful.is_empty() { words } else { meaningful };
    let tokens: Vec<String> = chosen
        .iter()
        .take(16)
        .map(|token| {
            let quoted = format!("\"{}\"", token.replace('"', "\"\""));
            // Prefix match for words of 3+ characters: "auth" also finds "authentication".
            if token.chars().count() >= 3 { format!("{quoted}*") } else { quoted }
        })
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" OR "))
    }
}

fn snippet(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

/// Keyword search over episodes, entities, and edges in one group. Lower score is better (BM25).
pub async fn search_all(
    pool: &GraphPool,
    group_id: &str,
    text: &str,
    limit: u32,
    include_ended: bool,
) -> Result<Vec<SearchItem>, StorageError> {
    let Some(query) = fts_query(text) else {
        return Ok(Vec::new());
    };
    let limit = i64::from(limit.clamp(1, LIST_CAP as u32));
    let episodes: Vec<(String, String, String, f64)> = sqlx::query_as(
        "SELECT ep.id, ep.source_type, ep.content, bm25(episode_fts)
         FROM episode_fts JOIN episodes ep ON ep.rowid = episode_fts.rowid
         WHERE episode_fts MATCH ?1 AND ep.group_id = ?2 AND ep.deleted_at IS NULL
         ORDER BY bm25(episode_fts) LIMIT ?3",
    )
    .bind(&query)
    .bind(group_id)
    .bind(limit)
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)?;
    let entities: Vec<(String, String, String, Option<String>, f64)> = sqlx::query_as(
        "SELECT en.id, en.name, en.entity_type, en.summary, bm25(entity_fts)
         FROM entity_fts JOIN entities en ON en.rowid = entity_fts.rowid
         WHERE entity_fts MATCH ?1 AND en.group_id = ?2 AND en.status = 'active'
         ORDER BY bm25(entity_fts) LIMIT ?3",
    )
    .bind(&query)
    .bind(group_id)
    .bind(limit)
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)?;
    let edges: Vec<(String, String, String, Option<String>, f64)> = sqlx::query_as(
        "SELECT ed.id, ed.relation_type, ed.fact, ed.invalid_at, bm25(edge_fts)
         FROM edge_fts JOIN edges ed ON ed.rowid = edge_fts.rowid
         WHERE edge_fts MATCH ?1 AND ed.group_id = ?2 AND (?4 OR ed.invalid_at IS NULL)
         ORDER BY bm25(edge_fts) LIMIT ?3",
    )
    .bind(&query)
    .bind(group_id)
    .bind(limit)
    .bind(include_ended)
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)?;
    let mut items = Vec::new();
    for (id, source_type, content, score) in episodes {
        items.push(SearchItem {
            kind: "episode",
            id,
            title: source_type,
            text: snippet(&content, 400),
            score,
        });
    }
    for (id, name, entity_type, summary, score) in entities {
        items.push(SearchItem {
            kind: "entity",
            id,
            title: format!("{name} ({entity_type})"),
            text: snippet(summary.as_deref().unwrap_or(""), 400),
            score,
        });
    }
    for (id, relation_type, fact, invalid_at, score) in edges {
        let title = match invalid_at {
            Some(ended) => format!("{relation_type} (ended {ended})"),
            None => relation_type,
        };
        items.push(SearchItem {
            kind: "fact",
            id,
            title,
            text: snippet(&fact, 400),
            score,
        });
    }
    items.sort_by(|left, right| {
        left.score
            .partial_cmp(&right.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    items.truncate(limit as usize);
    Ok(items)
}

/// What changed in a group since `since`. With `project_id`, facts and entities are limited
/// to the project's current tree and the entities its facts point at.
pub async fn changes_since(
    pool: &GraphPool,
    group_id: &str,
    since: &str,
    project_id: Option<&str>,
    now: &str,
) -> Result<ChangeFeed, StorageError> {
    let scope: Option<BTreeSet<String>> = match project_id {
        Some(project) => {
            let context = project_context(pool, group_id, project, now).await?;
            let mut ids = BTreeSet::new();
            collect_ids(&context.root, &mut ids);
            Some(ids)
        }
        None => None,
    };
    let in_scope = |fact: &FactView| match &scope {
        Some(ids) => ids.contains(&fact.source_id) || ids.contains(&fact.target_id),
        None => true,
    };
    let added_sql = format!(
        "{FACT_SELECT} WHERE e.group_id = ?1 AND e.created_at >= ?2 ORDER BY e.created_at, e.id LIMIT {LIST_CAP}"
    );
    let added: Vec<FactView> = sqlx::query_as(&added_sql)
        .bind(group_id)
        .bind(since)
        .fetch_all(pool.sqlite())
        .await
        .map_err(map_sql)?;
    let ended_sql = format!(
        "{FACT_SELECT} WHERE e.group_id = ?1
           AND ((e.expired_at IS NOT NULL AND e.expired_at >= ?2) OR (e.invalid_at IS NOT NULL AND e.invalid_at >= ?2))
         ORDER BY COALESCE(e.expired_at, e.invalid_at), e.id LIMIT {LIST_CAP}"
    );
    let ended: Vec<FactView> = sqlx::query_as(&ended_sql)
        .bind(group_id)
        .bind(since)
        .fetch_all(pool.sqlite())
        .await
        .map_err(map_sql)?;
    let entities: Vec<EntityView> = sqlx::query_as(
        "SELECT id, group_id, name, entity_type, summary, status, merged_into, created_at, updated_at
         FROM entities WHERE group_id = ?1 AND updated_at >= ?2 ORDER BY updated_at, id LIMIT ?3",
    )
    .bind(group_id)
    .bind(since)
    .bind(LIST_CAP)
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)?;
    let episodes: Vec<EpisodeView> = sqlx::query_as(
        "SELECT id, source_type, reference_time, created_at, content
         FROM episodes WHERE group_id = ?1 AND deleted_at IS NULL AND created_at >= ?2
         ORDER BY created_at, id LIMIT ?3",
    )
    .bind(group_id)
    .bind(since)
    .bind(LIST_CAP)
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)?;
    Ok(ChangeFeed {
        since: since.to_owned(),
        facts_added: added.into_iter().filter(|fact| in_scope(fact)).collect(),
        facts_ended: ended.into_iter().filter(|fact| in_scope(fact)).collect(),
        entities_changed: entities
            .into_iter()
            .filter(|entity| scope.as_ref().is_none_or(|ids| ids.contains(&entity.id)))
            .collect(),
        episodes: episodes
            .into_iter()
            .map(|mut episode| {
                episode.content = snippet(&episode.content, 600);
                episode
            })
            .collect(),
    })
}

/// End one fact and start its replacement in a single write transaction.
/// The old row stays, with `invalid_at = at` and `expired_at = now`.
pub async fn supersede_edge(
    pool: &GraphPool,
    request: SupersedeRequest,
) -> Result<SupersedeResult, StorageError> {
    if request.fact.trim().is_empty() {
        return Err(StorageError::Constraint("fact must not be empty".into()));
    }
    if request.old_edge_id == request.new_edge_id {
        return Err(StorageError::Constraint(
            "new_edge_id must differ from old_edge_id".into(),
        ));
    }
    let mut tx = pool.begin_write().await?;
    let status = crate::batch::supersede_tx(
        &mut tx,
        &request.group_id,
        &request.old_edge_id,
        &request.new_edge_id,
        &request.fact,
        &request.at,
        &request.now,
        request.source_id.as_deref(),
        request.target_id.as_deref(),
        request.relation_type.as_deref(),
    )
    .await?;
    tx.commit().await.map_err(map_sql)?;
    Ok(SupersedeResult {
        old_edge_id: request.old_edge_id,
        new_edge_id: request.new_edge_id,
        new_status: status.to_owned(),
        at: request.at,
    })
}

#[cfg(test)]
mod tests {
    use super::fts_query;

    #[test]
    fn fts_query_quotes_tokens_and_drops_operators() {
        assert_eq!(fts_query("mcp-endpoint"), Some("\"mcp\"* OR \"endpoint\"*".into()));
        assert_eq!(fts_query("  \"\" -- : "), None);
        assert_eq!(fts_query("x\"b"), Some("\"x\" OR \"b\"".into()));
        assert_eq!(fts_query("go auth"), Some("\"go\" OR \"auth\"*".into()));
        assert_eq!(fts_query("Can you suggest a hotel for my trip?"), Some("\"hotel\"* OR \"trip\"*".into()));
        assert_eq!(fts_query("what is it"), Some("\"what\"* OR \"is\" OR \"it\"".into()));
    }

    /// A late correction: on 1 Mar the agent records that auth changed on 1 Feb.
    /// Valid time says the change happened on 1 Feb; record time says that on
    /// 15 Feb the vault still believed the old fact.
    #[tokio::test]
    async fn known_at_shows_what_the_vault_believed_before_a_backfill() {
        use super::{facts_known_at, project_context_known, supersede_edge, SupersedeRequest};
        use crate::{migrate, GraphPool};

        let path = std::env::temp_dir().join(format!("rg-known-at-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let pool = GraphPool::connect(&path).await.unwrap();
        migrate(&pool).await.unwrap();
        let jan = "2026-01-01T00:00:00Z";
        for sql in [
            format!("INSERT INTO groups (id, name, created_at) VALUES ('g', 'g', '{jan}')"),
            format!("INSERT INTO entities (id, group_id, name, normalized_name, entity_type, created_at, updated_at)
                     VALUES ('p', 'g', 'P', 'p', 'project', '{jan}', '{jan}'),
                            ('auth', 'g', 'Auth', 'auth', 'module', '{jan}', '{jan}')"),
            format!("INSERT INTO edges (id, group_id, source_id, target_id, relation_type, fact, valid_at, created_at)
                     VALUES ('m', 'g', 'p', 'auth', 'has_module', 'P has Auth', '{jan}', '{jan}'),
                            ('old', 'g', 'auth', 'p', 'uses', 'Auth uses passwords', '{jan}', '{jan}')"),
        ] {
            sqlx::query(&sql).execute(pool.sqlite()).await.unwrap();
        }
        supersede_edge(&pool, SupersedeRequest {
            group_id: "g".into(),
            old_edge_id: "old".into(),
            new_edge_id: "new".into(),
            fact: "Auth uses OTP".into(),
            at: "2026-02-01T00:00:00Z".into(),
            now: "2026-03-01T00:00:00Z".into(),
            source_id: None,
            target_id: None,
            relation_type: None,
        })
        .await
        .unwrap();

        let ids = |facts: Vec<super::FactView>| facts.into_iter().map(|f| f.id).collect::<Vec<_>>();
        let feb15 = "2026-02-15T00:00:00Z";
        // What was true on 15 Feb, as known now: the new fact.
        assert_eq!(ids(facts_known_at(&pool, "auth", feb15, None, true).await.unwrap()), ["new"]);
        // What the vault believed on 15 Feb: the old fact, still open.
        assert_eq!(ids(facts_known_at(&pool, "auth", feb15, Some(feb15), true).await.unwrap()), ["old"]);
        // After the correction was recorded, the belief matches the truth.
        let mar2 = "2026-03-02T00:00:00Z";
        assert_eq!(ids(facts_known_at(&pool, "auth", feb15, Some(mar2), true).await.unwrap()), ["new"]);
        // Before anything was recorded, nothing is known.
        let dec = "2025-12-01T00:00:00Z";
        assert!(facts_known_at(&pool, "auth", dec, Some(dec), true).await.unwrap().is_empty());

        let context = project_context_known(&pool, "g", "p", feb15, Some(feb15)).await.unwrap();
        assert_eq!(context.known_at.as_deref(), Some(feb15));
        assert_eq!(ids(context.root.children[0].facts.clone()), ["old"]);

        pool.close().await;
        let _ = std::fs::remove_file(&path);
    }
}
