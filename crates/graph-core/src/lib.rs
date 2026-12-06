//! Pure domain rules. No database, HTTP, or LLM client.

use std::fmt;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainError {
    message: &'static str,
}

impl DomainError {
    pub(crate) const fn new(message: &'static str) -> Self {
        Self { message }
    }
}

impl fmt::Display for DomainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message)
    }
}

impl std::error::Error for DomainError {}

pub(crate) fn require_text(value: &str) -> Result<&str, DomainError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        Err(DomainError::new("identifier is blank"))
    } else {
        Ok(trimmed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GroupId(String);

impl GroupId {
    pub fn new(value: &str) -> Result<Self, DomainError> {
        Ok(Self(require_text(value)?.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EntityId(String);

impl EntityId {
    pub fn new(value: &str) -> Result<Self, DomainError> {
        Ok(Self(require_text(value)?.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

pub fn normalize_name(input: &str) -> Result<String, DomainError> {
    let mut out = String::new();
    let mut pending_space = false;
    for ch in input.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        for lower in ch.to_lowercase() {
            out.push(lower);
        }
    }
    if out.is_empty() {
        Err(DomainError::new("name is blank"))
    } else {
        Ok(out)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Timestamp(OffsetDateTime);

impl Timestamp {
    pub fn parse_rfc3339(value: &str) -> Result<Self, DomainError> {
        OffsetDateTime::parse(value, &Rfc3339)
            .map(Self)
            .map_err(|_| DomainError::new("timestamp is not RFC3339"))
    }

    pub fn to_rfc3339(self) -> Result<String, DomainError> {
        self.0
            .format(&Rfc3339)
            .map_err(|_| DomainError::new("timestamp format failed"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Validity {
    valid_at: Option<Timestamp>,
    invalid_at: Option<Timestamp>,
}

impl Validity {
    pub fn try_new(
        valid_at: Option<Timestamp>,
        invalid_at: Option<Timestamp>,
    ) -> Result<Self, DomainError> {
        if let (Some(start), Some(end)) = (valid_at, invalid_at) {
            if end <= start {
                return Err(DomainError::new("invalid_at must be after valid_at"));
            }
        }
        Ok(Self {
            valid_at,
            invalid_at,
        })
    }

    pub fn contains(&self, at: Timestamp) -> bool {
        let Some(start) = self.valid_at else {
            return false;
        };
        if at < start {
            return false;
        }
        match self.invalid_at {
            Some(end) => at < end,
            None => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemTime {
    created_at: Timestamp,
    expired_at: Option<Timestamp>,
}

impl SystemTime {
    pub fn try_new(
        created_at: Timestamp,
        expired_at: Option<Timestamp>,
    ) -> Result<Self, DomainError> {
        if let Some(end) = expired_at {
            if end <= created_at {
                return Err(DomainError::new("expired_at must be after created_at"));
            }
        }
        Ok(Self {
            created_at,
            expired_at,
        })
    }

    pub fn contains(&self, at: Timestamp) -> bool {
        if at < self.created_at {
            return false;
        }
        match self.expired_at {
            Some(end) => at < end,
            None => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityStatus {
    Active,
    Merged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityIdentity {
    status: EntityStatus,
    merged_into: Option<EntityId>,
}

impl EntityIdentity {
    pub fn try_new(
        self_id: &EntityId,
        status: EntityStatus,
        merged_into: Option<EntityId>,
    ) -> Result<Self, DomainError> {
        match (&status, &merged_into) {
            (EntityStatus::Active, None) => Ok(Self {
                status,
                merged_into,
            }),
            (EntityStatus::Merged, Some(target)) if target != self_id => Ok(Self {
                status,
                merged_into,
            }),
            (EntityStatus::Active, Some(_)) => {
                Err(DomainError::new("active entity cannot name merged_into"))
            }
            (EntityStatus::Merged, None) => {
                Err(DomainError::new("merged entity requires merged_into"))
            }
            (EntityStatus::Merged, Some(_)) => {
                Err(DomainError::new("entity cannot merge into itself"))
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractionStatus {
    Pending,
    Completed,
    Partial,
    Failed,
    Skipped,
}

impl ExtractionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Completed => "completed",
            Self::Partial => "partial",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
        }
    }

    pub fn parse(value: &str) -> Result<Self, DomainError> {
        match value {
            "pending" => Ok(Self::Pending),
            "completed" => Ok(Self::Completed),
            "partial" => Ok(Self::Partial),
            "failed" => Ok(Self::Failed),
            "skipped" => Ok(Self::Skipped),
            _ => Err(DomainError::new("unknown extraction status")),
        }
    }
}

pub struct EpisodePreimage<'a> {
    pub group_id: &'a str,
    pub source_type: &'a str,
    pub reference_time: &'a str,
    pub content: &'a str,
}

mod repo;
pub use repo::*;

pub fn episode_hash_preimage(parts: &EpisodePreimage<'_>) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(parts.group_id.as_bytes());
    bytes.extend_from_slice(parts.source_type.as_bytes());
    bytes.extend_from_slice(parts.reference_time.as_bytes());
    bytes.extend_from_slice(parts.content.as_bytes());
    bytes
}

#[cfg(test)]
mod tests {
    use super::{
        episode_hash_preimage, normalize_name, EntityId, EntityIdentity, EntityStatus,
        EpisodePreimage, ExtractionStatus, GroupId, SystemTime, Timestamp, Validity,
    };

    fn ts(value: &str) -> Timestamp {
        Timestamp::parse_rfc3339(value).expect("fixture timestamp")
    }

    #[test]
    fn normalizes_names_by_trim_case_and_whitespace() {
        let name = normalize_name("  Ada   Lovelace \n").expect("name");
        assert_eq!(name, "ada lovelace");
    }

    #[test]
    fn rejects_blank_names() {
        assert!(normalize_name("   \n").is_err());
    }

    #[test]
    fn rejects_blank_identifiers() {
        assert!(GroupId::new("").is_err());
        assert!(GroupId::new("  ").is_err());
        assert!(EntityId::new("").is_err());
        assert_eq!(GroupId::new("group-1").unwrap().as_str(), "group-1");
    }

    #[test]
    fn rejects_interval_whose_end_is_not_after_its_start() {
        let start = ts("2020-01-01T00:00:00Z");
        let same = ts("2020-01-01T00:00:00Z");
        let earlier = ts("2019-12-31T00:00:00Z");
        assert!(Validity::try_new(Some(start), Some(same)).is_err());
        assert!(Validity::try_new(Some(start), Some(earlier)).is_err());
        assert!(SystemTime::try_new(start, Some(same)).is_err());
    }

    #[test]
    fn valid_time_as_of_uses_inclusive_start_and_exclusive_end() {
        let start = ts("2020-01-01T00:00:00Z");
        let end = ts("2020-06-01T00:00:00Z");
        let window = Validity::try_new(Some(start), Some(end)).unwrap();
        assert!(window.contains(start));
        assert!(window.contains(ts("2020-03-01T00:00:00Z")));
        assert!(!window.contains(end));
        assert!(!window.contains(ts("2021-01-01T00:00:00Z")));
        let open = Validity::try_new(None, None).unwrap();
        assert!(!open.contains(start));
    }

    #[test]
    fn system_time_as_of_uses_created_at_and_expired_at() {
        let created = ts("2020-01-01T00:00:00Z");
        let expired = ts("2020-06-01T00:00:00Z");
        let window = SystemTime::try_new(created, Some(expired)).unwrap();
        assert!(!window.contains(ts("2019-01-01T00:00:00Z")));
        assert!(window.contains(created));
        assert!(window.contains(ts("2020-03-01T00:00:00Z")));
        assert!(!window.contains(expired));
        let still_current = SystemTime::try_new(created, None).unwrap();
        assert!(still_current.contains(ts("2024-01-01T00:00:00Z")));
    }

    #[test]
    fn merged_entity_requires_a_different_target() {
        let winner = EntityId::new("winner").unwrap();
        let loser = EntityId::new("loser").unwrap();
        assert!(EntityIdentity::try_new(&loser, EntityStatus::Active, None).is_ok());
        assert!(EntityIdentity::try_new(&loser, EntityStatus::Active, Some(winner.clone())).is_err());
        assert!(EntityIdentity::try_new(&loser, EntityStatus::Merged, None).is_err());
        assert!(EntityIdentity::try_new(&loser, EntityStatus::Merged, Some(loser.clone())).is_err());
        assert!(EntityIdentity::try_new(&loser, EntityStatus::Merged, Some(winner)).is_ok());
    }

    #[test]
    fn extraction_status_round_trips_including_skipped() {
        for status in [
            ExtractionStatus::Pending,
            ExtractionStatus::Completed,
            ExtractionStatus::Partial,
            ExtractionStatus::Failed,
            ExtractionStatus::Skipped,
        ] {
            assert_eq!(ExtractionStatus::parse(status.as_str()).unwrap(), status);
        }
        assert!(ExtractionStatus::parse("done").is_err());
    }

    #[test]
    fn episode_preimage_is_the_four_field_concatenation() {
        let parts = EpisodePreimage {
            group_id: "g",
            source_type: "text",
            reference_time: "2020-01-01T00:00:00Z",
            content: "Ada met Byron",
        };
        let bytes = episode_hash_preimage(&parts);
        let expected = b"gtext2020-01-01T00:00:00ZAda met Byron";
        assert_eq!(bytes, expected);
    }
}
