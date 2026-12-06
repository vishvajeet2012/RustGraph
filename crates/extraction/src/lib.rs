//! Parse model JSON. Invalid output fails closed and is logged by hash only.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedEntity {
    pub name: String,
    pub entity_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedEdge {
    pub source: String,
    pub target: String,
    pub relation_type: String,
    pub fact: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractionDocument {
    pub entities: Vec<ExtractedEntity>,
    pub edges: Vec<ExtractedEdge>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedOutput {
    Ready(ExtractionDocument),
    Failed { response_hash: String, log_line: String },
}

pub fn response_hash(raw: &str) -> String {
    blake3::hash(raw.as_bytes()).to_hex().to_string()
}

pub fn log_line(hash: &str) -> String {
    format!("extraction failed hash={hash}")
}

pub fn parse_with_one_repair(raw: &str, repair: impl FnOnce(&str) -> String) -> ParsedOutput {
    match parse_document(raw) {
        Ok(document) => ParsedOutput::Ready(document),
        Err(error) => match parse_document(&repair(&error)) {
            Ok(document) => ParsedOutput::Ready(document),
            Err(_) => {
                let hash = response_hash(raw);
                ParsedOutput::Failed {
                    log_line: log_line(&hash),
                    response_hash: hash,
                }
            }
        },
    }
}

fn parse_document(raw: &str) -> Result<ExtractionDocument, String> {
    let json = first_json_object(strip_fence(raw)).ok_or_else(|| "no json object".to_owned())?;
    let document: ExtractionDocument =
        serde_json::from_str(&json).map_err(|err| err.to_string())?;
    validate(&document)?;
    Ok(document)
}

fn validate(document: &ExtractionDocument) -> Result<(), String> {
    for entity in &document.entities {
        if entity.name.trim().is_empty() || entity.entity_type.trim().is_empty() {
            return Err("entity name and type are required".into());
        }
    }
    for edge in &document.edges {
        if edge.source.trim().is_empty()
            || edge.target.trim().is_empty()
            || edge.relation_type.trim().is_empty()
            || edge.fact.trim().is_empty()
        {
            return Err("edge fields are required".into());
        }
    }
    Ok(())
}

fn strip_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let rest = rest.trim_start_matches("json").trim_start();
    rest.strip_suffix("```").unwrap_or(rest).trim()
}

fn first_json_object(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let start = bytes.iter().position(|byte| *byte == b'{')?;
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, byte) in bytes.iter().enumerate().skip(start) {
        if in_string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match *byte {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(raw[start..=offset].to_owned());
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOLDEN: &str = r#"{"entities":[{"name":"Ada Lovelace","entity_type":"person"},{"name":"Byron","entity_type":"person"}],"edges":[{"source":"Ada Lovelace","target":"Byron","relation_type":"met","fact":"Ada met Byron"}]}"#;

    #[test]
    fn golden_text_maps_to_entities_and_edges() {
        let parsed = parse_with_one_repair(GOLDEN, |_| panic!("repair is not needed"));
        let ParsedOutput::Ready(document) = parsed else {
            panic!("golden output should parse");
        };
        assert_eq!(document.entities[0].name, "Ada Lovelace");
        assert_eq!(document.edges[0].fact, "Ada met Byron");
    }

    #[test]
    fn fenced_garbage_fails_with_a_hash_and_not_the_body() {
        let raw = "```json\nSECRET_MODEL_TEXT {not-json}\n```";
        let mut repairs = 0;
        let parsed = parse_with_one_repair(raw, |_| {
            repairs += 1;
            "still SECRET_MODEL_TEXT".into()
        });
        let ParsedOutput::Failed {
            response_hash,
            log_line,
        } = parsed
        else {
            panic!("garbage should fail");
        };
        assert_eq!(repairs, 1);
        assert_eq!(response_hash, super::response_hash(raw));
        assert!(!log_line.contains("SECRET_MODEL_TEXT"));
        assert!(log_line.contains(&response_hash));
    }
}
