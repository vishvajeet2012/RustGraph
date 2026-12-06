//! Suggestion mode: read a raw note and propose entities, facts, todos, bugs, decisions,
//! and status changes for the agent to check and write. Rule-based only: known names and
//! aliases, sentence keywords (English and Hinglish), and code-like tokens. No AI model.

use std::collections::{BTreeMap, BTreeSet};

use graph_core::StorageError;
use serde::Serialize;

use crate::{map_sql, GraphPool};

#[derive(Debug, Clone, Serialize)]
pub struct KnownMention {
    pub id: String,
    pub name: String,
    pub entity_type: String,
    pub mentions: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct NewCandidate {
    pub name: String,
    pub entity_type_guess: &'static str,
    pub reason: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct FactCandidate {
    pub source_id: String,
    pub target_id: String,
    pub relation_guess: &'static str,
    pub sentence: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ItemCandidate {
    /// todo, bug, decision, done (status change)
    pub kind: &'static str,
    pub sentence: String,
    /// Known entities in the sentence (for linking or for memory_set_status).
    pub entity_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Suggestions {
    pub known_entities: Vec<KnownMention>,
    pub new_entities: Vec<NewCandidate>,
    pub facts: Vec<FactCandidate>,
    pub items: Vec<ItemCandidate>,
}

const MAX_TEXT: usize = 20_000;

fn normalize(text: &str) -> String {
    text.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whole-word containment on normalized text.
fn contains_word(haystack: &str, needle: &str) -> bool {
    if needle.chars().count() < 3 {
        return false;
    }
    let boundary = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric() && c != '_');
    let mut start = 0;
    while let Some(found) = haystack[start..].find(needle) {
        let at = start + found;
        let before = haystack[..at].chars().next_back();
        let after = haystack[at + needle.len()..].chars().next();
        if boundary(before) && boundary(after) {
            return true;
        }
        start = at + needle.len().max(1);
        if start >= haystack.len() {
            break;
        }
    }
    false
}

/// Split at line ends and at . ! ? ; that end a sentence. A dot followed by
/// something other than a space (1.2.3-rc.4, config.toml, e.g.) does not end
/// one: "release 1.2.3-rc.4 installers" was cut to "release 1".
fn sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = text.chars().collect();
    for (index, &c) in chars.iter().enumerate() {
        let ends = match c {
            '\n' | '!' | '?' | ';' => true,
            '.' => chars.get(index + 1).is_none_or(|next| next.is_whitespace()),
            _ => false,
        };
        if ends {
            let trimmed = current.trim().trim_start_matches(['-', '*', '•', ' ']).trim();
            if trimmed.chars().count() >= 4 {
                out.push(trimmed.to_owned());
            }
            current.clear();
        } else {
            current.push(c);
        }
    }
    let trimmed = current.trim().trim_start_matches(['-', '*', '•', ' ']).trim();
    if trimmed.chars().count() >= 4 {
        out.push(trimmed.to_owned());
    }
    out
}

fn classify(sentence: &str) -> Option<&'static str> {
    let s = normalize(sentence);
    let has = |words: &[&str]| words.iter().any(|w| contains_word(&s, w) || (w.contains(' ') && s.contains(w)));
    if has(&["bug", "error", "crash", "crashes", "broken", "fails", "failed", "failing", "issue", "dikkat", "galat", "nahi chal", "not working"]) {
        return Some("bug");
    }
    if has(&["decided", "decision", "we will use", "chose", "choose", "faisla", "tay kiya", "use karenge", "always", "never"]) {
        return Some("decision");
    }
    if has(&["done", "fixed", "implemented", "added", "shipped", "deployed", "released", "live", "completed", "finished", "built", "pushed", "ho gaya", "ho gayi", "kar diya", "bana diya", "merged", "khatam"]) {
        return Some("done");
    }
    if has(&["todo", "to do", "need to", "needs to", "should", "next", "later", "pending", "karna hai", "karna padega", "baaki", "remaining", "plan to"]) {
        return Some("todo");
    }
    None
}

fn relation_guess(sentence: &str) -> &'static str {
    let s = normalize(sentence);
    let pairs: [(&[&str], &'static str); 6] = [
        (&["depends on", "requires", "needs"], "depends_on"),
        (&["uses", "using", "use karta", "built with"], "uses"),
        (&["calls", "invokes", "talks to"], "calls"),
        (&["replaces", "replaced"], "replaces"),
        (&["part of", "inside", "belongs to"], "part_of"),
        (&["runs on", "hosted on", "deployed to", "deployed on"], "runs_on"),
    ];
    for (words, relation) in pairs {
        if words.iter().any(|w| s.contains(w)) {
            return relation;
        }
    }
    "related_to"
}

/// Code-like tokens and quoted names that are not known entities yet.
fn new_candidates(text: &str, known: &BTreeSet<String>) -> Vec<NewCandidate> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let mut push = |name: &str, guess: &'static str, reason: &'static str, out: &mut Vec<NewCandidate>| {
        let name = name.trim_matches(|c: char| !c.is_alphanumeric() && !matches!(c, '/' | '.' | '_' | '-'));
        let key = normalize(name);
        if name.chars().count() < 3 || name.chars().count() > 80 || known.contains(&key) || !seen.insert(key) {
            return;
        }
        out.push(NewCandidate { name: name.to_owned(), entity_type_guess: guess, reason });
    };
    // `backticked`
    for (index, part) in text.split('`').enumerate() {
        if index % 2 == 1 && !part.contains('\n') {
            push(part, "component", "in backticks", &mut out);
        }
    }
    for raw in text.split(|c: char| c.is_whitespace() || matches!(c, ',' | '(' | ')' | '"' | '\'' | '`')) {
        let word = raw.trim_end_matches(['.', ':', ';', '!', '?']);
        if word.contains('/') || word.contains('\\') {
            if word.rsplit(['/', '\\']).next().is_some_and(|last| last.contains('.')) {
                push(word, "file", "looks like a file path", &mut out);
            }
        } else if word.contains("::") || (word.contains('_') && word.chars().all(|c| c.is_alphanumeric() || c == '_')) {
            push(word, "component", "looks like a code name", &mut out);
        } else if word.chars().next().is_some_and(char::is_uppercase)
            && word.chars().skip(1).any(char::is_uppercase)
            && word.chars().any(char::is_lowercase)
            && word.chars().all(char::is_alphanumeric)
        {
            push(word, "component", "CamelCase name", &mut out);
        }
        if out.len() >= 30 {
            break;
        }
    }
    out
}

pub async fn suggest(pool: &GraphPool, group_id: &str, text: &str) -> Result<Suggestions, StorageError> {
    let text: String = text.chars().take(MAX_TEXT).collect();
    let rows: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT id, name, entity_type, normalized_name FROM entities WHERE group_id = ?1 AND status = 'active'",
    )
    .bind(group_id)
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)?;
    let aliases: Vec<(String, String)> = sqlx::query_as(
        "SELECT a.entity_id, a.alias_normalized FROM entity_aliases a JOIN entities e ON e.id = a.entity_id
         WHERE e.group_id = ?1 AND e.status = 'active'",
    )
    .bind(group_id)
    .fetch_all(pool.sqlite())
    .await
    .map_err(map_sql)?;
    let mut names: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, _, _, normalized) in &rows {
        names.entry(id.clone()).or_default().push(normalized.clone());
        names.entry(id.clone()).or_default().push(normalize(id));
    }
    for (id, alias) in aliases {
        names.entry(id).or_default().push(alias);
    }
    let lookup: BTreeMap<&str, (&str, &str)> = rows.iter().map(|(id, name, kind, _)| (id.as_str(), (name.as_str(), kind.as_str()))).collect();
    let in_text = |sentence: &str| -> Vec<String> {
        let s = normalize(sentence);
        let mut hits: Vec<(usize, String)> = names
            .iter()
            .filter_map(|(id, list)| {
                list.iter()
                    .filter(|n| contains_word(&s, n))
                    .filter_map(|n| s.find(n.as_str()))
                    .min()
                    .map(|position| (position, id.clone()))
            })
            .collect();
        hits.sort();
        hits.into_iter().map(|(_, id)| id).collect()
    };

    let mut result = Suggestions::default();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut fact_keys = BTreeSet::new();
    for sentence in sentences(&text) {
        let ids = in_text(&sentence);
        for id in &ids {
            *counts.entry(id.clone()).or_default() += 1;
        }
        if ids.len() >= 2 && result.facts.len() < 50 {
            let key = (ids[0].clone(), ids[1].clone());
            if fact_keys.insert(key) {
                result.facts.push(FactCandidate {
                    source_id: ids[0].clone(),
                    target_id: ids[1].clone(),
                    relation_guess: relation_guess(&sentence),
                    sentence: sentence.clone(),
                });
            }
        }
        if let Some(kind) = classify(&sentence) {
            if result.items.len() < 50 {
                result.items.push(ItemCandidate { kind, sentence: sentence.clone(), entity_ids: ids.clone() });
            }
        }
    }
    let mut known: Vec<KnownMention> = counts
        .into_iter()
        .filter_map(|(id, mentions)| {
            lookup.get(id.as_str()).map(|(name, kind)| KnownMention {
                id: id.clone(),
                name: (*name).to_owned(),
                entity_type: (*kind).to_owned(),
                mentions,
            })
        })
        .collect();
    known.sort_by(|a, b| b.mentions.cmp(&a.mentions).then(a.id.cmp(&b.id)));
    result.known_entities = known;
    let known_names: BTreeSet<String> = names.values().flatten().cloned().collect();
    result.new_entities = new_candidates(&text, &known_names);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::{classify, contains_word, relation_guess, sentences};

    #[test]
    fn words_sentences_and_kinds() {
        assert!(contains_word("the api module", "api"));
        assert!(!contains_word("rapid build", "api"));
        assert_eq!(sentences("One thing. Two things!\n- three items"), vec!["One thing", "Two things", "three items"]);
        assert_eq!(
            sentences("TODO: release 1.2.3-rc.4 installers. Edit config.toml now."),
            vec!["TODO: release 1.2.3-rc.4 installers", "Edit config.toml now"]
        );
        assert_eq!(classify("Today we finished the security audit PDF branding"), Some("done"));
        assert_eq!(classify("Login crashes on Android"), Some("bug"));
        assert_eq!(classify("We decided to use SQLite"), Some("decision"));
        assert_eq!(classify("OTP login ho gaya"), Some("done"));
        assert_eq!(classify("Backup karna hai"), Some("todo"));
        assert_eq!(classify("The sky is blue"), None);
        assert_eq!(relation_guess("api uses storage"), "uses");
    }
}
