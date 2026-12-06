use std::sync::atomic::{AtomicU32, Ordering};

use graph_core::{
    episode_hash_preimage, EpisodeInsert, EpisodePreimage, EpisodeRepository, ExtractionStatus,
    NewEpisode, StorageError,
};

use crate::IngestRequest;

#[derive(Debug, Default)]
pub struct LlmProbe {
    calls: AtomicU32,
}

impl LlmProbe {
    pub fn calls(&self) -> u32 {
        self.calls.load(Ordering::SeqCst)
    }

    fn touch(&self) {
        self.calls.fetch_add(1, Ordering::SeqCst);
    }
}

pub async fn ingest_episode(
    episodes: &dyn EpisodeRepository,
    request: IngestRequest,
    probe: Option<&LlmProbe>,
) -> Result<EpisodeInsert, StorageError> {
    let reference_time = request
        .reference_time
        .to_rfc3339()
        .map_err(|err| StorageError::Constraint(err.to_string()))?;
    let preimage = episode_hash_preimage(&EpisodePreimage {
        group_id: request.group_id.as_str(),
        source_type: &request.source_type,
        reference_time: &reference_time,
        content: &request.content,
    });
    let digest = blake3::hash(&preimage);
    let status = if request.vault {
        ExtractionStatus::Skipped
    } else {
        if let Some(probe) = probe {
            probe.touch();
        }
        ExtractionStatus::Pending
    };
    episodes
        .insert_if_absent(NewEpisode {
            id: request.id,
            group_id: request.group_id,
            source_type: request.source_type,
            content: request.content,
            content_hash: *digest.as_bytes(),
            reference_time: request.reference_time,
            created_at: request.created_at,
            extraction_status: status,
            metadata_json: None,
        })
        .await
}
