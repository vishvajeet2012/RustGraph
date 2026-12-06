//! Housekeeping: a cleanup report (duplicates, conflicts, orphans, stale items),
//! moving a project's items into its own group, and listing groups. Deterministic SQL.

use std::collections::{BTreeMap, BTreeSet};

use graph_core::StorageError;
use serde::Serialize;

use crate::vectors::similar_entity_pairs;
use crate::{map_sql, GraphPool};

#[derive(Debug, Clone, Serialize)]
pub struct NamedRef {
    pub id: String,
    pub name: String,
    pub entity_type: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct FactRef {
    pub id: String,
    pub source: String,
    pub relation_type: String,
    pub target: String,
    pub fact: String,
    pub since: String,
    /// When someone last wrote or confirmed this fact.
    pub last_confirmed: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct CleanupReport {
    /// Active entities of one type sharing one normalized name.
    pub same_name: Vec<Vec<NamedRef>>,
    /// Entity pairs whose embeddings are very similar (needs `model`).
    pub similar: Vec<(NamedRef, NamedRef, f32)>,
    /// Current facts that repeat another current fact between the same two entities.
    pub duplicate_facts: Vec<Vec<FactRef>>,
    /// Current facts with the same source, relation, and target but different text.
    pub conflicting_facts: Vec<Vec<FactRef>>,
    /// Facts flagged `needs_review` by the contradiction check.
    pub needs_review: Vec<FactRef>,
    /// Active entities with no current fact (projects excluded).
    pub orphans: Vec<NamedRef>,
    /// Feature status facts not confirmed for `stale_days`.
    pub stale_status: Vec<FactRef>,
    /// Open todo or bug links not confirmed for `stale_days`.
    pub old_open_items: Vec<FactRef>,
    /// Todo or bug links still open although the entity summary says closed or done.
    pub closed_but_open: Vec<FactRef>,
    pub stale_days: i64,
}

fn normalize_fact(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches('.')
        .to_lowercase()
}

type FactRow = (String, String, String, String, String, String, String, String, String, String, Option<String>);

async fn current_facts(pool: &GraphPool, group_id: &str) -> Result<Vec<(FactRef, String, String, String, Option<String>)>, StorageError> {
    let rows: Vec<FactRow> = sqlx::query_as(
        "SELECT e.id, s.name, e.relation_type, t.name, e.fact, COALESCE(e.valid_at, e.created_at),
                COALESCE(e.confirmed_at, e.created_at), e.source_id, e.target_id, e.status, t.summary
         FROM edges e JOIN entities s ON s.id = e.source_id JOIN entities t ON t.id = e.target_id
         WHERE e.group_id = ?1 AND e.invalid_at IS NULL
         ORDER BY e.id",
    )
    .bind(group_id)
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)?;
    Ok(rows
        .into_iter()
        .map(|(id, source, relation_type, target, fact, since, last_confirmed, source_id, target_id, status, target_summary)| {
            (FactRef { id, source, relation_type, target, fact, since, last_confirmed }, source_id, target_id, status, target_summary)
        })
        .collect())
}

async fn entity_refs(pool: &GraphPool, group_id: &str) -> Result<BTreeMap<String, (NamedRef, String)>, StorageError> {
    let rows: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT id, name, entity_type, normalized_name FROM entities WHERE group_id = ?1 AND status = 'active'",
    )
    .bind(group_id)
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)?;
    Ok(rows
        .into_iter()
        .map(|(id, name, entity_type, normalized)| (id.clone(), (NamedRef { id, name, entity_type }, normalized)))
        .collect())
}

