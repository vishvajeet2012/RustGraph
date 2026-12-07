//! Refuse writes that carry a secret.
//!
//! The vault is read by every AI session and shown in the dashboard, so a
//! password, token or private key written into it is leaked. The rule "never
//! store passwords, tokens or keys" used to live only in the instructions.
//!
//! Deterministic and conservative (AGENTS.md rule 1: no AI on the server): it
//! looks for well-known key formats, private key blocks, and a password or token
//! word followed by a value that looks like one. Hashes, commit ids, environment
//! variable names and ordinary words pass. The refusal never repeats the value.

use graph_core::StorageError;

/// Prefixes of well-known keys, with the shortest body that counts and whether
/// the body may hold `-`.
const PREFIXES: [(&str, usize, &str); 18] = [
    ("github_pat_", 30, "GitHub token"),
    ("ghp_", 30, "GitHub token"),
    ("gho_", 30, "GitHub token"),
    ("ghu_", 30, "GitHub token"),
    ("ghs_", 30, "GitHub token"),
    ("ghr_", 30, "GitHub token"),
    ("glpat-", 20, "GitLab token"),
    ("sk-ant-", 30, "Anthropic API key"),
    ("sk-proj-", 30, "OpenAI API key"),
    ("sk-", 32, "API key"),
    ("sk_live_", 20, "Stripe key"),
    ("rk_live_", 20, "Stripe key"),
    ("xoxb-", 20, "Slack token"),
    ("xoxp-", 20, "Slack token"),
    ("AKIA", 16, "AWS access key"),
    ("ASIA", 16, "AWS access key"),
    ("AIza", 35, "Google API key"),
    ("npm_", 36, "npm token"),
];

/// Words after which a value is a secret when it looks like one.
const SECRET_WORDS: [&str; 12] = [
    "password", "passwd", "pwd", "passphrase", "passcode", "secret", "token", "apikey", "api_key", "api-key",
    "access_key", "private_key",
];

/// Words that may sit between the secret word and its value.
const LINK_WORDS: [&str; 6] = ["is", "was", "=", ":", "hai", "tha"];

fn body_ok(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn token_chars(c: char) -> bool {
    !(c.is_whitespace() || matches!(c, '"' | '\'' | '`' | ',' | ';' | '(' | ')' | '<' | '>' | '[' | ']' | '{' | '}' | '|'))
}

/// A known key format at the start of `token`.
fn known_key(token: &str) -> Option<&'static str> {
    for (prefix, min_body, kind) in PREFIXES {
        if let Some(body) = token.strip_prefix(prefix) {
            let body: String = body.chars().take_while(|c| body_ok(*c)).collect();
            let upper_only = matches!(prefix, "AKIA" | "ASIA");
            let fits = if upper_only {
                body.len() >= min_body && body.chars().take(min_body).all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            } else {
                body.len() >= min_body && body.chars().any(|c| c.is_ascii_digit()) && body.chars().any(|c| c.is_ascii_alphabetic())
            };
            if fits {
                return Some(kind);
            }
        }
    }
    // A JSON Web Token: three base64url parts, the first two starting with eyJ.
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() == 3
        && parts[0].starts_with("eyJ")
        && parts[1].starts_with("eyJ")
        && parts.iter().all(|part| part.len() >= 10 && part.chars().all(body_ok))
    {
        return Some("JSON Web Token");
    }
    None
}

/// A value that looks like a password or token rather than a word, a path, a
/// placeholder, an environment variable name or a hash.
fn looks_secret(value: &str) -> bool {
    let value = value.trim_matches(|c: char| matches!(c, '.' | ',' | ':' | ';' | '!' | '?'));
    let length = value.chars().count();
    if !(6..=200).contains(&length) {
        return false;
    }
    if value.contains("://") || value.starts_with('/') || value.starts_with('$') || value.starts_with('%') || value.contains('*') {
        return false;
    }
    // ENV_VAR_NAMES and hex digests (sha, blake3, commit ids) are not secrets.
    if value.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') {
        return false;
    }
    if value.chars().all(|c| c.is_ascii_hexdigit()) {
        return false;
    }
    let digits = value.chars().any(|c| c.is_ascii_digit());
    let letters = value.chars().any(|c| c.is_alphabetic());
    let symbols = value.chars().any(|c| !c.is_alphanumeric() && c != '-' && c != '_' && c != '.');
    let mixed_case = value.chars().any(|c| c.is_lowercase()) && value.chars().any(|c| c.is_uppercase());
    (digits && letters) || (letters && symbols) || (mixed_case && length >= 12) || (digits && length >= 8 && !value.contains('.'))
}

