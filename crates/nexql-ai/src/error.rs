use thiserror::Error;

#[derive(Debug, Error)]
pub enum AiError {
    #[error("Privacy policy blocked request: {0}")]
    PrivacyBlocked(String),

    #[error("Monthly AI budget exceeded ({spent:.2} / {limit:.2} USD)")]
    BudgetExceeded { spent: f64, limit: f64 },

    #[error("AI provider `{0}` is not configured: {1}")]
    ProviderNotConfigured(String, String),

    #[error("HTTP transport error: {0}")]
    Http(String),

    #[error("Malformed provider JSON response: {0}")]
    Json(String),

    #[error("Unsupported provider response format: {0}")]
    UnsupportedProvider(String),
}
