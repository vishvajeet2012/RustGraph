//! LLM provider boundary. A disabled config does not build a provider.

use std::net::IpAddr;
use std::time::Duration;

use async_trait::async_trait;
use url::Url;

pub const MAX_RETRIES: u32 = 2;
pub const EXTRACTION_TIMEOUT: Duration = Duration::from_secs(30);
pub const RESOLUTION_TIMEOUT: Duration = Duration::from_secs(10);
pub const CONTRADICTION_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractionRequest {
    pub episode_id: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractionResponse {
    pub raw_json: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolutionRequest {
    pub left_name: String,
    pub right_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolutionResponse {
    pub same_entity: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContradictionRequest {
    pub left_fact: String,
    pub right_fact: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContradictionResponse {
    pub relation: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LlmError {
    Rejected(String),
    Unavailable(String),
}

impl std::fmt::Display for LlmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected(message) | Self::Unavailable(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for LlmError {}

#[async_trait]
pub trait LlmProvider: Send + Sync {
    async fn extract_episode(&self, req: ExtractionRequest) -> Result<ExtractionResponse, LlmError>;
    async fn resolve_entity_pair(
        &self,
        req: ResolutionRequest,
    ) -> Result<ResolutionResponse, LlmError>;
    async fn detect_contradiction(
        &self,
        req: ContradictionRequest,
    ) -> Result<ContradictionResponse, LlmError>;
}

#[derive(Debug, Clone)]
pub struct LlmConfig {
    pub enabled: bool,
    pub base_url: String,
    pub api_key: String,
    pub allow_private_ips: bool,
}

#[derive(Debug)]
pub struct ProviderHandle {
    inner: Option<ConfiguredProvider>,
}

impl ProviderHandle {
    pub fn build(config: &LlmConfig) -> Result<Self, LlmError> {
        if !config.enabled {
            return Ok(Self { inner: None });
        }
        validate_endpoint(&config.base_url, config.allow_private_ips)?;
        Ok(Self {
            inner: Some(ConfiguredProvider {
                base_url: config.base_url.clone(),
                api_key: config.api_key.clone(),
            }),
        })
    }

    pub fn get(&self) -> Option<&ConfiguredProvider> {
        self.inner.as_ref()
    }
}

#[derive(Debug)]
pub struct ConfiguredProvider {
    base_url: String,
    api_key: String,
}

impl ConfiguredProvider {
    pub fn redacted_target(&self) -> String {
        redact(&self.api_key, &self.base_url)
    }
}

#[async_trait]
impl LlmProvider for ConfiguredProvider {
    async fn extract_episode(&self, req: ExtractionRequest) -> Result<ExtractionResponse, LlmError> {
        self.note();
        let _ = req;
        Err(LlmError::Unavailable(
            "outbound llm transport is not used by the vault".into(),
        ))
    }

    async fn resolve_entity_pair(
        &self,
        req: ResolutionRequest,
    ) -> Result<ResolutionResponse, LlmError> {
        self.note();
        let _ = req;
        Err(LlmError::Unavailable(
            "outbound llm transport is not used by the vault".into(),
        ))
    }

    async fn detect_contradiction(
        &self,
        req: ContradictionRequest,
    ) -> Result<ContradictionResponse, LlmError> {
        self.note();
        let _ = req;
        Err(LlmError::Unavailable(
            "outbound llm transport is not used by the vault".into(),
        ))
    }
}

impl ConfiguredProvider {
    fn note(&self) {
        let target = self.redacted_target();
        tracing::info!(target = %target, "llm provider call");
    }
}

pub fn redact(secret: &str, message: &str) -> String {
    if secret.is_empty() {
        return message.to_string();
    }
    message.replace(secret, "[redacted]")
}

pub fn validate_endpoint(raw: &str, allow_private_ips: bool) -> Result<(), LlmError> {
    let url = Url::parse(raw).map_err(|_| LlmError::Rejected("endpoint url is invalid".into()))?;
    if url.scheme() != "https" && url.scheme() != "http" {
        return Err(LlmError::Rejected("endpoint scheme is not http".into()));
    }
    let host = url
        .host_str()
        .ok_or_else(|| LlmError::Rejected("endpoint host is missing".into()))?;
    if !allow_private_ips && is_blocked_host(host) {
        return Err(LlmError::Rejected(
            "private endpoints are blocked".into(),
        ));
    }
    Ok(())
}

fn is_blocked_host(host: &str) -> bool {
    let normalized = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if matches!(
        normalized.as_str(),
        "localhost" | "localhost.localdomain" | "metadata.google.internal"
    ) {
        return true;
    }
    match normalized.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.octets()[0] == 0
        }
        Ok(IpAddr::V6(ip)) => ip.is_loopback() || ip.is_unspecified() || is_unique_local(ip),
        Err(_) => false,
    }
}

fn is_unique_local(ip: std::net::Ipv6Addr) -> bool {
    let first = ip.segments()[0];
    (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
}

pub async fn with_retries<T, F, Fut>(mut operation: F) -> Result<T, LlmError>
where
    F: FnMut(u32) -> Fut,
    Fut: std::future::Future<Output = Result<T, LlmError>>,
{
    let mut last = LlmError::Unavailable("retry budget exhausted".into());
    for attempt in 0..=MAX_RETRIES {
        match operation(attempt).await {
            Ok(value) => return Ok(value),
            Err(err) => last = err,
        }
    }
    Err(last)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tracing::field::{Field, Visit};
    use tracing::span::{Attributes, Id, Record};
    use tracing::{Event, Metadata, Subscriber};

    use super::*;

    #[test]
    fn disabled_config_builds_no_provider() {
        let handle = ProviderHandle::build(&LlmConfig {
            enabled: false,
            base_url: "http://127.0.0.1:11434".into(),
            api_key: "sk-secret".into(),
            allow_private_ips: false,
        })
        .unwrap();
        assert!(handle.get().is_none());
    }

    #[test]
    fn private_url_is_rejected_unless_allowed() {
        let blocked = ProviderHandle::build(&LlmConfig {
            enabled: true,
            base_url: "http://127.0.0.1:11434/v1".into(),
            api_key: "sk-secret".into(),
            allow_private_ips: false,
        });
        assert!(blocked.is_err());
        let allowed = ProviderHandle::build(&LlmConfig {
            enabled: true,
            base_url: "http://10.0.0.8/v1".into(),
            api_key: "sk-secret".into(),
            allow_private_ips: true,
        })
        .unwrap();
        assert!(allowed.get().is_some());
    }

    #[test]
    fn tracing_event_redacts_the_api_key() {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let subscriber = Capture(lines.clone());
        tracing::subscriber::with_default(subscriber, || {
            let handle = ProviderHandle::build(&LlmConfig {
                enabled: true,
                base_url: "https://example.test/v1?key=sk-secret".into(),
                api_key: "sk-secret".into(),
                allow_private_ips: false,
            })
            .unwrap();
            let provider = handle.get().unwrap();
            tracing::info!(target = %provider.redacted_target(), "llm request");
        });
        let stored = lines.lock().unwrap().join(" ");
        assert!(stored.contains("[redacted]"));
        assert!(!stored.contains("sk-secret"));
    }

    #[tokio::test]
    async fn retries_stop_after_two() {
        let attempts = Mutex::new(0u32);
        let result = with_retries(|attempt| {
            let attempts = &attempts;
            async move {
                *attempts.lock().unwrap() += 1;
                let _ = attempt;
                Err::<(), _>(LlmError::Unavailable("down".into()))
            }
        })
        .await;
        assert!(result.is_err());
        assert_eq!(*attempts.lock().unwrap(), MAX_RETRIES + 1);
        assert_eq!(EXTRACTION_TIMEOUT, Duration::from_secs(30));
        assert_eq!(RESOLUTION_TIMEOUT, Duration::from_secs(10));
        assert_eq!(CONTRADICTION_TIMEOUT, Duration::from_secs(10));
    }

    struct Capture(Arc<Mutex<Vec<String>>>);

    struct Line(Arc<Mutex<Vec<String>>>);

    impl Visit for Line {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            if field.name() == "target" {
                self.0.lock().unwrap().push(format!("{value:?}"));
            }
        }
    }

    impl Subscriber for Capture {
        fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _span: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }
        fn record(&self, _span: &Id, _values: &Record<'_>) {}
        fn record_follows_from(&self, _span: &Id, _follows: &Id) {}
        fn event(&self, event: &Event<'_>) {
            event.record(&mut Line(self.0.clone()));
        }
        fn enter(&self, _span: &Id) {}
        fn exit(&self, _span: &Id) {}
    }
}