pub async fn cleanup_report(
    pool: &GraphPool,
    group_id: &str,
    stale_before: &str,
    stale_days: i64,
    model: Option<&str>,
) -> Result<CleanupReport, StorageError> {
    let entities = entity_refs(pool, group_id).await?;
    let facts = current_facts(pool, group_id).await?;
    let mut report = CleanupReport { stale_days, ..CleanupReport::default() };

    // Same name AND same type: a decision and a feature may share a name on purpose.
    let mut by_name: BTreeMap<(&str, &str), Vec<NamedRef>> = BTreeMap::new();
    for (named, normalized) in entities.values() {
        by_name.entry((normalized.as_str(), named.entity_type.as_str())).or_default().push(named.clone());
    }
    report.same_name = by_name.into_values().filter(|group| group.len() > 1).collect();

    if let Some(model) = model {
        for (left, right, score) in similar_entity_pairs(pool, group_id, model, 0.90, 2000).await? {
            if let (Some((l, ln)), Some((r, rn))) = (entities.get(&left), entities.get(&right)) {
                if ln != rn {
                    report.similar.push((l.clone(), r.clone(), score));
                }
            }
        }
    }

    let mut by_triple: BTreeMap<(String, String, String), Vec<&FactRef>> = BTreeMap::new();
    let mut touched: BTreeSet<&str> = BTreeSet::new();
    for (fact, source_id, target_id, status, target_summary) in &facts {
        touched.insert(source_id);
        touched.insert(target_id);
        if status == "needs_review" {
            report.needs_review.push(fact.clone());
        }
        if !matches!(fact.relation_type.as_str(), "has_module" | "has_feature") {
            by_triple
                .entry((source_id.clone(), fact.relation_type.clone(), target_id.clone()))
                .or_default()
                .push(fact);
        }
        let old = fact.last_confirmed.as_str() < stale_before;
        if fact.relation_type == "status" && old {
            report.stale_status.push(fact.clone());
        }
        if matches!(fact.relation_type.as_str(), "todo" | "bug") {
            let summary = target_summary.as_deref().unwrap_or("").trim_start().to_lowercase();
            if ["closed", "done", "fixed", "resolved", "accepted risk"].iter().any(|word| summary.starts_with(word)) {
                report.closed_but_open.push(fact.clone());
            } else if old {
                report.old_open_items.push(fact.clone());
            }
        }
    }
    for group in by_triple.into_values().filter(|group| group.len() > 1) {
        let mut by_text: BTreeMap<String, Vec<FactRef>> = BTreeMap::new();
        for fact in &group {
            by_text.entry(normalize_fact(&fact.fact)).or_default().push((*fact).clone());
        }
        if by_text.len() > 1 {
            report.conflicting_facts.push(group.into_iter().cloned().collect());
        }
        report.duplicate_facts.extend(by_text.into_values().filter(|same| same.len() > 1));
    }
    // Orphan = never linked at all. Closed todos/bugs keep ended links and are history, not orphans.
    let ever_linked: BTreeSet<String> = sqlx::query_scalar(
        "SELECT source_id FROM edges WHERE group_id = ?1 UNION SELECT target_id FROM edges WHERE group_id = ?1",
    )
    .bind(group_id)
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)?
    .into_iter()
    .collect();
    report.orphans = entities
        .values()
        .filter(|(named, _)| {
            named.entity_type != "project"
                && !touched.contains(named.id.as_str())
                && !ever_linked.contains(&named.id)
        })
        .map(|(named, _)| named.clone())
        .collect();
    Ok(report)
}

#[derive(Debug, Clone, Serialize)]
pub struct GroupInfo {
    pub id: String,
    pub entities: i64,
    pub facts: i64,
    pub episodes: i64,
}

pub async fn list_groups_for(
    pool: &GraphPool,
    user_id: &str,
    include_unowned: bool,
) -> Result<Vec<GroupInfo>, StorageError> {
    let rows: Vec<(String, i64, i64, i64)> = sqlx::query_as(
        "SELECT g.id,
                (SELECT count(*) FROM entities e WHERE e.group_id = g.id AND e.status = 'active'),
                (SELECT count(*) FROM edges x WHERE x.group_id = g.id AND x.invalid_at IS NULL),
                (SELECT count(*) FROM episodes p WHERE p.group_id = g.id AND p.deleted_at IS NULL)
         FROM groups g
         WHERE g.owner_user_id = ?1
            OR (?2 = 1 AND g.owner_user_id IS NULL)
            OR g.id IN (SELECT group_id FROM group_shares WHERE user_id = ?1)
         ORDER BY g.id",
    )
    .bind(user_id)
    .bind(i64::from(include_unowned))
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)?;
    Ok(rows
        .into_iter()
        .map(|(id, entities, facts, episodes)| GroupInfo { id, entities, facts, episodes })
        .collect())
}

