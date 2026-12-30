//! AI provider client, 5-layer `PrivacyBoundary`, prompt-injection wrapping,
//! and monthly cost controls for NexQL Desktop.

pub mod agent;
pub mod cost;
pub mod error;
pub mod gateway;
pub mod privacy;
pub mod provider;

pub use cost::{BudgetStatus, BudgetTracker, estimate_tokens};
pub use error::AiError;
pub use privacy::{
    MASKED, OutboundPayload, PrivacyBoundary, SanitizedPayload, is_identifier_column,
    mask_row_data, redact_phi_patterns, scrub_error_values, scrub_plan_literals,
    scrub_sql_literals, wrap_untrusted_db_content,
};
pub use provider::{
    AiClient, AiMessage, AiProviderConfig, AiProviderKind, AiResponse, BuiltAiRequest,
    DEFAULT_TIMEOUT, StreamedBody, Wire, auth_headers, build_request_json, parse_model_list,
    parse_response_json, resolve_api_key, resolve_effective_api_key,
};
