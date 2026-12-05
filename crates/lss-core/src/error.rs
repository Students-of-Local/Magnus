use thiserror::Error;

/// Structured error type with concrete reasons, recovery hints, and zero secret echoing.
#[derive(Debug, Error)]
pub enum LssError {
    #[error("invalid URL '{url}': {reason}")]
    InvalidUrl { url: String, reason: String },

    #[error("blocked request to '{host}': {reason}")]
    SsrfBlocked { host: String, reason: String },

    #[error(
        "blocked by anti-bot challenge at '{url}': {reason}. Do not attempt to bypass CAPTCHAs; configure an authorized session or inspect manually"
    )]
    ChallengeBlocked { url: String, reason: String },

    #[error("rate limited by {provider}: {reason}")]
    RateLimited { provider: String, reason: String },

    #[error("missing credential for {provider}: set {env_var} or add it to config.toml")]
    MissingCredential { provider: String, env_var: String },

    #[error("external tool '{tool}' is not installed or not on PATH: {hint}")]
    ToolMissing { tool: String, hint: String },

    #[error("budget limit exceeded for {resource}: limit is {limit}")]
    BudgetExceeded { resource: String, limit: usize },

    #[error("upstream {provider} request failed: {message}")]
    Upstream { provider: String, message: String },

    #[error("parse failure in {source_name}: {message}")]
    Parse {
        source_name: String,
        message: String,
    },

    #[error("configuration error: {0}")]
    Config(String),

    #[error("filesystem error at '{path}': {message}")]
    Io { path: String, message: String },

    #[error("invalid argument '{field}': {message}")]
    InvalidArgument { field: String, message: String },
}

impl LssError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidUrl { .. } => "invalid_url",
            Self::SsrfBlocked { .. } => "ssrf_blocked",
            Self::ChallengeBlocked { .. } => "challenge_blocked",
            Self::RateLimited { .. } => "rate_limited",
            Self::MissingCredential { .. } => "missing_credential",
            Self::ToolMissing { .. } => "tool_missing",
            Self::BudgetExceeded { .. } => "budget_exceeded",
            Self::Upstream { .. } => "upstream_error",
            Self::Parse { .. } => "parse_error",
            Self::Config(_) => "config_error",
            Self::Io { .. } => "io_error",
            Self::InvalidArgument { .. } => "invalid_argument",
        }
    }
}

pub type Result<T> = std::result::Result<T, LssError>;