pub async fn list_groups(pool: &GraphPool) -> Result<Vec<GroupInfo>, StorageError> {
    let rows: Vec<(String, i64, i64, i64)> = sqlx::query_as(
        "SELECT g.id,
                (SELECT count(*) FROM entities e WHERE e.group_id = g.id AND e.status = 'active'),
                (SELECT count(*) FROM edges x WHERE x.group_id = g.id AND x.invalid_at IS NULL),
                (SELECT count(*) FROM episodes p WHERE p.group_id = g.id AND p.deleted_at IS NULL)
         FROM groups g ORDER BY g.id",
    )
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)?;
    Ok(rows
        .into_iter()
        .map(|(id, entities, facts, episodes)| GroupInfo { id, entities, facts, episodes })
        .collect())
}

#[derive(Debug, Clone, Serialize)]
pub struct MoveResult {
    pub entities: u64,
    pub facts: u64,
    pub episodes: u64,
    pub embeddings: u64,
    /// Facts that link a moved entity with one that stayed; they stay in their own group.
    pub crossing_facts: Vec<String>,
}

/// Move entities and episodes from one group to another in one transaction. A fact moves
/// when both of its entities end up in the target group.
pub async fn move_to_group(
    pool: &GraphPool,
    from_group: &str,
    to_group: &str,
    entity_ids: &[String],
    episode_ids: &[String],
    now: &str,
) -> Result<MoveResult, StorageError> {
    if from_group == to_group {
        return Err(StorageError::Constraint("from and to group are the same".into()));
    }
    if entity_ids.len() + episode_ids.len() > 5000 {
        return Err(StorageError::Constraint("at most 5000 ids per move".into()));
    }
    let mut tx = pool.begin_write().await?;
    sqlx::query("INSERT INTO groups (id, name, created_at) VALUES (?1, ?1, ?2) ON CONFLICT(id) DO NOTHING")
        .bind(to_group)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(map_sql)?;
    crate::claim_group(&mut *tx, to_group).await?;
    let mut result = MoveResult { entities: 0, facts: 0, episodes: 0, embeddings: 0, crossing_facts: Vec::new() };
    for id in entity_ids {
        let found: Option<String> = sqlx::query_scalar("SELECT group_id FROM entities WHERE id = ?1")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_sql)?;
        match found.as_deref() {
            Some(group) if group == from_group => {}
            Some(group) if group == to_group => continue,
            _ => return Err(StorageError::Constraint(format!("entity {id} is not in group {from_group}"))),
        }
        result.entities += sqlx::query("UPDATE entities SET group_id = ?1 WHERE id = ?2")
            .bind(to_group)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(map_sql)?
            .rows_affected();
    }
    for id in episode_ids {
        let changed = sqlx::query("UPDATE episodes SET group_id = ?1 WHERE id = ?2 AND group_id = ?3")
            .bind(to_group)
            .bind(id)
            .bind(from_group)
            .execute(&mut *tx)
            .await
            .map_err(map_sql)?
            .rows_affected();
        if changed == 0 {
            return Err(StorageError::Constraint(format!("episode {id} is not in group {from_group}")));
        }
        result.episodes += changed;
    }
    result.facts = sqlx::query(
        "UPDATE edges SET group_id = ?1
         WHERE group_id = ?2
           AND source_id IN (SELECT id FROM entities WHERE group_id = ?1)
           AND target_id IN (SELECT id FROM entities WHERE group_id = ?1)",
    )
    .bind(to_group)
    .bind(from_group)
    .execute(&mut *tx)
    .await
    .map_err(map_sql)?
    .rows_affected();
    result.crossing_facts = sqlx::query_scalar(
        "SELECT id FROM edges WHERE group_id = ?2
           AND ((source_id IN (SELECT id FROM entities WHERE group_id = ?1)) <> (target_id IN (SELECT id FROM entities WHERE group_id = ?1)))
         ORDER BY id",
    )
    .bind(to_group)
    .bind(from_group)
    .fetch_all(&mut *tx)
    .await
    .map_err(map_sql)?;
    result.embeddings = sqlx::query(
        "UPDATE embeddings SET group_id = ?1 WHERE group_id = ?2 AND (
            (kind = 'entity' AND item_id IN (SELECT id FROM entities WHERE group_id = ?1)) OR
            (kind = 'fact' AND item_id IN (SELECT id FROM edges WHERE group_id = ?1)) OR
            (kind = 'episode' AND item_id IN (SELECT id FROM episodes WHERE group_id = ?1)))",
    )
    .bind(to_group)
    .bind(from_group)
    .execute(&mut *tx)
    .await
    .map_err(map_sql)?
    .rows_affected();
    tx.commit().await.map_err(map_sql)?;
    Ok(result)
}
