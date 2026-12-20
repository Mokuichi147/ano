//! The models a provider offers, for registering one in a form.

use super::{error_response, WebState};
use crate::{
    config::AppConfig, harness::models::connect_provider, infrastructure::mcp::redact_urls,
};
use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    response::Response,
    Json,
};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

#[derive(Deserialize)]
pub(super) struct ModelsQuery {
    /// The provider to ask; the one of `[agent]` when left out.
    provider: Option<String>,
}

/// `models` is `null` when the endpoint does not list them and the provider
/// names none under `models`; `provider` is
/// the provider that lists them. The provider is read as the config file
/// has it now, so one saved a moment ago lists without a restart.
pub(super) async fn list_models(
    State(state): State<Arc<WebState>>,
    Query(query): Query<ModelsQuery>,
) -> Response {
    let path = state.config_path.clone();
    let saved = match tokio::task::spawn_blocking(move || {
        path.exists().then(|| AppConfig::load(&path)).transpose()
    })
    .await
    {
        Ok(Ok(saved)) => saved,
        Ok(Err(error)) => {
            return error_response(StatusCode::CONFLICT, &format!("{error:#}"));
        }
        Err(_) => {
            return error_response(StatusCode::INTERNAL_SERVER_ERROR, "reading settings failed")
        }
    };
    let config = saved.as_ref().unwrap_or(&state.config);
    let provider = query
        .provider
        .unwrap_or_else(|| config.default_provider().to_string());
    let listed = match connect_provider(config, &provider) {
        Ok(client) => client.list_models().await,
        Err(error) => Err(error),
    };
    // With the provider's own `models`, which one that does not list its
    // models (a ChatGPT subscription) offers instead.
    let candidates = config
        .provider_settings(&provider)
        .map(|settings| settings.models)
        .unwrap_or_default();
    let listed = listed.map(|listed| {
        if listed.is_none() && candidates.is_empty() {
            return None;
        }
        let mut names: Vec<String> = listed.into_iter().flatten().chain(candidates).collect();
        names.sort();
        names.dedup();
        Some(names)
    });
    match listed {
        Ok(models) => Json(json!({"models": models, "provider": provider})).into_response(),
        Err(error) => error_response(StatusCode::BAD_GATEWAY, &redact_urls(&format!("{error:#}"))),
    }
}
