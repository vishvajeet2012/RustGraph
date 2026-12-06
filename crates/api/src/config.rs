use serde::Deserialize;

use crate::ApiError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppConfig {
    pub bind: String,
    pub mode: String,
    pub llm_enabled: bool,
    pub body_limit_bytes: usize,
    pub token_blake3_hex: String,
    pub allowed_group_ids: Vec<String>,
    /// The first admin account, created from the config token on first start.
    pub admin_id: String,
    pub admin_name: String,
    pub admin_email: String,
}

#[derive(Debug, Deserialize)]
struct RawConfig {
    server: ServerRaw,
    llm: LlmRaw,
    limits: LimitsRaw,
    auth: AuthRaw,
}

#[derive(Debug, Deserialize)]
struct ServerRaw {
    bind: String,
    mode: String,
}

#[derive(Debug, Deserialize)]
struct LlmRaw {
    enabled: bool,
}

#[derive(Debug, Deserialize)]
struct LimitsRaw {
    body_limit_bytes: usize,
}

#[derive(Debug, Deserialize)]
struct AuthRaw {
    token_blake3_hex: String,
    allowed_group_ids: Vec<String>,
    #[serde(default = "default_admin_id")]
    admin_id: String,
    #[serde(default = "default_admin_name")]
    admin_name: String,
    #[serde(default = "default_admin_email")]
    admin_email: String,
}

fn default_admin_id() -> String {
    "admin".into()
}

fn default_admin_name() -> String {
    "Admin".into()
}

fn default_admin_email() -> String {
    "admin@example.com".into()
}

pub fn load_config_str(text: &str) -> Result<AppConfig, ApiError> {
    let raw: RawConfig = toml::from_str(text)
        .map_err(|err| ApiError::BadRequest(format!("config parse failed: {err}")))?;
    if raw.server.mode != "memory-vault" && raw.server.mode != "full" {
        return Err(ApiError::BadRequest("mode must be memory-vault or full".into()));
    }
    if raw.limits.body_limit_bytes == 0 {
        return Err(ApiError::BadRequest("body limit must be positive".into()));
    }
    Ok(AppConfig {
        bind: raw.server.bind,
        mode: raw.server.mode,
        llm_enabled: raw.llm.enabled,
        body_limit_bytes: raw.limits.body_limit_bytes,
        token_blake3_hex: raw.auth.token_blake3_hex.to_ascii_lowercase(),
        allowed_group_ids: raw.auth.allowed_group_ids,
        admin_id: raw.auth.admin_id,
        admin_name: raw.auth.admin_name,
        admin_email: raw.auth.admin_email,
    })
}

pub fn load_config_file(path: &std::path::Path) -> Result<AppConfig, ApiError> {
    let text = std::fs::read_to_string(path)
        .map_err(|err| ApiError::BadRequest(format!("config read failed: {err}")))?;
    load_config_str(&text)
}
