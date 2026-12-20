//! The models the default provider offers, for registering one in a form.

use super::{error_response, WebState};
use crate::{harness::models::connect_provider, infrastructure::mcp::redact_urls};
use axum::{extract::State, http::StatusCode, response::IntoResponse, response::Response, Json};
use serde_json::json;
use std::sync::Arc;

/// `models` is `null` when the endpoint does not list them; `provider` is
/// the provider that lists them.
pub(super) async fn list_models(State(state): State<Arc<WebState>>) -> Response {
    let config = &state.config;
    let provider = config.default_provider();
    let listed = match connect_provider(config, provider) {
        Ok(client) => client.list_models().await,
        Err(error) => Err(error),
    };
    match listed {
        Ok(models) => Json(json!({"models": models, "provider": provider})).into_response(),
        Err(error) => error_response(StatusCode::BAD_GATEWAY, &redact_urls(&format!("{error:#}"))),
    }
}
