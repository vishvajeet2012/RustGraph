//! Repository and engine contracts. Implementations live outside this crate.

use async_trait::async_trait;

use crate::{
    require_text, DomainError, EntityId, EntityStatus, ExtractionStatus, GroupId, Timestamp,
};

fn text_id(value: &str) -> Result<String, DomainError> {
    Ok(require_text(value)?.to_owned())
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EpisodeId(String);

impl EpisodeId {
    pub fn new(value: &str) -> Result<Self, DomainError> {
        Ok(Self(text_id(value)?))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EdgeId(String);

impl EdgeId {
    pub fn new(value: &str) -> Result<Self, DomainError> {
        Ok(Self(text_id(value)?))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MergeId(String);

impl MergeId {
    pub fn new(value: &str) -> Result<Self, DomainError> {
        Ok(Self(text_id(value)?))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEpisode {
    pub id: EpisodeId,
    pub group_id: GroupId,
    pub source_type: String,
    pub content: String,
    pub content_hash: [u8; 32],
    pub reference_time: Timestamp,
    pub created_at: Timestamp,
    pub extraction_status: ExtractionStatus,
    pub metadata_json: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Episode {
    pub id: EpisodeId,
    pub group_id: GroupId,
    pub source_type: String,
    pub content: String,
    pub content_hash: [u8; 32],
    pub reference_time: Timestamp,
    pub created_at: Timestamp,
    pub deleted_at: Option<Timestamp>,
    pub extraction_status: ExtractionStatus,
    pub extraction_error: Option<String>,
    pub metadata_json: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EpisodeInsert {
    Created(Episode),
    Existing(Episode),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEntity {
    pub id: EntityId,
    pub group_id: GroupId,
    pub name: String,
    pub entity_type: String,
    pub summary: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entity {
    pub id: EntityId,
    pub group_id: GroupId,
    pub name: String,
    pub normalized_name: String,
    pub entity_type: String,
    pub summary: Option<String>,
    pub status: EntityStatus,
    pub merged_into: Option<EntityId>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeStatus {
    Active,
    NeedsReview,
}

impl EdgeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::NeedsReview => "needs_review",
        }
    }

    pub fn parse(value: &str) -> Result<Self, DomainError> {
        match value {
            "active" => Ok(Self::Active),
            "needs_review" => Ok(Self::NeedsReview),
            _ => Err(DomainError::new("unknown edge status")),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewEdge {
    pub id: EdgeId,
    pub group_id: GroupId,
    pub source_id: EntityId,
    pub target_id: EntityId,
    pub relation_type: String,
    pub fact: String,
    pub valid_at: Option<Timestamp>,
    pub invalid_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub expired_at: Option<Timestamp>,
    pub episode_id: Option<EpisodeId>,
    pub confidence: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Edge {
    pub id: EdgeId,
    pub group_id: GroupId,
    pub source_id: EntityId,
    pub target_id: EntityId,
    pub relation_type: String,
    pub fact: String,
    pub valid_at: Option<Timestamp>,
    pub invalid_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub expired_at: Option<Timestamp>,
    pub episode_id: Option<EpisodeId>,
    pub confidence: Option<f64>,
    pub status: EdgeStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchMode {
    Keyword,
    Hybrid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchQuery {
    pub q: String,
    pub group_id: GroupId,
    pub limit: u32,
    pub mode: SearchMode,
}

impl SearchQuery {
    pub fn try_new(q: impl Into<String>, group_id: GroupId, limit: u32) -> Result<Self, DomainError> {
        if limit == 0 {
            return Err(DomainError::new("search limit must be at least 1"));
        }
        Ok(Self {
            q: q.into(),
            group_id,
            limit,
            mode: SearchMode::Keyword,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitKind {
    Episode,
    Entity,
    Edge,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    pub kind: HitKind,
    pub id: String,
    pub score: f64,
    pub episode_id: Option<EpisodeId>,
    pub edge_id: Option<EdgeId>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchHitPage {
    pub hits: Vec<SearchHit>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveOutcome {
    Unique(EntityId),
    Merged { winner_id: EntityId, loser_id: EntityId },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeRequest {
    pub group_id: GroupId,
    pub winner_id: EntityId,
    pub loser_id: EntityId,
    pub actor: String,
}

impl MergeRequest {
    pub fn try_new(
        group_id: GroupId,
        winner_id: EntityId,
        loser_id: EntityId,
        actor: impl Into<String>,
    ) -> Result<Self, DomainError> {
        if winner_id == loser_id {
            return Err(DomainError::new("winner and loser must differ"));
        }
        let actor = actor.into();
        if actor.trim().is_empty() {
            return Err(DomainError::new("actor is blank"));
        }
        Ok(Self {
            group_id,
            winner_id,
            loser_id,
            actor,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageError {
    NotFound,
    Busy,
    Constraint(String),
    Conflict(String),
    Unavailable(String),
}

impl std::fmt::Display for StorageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => write!(f, "not found"),
            Self::Busy => write!(f, "database is busy"),
            Self::Constraint(msg) | Self::Conflict(msg) | Self::Unavailable(msg) => {
                write!(f, "{msg}")
            }
        }
    }
}

impl std::error::Error for StorageError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetrievalError {
    Invalid(String),
    Storage(StorageError),
}

impl std::fmt::Display for RetrievalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(msg) => write!(f, "{msg}"),
            Self::Storage(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for RetrievalError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolverError {
    Storage(StorageError),
    Rejected(String),
}

impl std::fmt::Display for ResolverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Storage(err) => write!(f, "{err}"),
            Self::Rejected(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for ResolverError {}

#[async_trait]
pub trait EpisodeRepository: Send + Sync {
    async fn insert_if_absent(&self, episode: NewEpisode) -> Result<EpisodeInsert, StorageError>;
    async fn get(&self, id: &EpisodeId) -> Result<Option<Episode>, StorageError>;
    async fn soft_delete(&self, id: &EpisodeId, deleted_at: Timestamp) -> Result<(), StorageError>;
    async fn set_extraction_status(
        &self,
        id: &EpisodeId,
        status: ExtractionStatus,
        error_hash: Option<&str>,
    ) -> Result<(), StorageError>;
}

#[async_trait]
pub trait EntityRepository: Send + Sync {
    async fn upsert(&self, entity: NewEntity) -> Result<Entity, StorageError>;
    async fn get(&self, id: &EntityId) -> Result<Option<Entity>, StorageError>;
    async fn find_by_normalized(
        &self,
        group_id: &GroupId,
        normalized_name: &str,
        entity_type: &str,
    ) -> Result<Option<Entity>, StorageError>;
}

#[async_trait]
pub trait EdgeRepository: Send + Sync {
    async fn upsert(&self, edge: NewEdge) -> Result<Edge, StorageError>;
    async fn get(&self, id: &EdgeId) -> Result<Option<Edge>, StorageError>;
    async fn invalidate(
        &self,
        id: &EdgeId,
        invalid_at: Timestamp,
        expired_at: Timestamp,
    ) -> Result<(), StorageError>;
    async fn timeline(
        &self,
        entity_id: &EntityId,
        valid_at: Option<Timestamp>,
        system_at: Option<Timestamp>,
    ) -> Result<Vec<Edge>, StorageError>;
}

#[async_trait]
pub trait RetrievalEngine: Send + Sync {
    async fn search(&self, query: SearchQuery) -> Result<SearchHitPage, RetrievalError>;
}

#[async_trait]
pub trait Resolver: Send + Sync {
    async fn resolve(&self, candidate: NewEntity) -> Result<ResolveOutcome, ResolverError>;
    async fn merge(&self, request: MergeRequest) -> Result<MergeId, ResolverError>;
    async fn undo(&self, merge_id: &MergeId) -> Result<(), ResolverError>;
}

#[cfg(test)]
mod tests {
    use super::SearchQuery;
    use crate::GroupId;

    #[test]
    fn search_limit_zero_is_rejected() {
        let group = GroupId::new("g").unwrap();
        assert!(SearchQuery::try_new("ada", group, 0).is_err());
    }

    #[test]
    fn manifest_does_not_depend_on_sqlx_axum_or_reqwest() {
        let manifest = include_str!("../Cargo.toml");
        for forbidden in ["sqlx", "axum", "reqwest"] {
            assert!(
                !manifest.contains(forbidden),
                "{forbidden} must not appear in graph-core"
            );
        }
    }
}