/// A PEM private key: the header, a line break, then key material (or a
/// header line such as Proc-Type), not just the header named in a sentence.
fn private_key_block(text: &str) -> bool {
    let mut rest = text;
    while let Some(at) = rest.find("PRIVATE KEY-----") {
        let after = &rest[at + "PRIVATE KEY-----".len()..];
        let body = after.trim_start_matches([' ', '\t', '\r']);
        if let Some(body) = body.strip_prefix('\n').or_else(|| body.strip_prefix("\\n")) {
            let run = body
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | ':' | '-' | ',' | ' '))
                .filter(|c| c.is_ascii_alphanumeric())
                .count();
            if run >= 20 {
                return true;
            }
        }
        rest = after;
    }
    false
}

/// The kind of secret found in `text`, if any.
pub fn find_secret(text: &str) -> Option<&'static str> {
    if private_key_block(text) {
        return Some("private key");
    }
    let tokens: Vec<&str> = text.split(|c: char| !token_chars(c)).filter(|t| !t.is_empty()).collect();
    for (index, token) in tokens.iter().enumerate() {
        if let Some(kind) = known_key(token) {
            return Some(kind);
        }
        if url_password(token) {
            return Some("password in a URL");
        }
        // Bearer <token>
        if token.eq_ignore_ascii_case("bearer") {
            if let Some(next) = tokens.get(index + 1) {
                if next.len() >= 20 && next.chars().all(|c| body_ok(c) || c == '.') && looks_secret(next) {
                    return Some("bearer token");
                }
            }
        }
        // password=value, token:value
        let lower = token.to_ascii_lowercase();
        if let Some(split) = lower.find(['=', ':']) {
            let (word, rest) = (&lower[..split], &token[split + 1..]);
            if SECRET_WORDS.iter().any(|w| word.ends_with(w)) && !word.contains("token_") && looks_secret(rest) {
                return Some("password or token");
            }
        }
        // password is value, token: value, password = value
        let word = lower.trim_end_matches([':', '=']);
        if SECRET_WORDS.contains(&word) {
            let mut at = index + 1;
            let mut hops = 0;
            while hops < 2 && tokens.get(at).is_some_and(|next| LINK_WORDS.contains(&next.to_ascii_lowercase().as_str())) {
                at += 1;
                hops += 1;
            }
            let linked = hops > 0 || lower.ends_with(':') || lower.ends_with('=');
            if linked && tokens.get(at).is_some_and(|value| looks_secret(value)) {
                return Some("password or token");
            }
        }
    }
    None
}

tokio::task_local! {
    static SECRETS_ALLOWED: bool;
}

/// Run `work` with the secret check switched off.
///
/// Only for a write the user asked for in so many words ("save this password"):
/// the MCP layer turns it on when a tool call carries `allow_secret: true`. Every
/// other write, and every write outside this scope, is still checked.
pub async fn allow_secrets<F: std::future::Future>(work: F) -> F::Output {
    SECRETS_ALLOWED.scope(true, work).await
}

fn secrets_allowed() -> bool {
    SECRETS_ALLOWED.try_with(|allowed| *allowed).unwrap_or(false)
}

/// A password inside a URL: `scheme://user:password@host`. A placeholder such as
/// `<password>`, `${DB_PASS}`, `****` or the word `password` is not one.
fn url_password(token: &str) -> bool {
    let Some(at) = token.find("://") else { return false };
    let rest = &token[at + 3..];
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let Some(userinfo_end) = authority.rfind('@') else { return false };
    let userinfo = &authority[..userinfo_end];
    let Some((_, password)) = userinfo.split_once(':') else { return false };
    if password.is_empty() || password.starts_with(['<', '$', '%', '{']) || password.chars().all(|c| c == '*' || c == 'x' || c == 'X') {
        return false;
    }
    let lower = password.to_ascii_lowercase();
    !matches!(lower.as_str(), "password" | "pass" | "pwd" | "secret" | "changeme")
}

