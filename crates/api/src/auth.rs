use crate::state::AppState;
use crate::ApiError;

/// The account for this request. `legacy` is the config token while no accounts exist (tests).
#[derive(Debug, Clone)]
pub struct Principal {
    pub id: String,
    pub is_admin: bool,
    pub legacy: bool,
}

tokio::task_local! {
    pub static PRINCIPAL: Principal;
}

pub fn principal() -> Result<Principal, ApiError> {
    PRINCIPAL.try_with(|value| value.clone()).map_err(|_| ApiError::Unauthorized)
}

pub async fn allow_group(state: &AppState, group_id: &str) -> Result<(), ApiError> {
    check_group(&state.config.allowed_group_ids, group_id)?;
    let principal = principal()?;
    if principal.legacy {
        return Ok(());
    }
    match storage::group_owner(&state.pool, group_id).await? {
        None => return Ok(()),
        Some(None) if principal.is_admin => return Ok(()),
        Some(Some(owner)) if owner == principal.id => return Ok(()),
        _ => {}
    }
    if storage::group_shared_with(&state.pool, group_id, &principal.id).await? {
        Ok(())
    } else {
        Err(ApiError::Forbidden)
    }
}

pub fn check_bearer(header: Option<&str>, expected_hex: &str) -> Result<(), ApiError> {
    let Some(header) = header else {
        return Err(ApiError::Unauthorized);
    };
    let Some(token) = header.strip_prefix("Bearer ") else {
        return Err(ApiError::Unauthorized);
    };
    if token.is_empty() || token.chars().any(char::is_whitespace) {
        return Err(ApiError::Unauthorized);
    }
    let digest = blake3::hash(token.as_bytes());
    let expected = decode_hex(expected_hex).unwrap_or_else(|| vec![0; 32]);
    let actual = digest.as_bytes();
    if expected.len() != actual.len() || !constant_time_eq(&expected, actual) {
        return Err(ApiError::Unauthorized);
    }
    Ok(())
}

/// A group is allowed when it is listed, or when the list contains "*" and the id is
/// well formed (1-64 of a-z, 0-9, '.', '_', '-'). "*" lets each project have its own group
/// without editing the server config.
pub fn check_group(allowed: &[String], group_id: &str) -> Result<(), ApiError> {
    if allowed.iter().any(|allowed_id| allowed_id == group_id) {
        return Ok(());
    }
    if allowed.iter().any(|allowed_id| allowed_id == "*") && valid_group_id(group_id) {
        return Ok(());
    }
    Err(ApiError::Forbidden)
}

pub fn valid_group_id(group_id: &str) -> bool {
    !group_id.is_empty()
        && group_id.len() <= 64
        && group_id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
}

/// The group used when a request does not name one: the first listed group that is not "*".
pub fn default_group(allowed: &[String]) -> Option<&str> {
    allowed.iter().map(String::as_str).find(|id| *id != "*")
}

fn decode_hex(value: &str) -> Option<Vec<u8>> {
    if value.len() != 64 || !value.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(32);
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let high = from_hex(bytes[index])?;
        let low = from_hex(bytes[index + 1])?;
        out.push((high << 4) | low);
        index += 2;
    }
    Some(out)
}

fn from_hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (left_byte, right_byte) in left.iter().zip(right.iter()) {
        diff |= left_byte ^ right_byte;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::{check_bearer, check_group};

    #[test]
    fn wrong_token_error_does_not_contain_the_secret() {
        let digest = blake3::hash(b"test-token");
        let err = check_bearer(Some("Bearer super-secret-token"), &digest.to_hex().to_string())
            .expect_err("wrong token");
        let rendered = err.to_string();
        assert_eq!(rendered, "unauthorized");
        assert!(!rendered.contains("super-secret-token"));
    }

    #[test]
    fn group_outside_the_allow_list_is_forbidden() {
        let allowed = vec!["g".to_owned()];
        assert!(check_group(&allowed, "g").is_ok());
        assert!(check_group(&allowed, "other").is_err());
        assert!(check_group(&[], "g").is_err());
    }
}
