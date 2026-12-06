//! Episode chunking and idempotent ingest.

mod ingest;

pub use ingest::{ingest_episode, LlmProbe};

use graph_core::{EpisodeId, GroupId, Timestamp};

pub struct IngestRequest {
    pub id: EpisodeId,
    pub group_id: GroupId,
    pub source_type: String,
    pub content: String,
    pub reference_time: Timestamp,
    pub created_at: Timestamp,
    pub vault: bool,
}

const MAX_TOKENS: usize = 4_000;
const CHUNK_TOKENS: usize = 1_500;
const OVERLAP_TOKENS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub index: u32,
    pub text: String,
}

pub fn chunk_episode(text: &str) -> Vec<Chunk> {
    let chars: Vec<char> = text.chars().collect();
    let tokens = chars.len().div_ceil(4);
    if tokens <= MAX_TOKENS {
        return vec![Chunk {
            index: 0,
            text: text.to_owned(),
        }];
    }
    let size = CHUNK_TOKENS * 4;
    let overlap = OVERLAP_TOKENS * 4;
    let step = size - overlap;
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let end = (start + size).min(chars.len());
        chunks.push(Chunk {
            index: chunks.len() as u32,
            text: chars[start..end].iter().collect(),
        });
        if end == chars.len() {
            break;
        }
        start += step;
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::chunk_episode;

    #[test]
    fn short_text_is_one_chunk() {
        let chunks = chunk_episode("Ada met Byron");
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].text, "Ada met Byron");
    }

    #[test]
    fn long_text_overlaps_and_covers_every_character() {
        let text: String = (0..20_000).map(|index| char::from(b'a' + (index % 26) as u8)).collect();
        let chunks = chunk_episode(&text);
        assert!(chunks.len() > 1);
        assert!(chunks.len() <= text.chars().count() / (1_300 * 4) + 2);
        let chars: Vec<char> = text.chars().collect();
        let size = 1_500 * 4;
        let step = size - 200 * 4;
        let mut start = 0;
        let mut covered = vec![false; chars.len()];
        for chunk in &chunks {
            let end = (start + size).min(chars.len());
            let expected: String = chars[start..end].iter().collect();
            assert_eq!(chunk.text, expected);
            for flag in &mut covered[start..end] {
                *flag = true;
            }
            if end == chars.len() {
                start = chars.len();
                break;
            }
            start += step;
        }
        assert_eq!(start, chars.len());
        assert!(covered.iter().all(|flag| *flag));
    }
}