/// Refuse `text` when it holds a secret, naming the field and the kind only.
/// Inside `allow_secrets` (the user asked for it) the check is skipped.
pub fn refuse_secret(field: &str, text: &str) -> Result<(), StorageError> {
    if secrets_allowed() {
        return Ok(());
    }
    match find_secret(text) {
        None => Ok(()),
        Some(kind) => Err(StorageError::Constraint(format!(
            "refused: {field} looks like it contains a secret ({kind}). Never store passwords, tokens or keys; \
             write where the secret is kept instead (for example: the token is in the RUSTGRAPH_TOKEN environment variable).              If the user asked in so many words to save it, repeat the call with allow_secret: true"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::find_secret;

    /// Token-shaped samples are joined from pieces, so no real-looking secret is written in this file.
    fn join(parts: &[&str]) -> String {
        parts.concat()
    }

    #[test]
    fn known_keys_and_private_keys_are_found() {
        let samples = [
            join(&["token ", "ghp_", "Aa1Bb2Cc3Dd4Ee5Ff6Gg7Hh8Ii9Jj0Kk1Ll2"]),
            join(&["github", "_pat_", "11AAAAAAA0aaaaaaaaaaaa_AAAAAAAAAAAAAAAAAAAAAAAAAAA"]),
            join(&["key sk-", "ant-", "api03-AbCdEf0123456789AbCdEf0123456789xyz"]),
            join(&["aws AK", "IAIOSFODNN7EXAMPLE in env"]),
            join(&["use xo", "xb-", "1234567890-abcdefghijABCDEF here"]),
            join(&["-----BEGIN OPENSSH", " PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\n-----END OPENSSH PRIVATE KEY-----"]),
            "Authorization: Bearer abcDEF0123456789ghiJKL0123".to_string(),
            join(&["jwt ey", "JhbGciOiJIUzI1NiJ9.", "eyJzdWIiOiIxMjM0NTY3ODkwIn0.", "dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U"]),
        ];
        for text in &samples {
            assert!(find_secret(text).is_some(), "{text}");
        }
    }

    #[test]
    fn passwords_after_a_word_are_found() {
        for text in [
            "the admin password is 9x8Kq2LmZp",
            "login this password : Sample@1234",
            "password=Sample@1234",
            "DB_PASSWORD=s3cr3tValue!",
            "token: 5f2b9c8e-AbCd-4e1f-9a7b-0c1d2e3f4a5b",
            "5551234567 password hai: yes, password hai 5551234567x",
            "api_key = AbCdEfGhIjKlMnOp1234",
            "db is mongodb+srv://app_user:Xy7pQ2wLm9@cluster0.example.net/prod",
            "postgres://admin:hunter22@10.0.0.5:5432/app",
        ] {
            assert!(find_secret(text).is_some(), "{text}");
        }
    }

    #[test]
    fn ordinary_text_passes() {
        for text in [
            "The vault password was changed at the owner's request.",
            "Its bearer token comes from the RUSTGRAPH_TOKEN user environment variable.",
            "token_blake3_hex is the hash of the token in config.toml",
            "Commit 8a0a309f281f42ce16d37cb4ccad221590ba08c8 has the version bump.",
            "sha256 4981511aead5c2a755e1c8fdb71c4c9bc066c9044c4e6496c6fb3e951946350e",
            "The admin password stays only in the server's service config.",
            "password: see the RUSTGRAPH_TOKEN environment variable",
            "Released 1.2.3-rc.4; task-1234 and sk-learn are fine; ask the user for the password.",
            "Read ADMIN_API_TOKEN from the service environment into a temp header file; never print the token.",
            "token: <hidden>",
            "DATABASE_URL is mongodb+srv://app_user:<password>@cluster0.example.net/prod",
            "connect to mongodb+srv://cluster0.example.net/prod with the env password",
            "https://user@github.com/org/repo.git and http://127.0.0.1:8080/mcp",
            "url mongodb://user:${DB_PASS}@host/db",
            "password is ********",
            "refuse -----BEGIN ... PRIVATE KEY----- blocks, password/passwd/token followed by a value",
        ] {
            assert_eq!(find_secret(text), None, "{text}");
        }
    }

    #[tokio::test]
    async fn allow_secrets_skips_the_check_only_inside_its_scope() {
        use super::{allow_secrets, refuse_secret};
        let text = "password=Sample@1234";
        assert!(refuse_secret("fact", text).is_err());
        assert!(allow_secrets(async { refuse_secret("fact", text) }).await.is_ok());
        assert!(refuse_secret("fact", text).is_err());
    }
}
