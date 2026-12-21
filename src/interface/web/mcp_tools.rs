//! The tools an MCP server offers, for choosing the enabled ones in the
//! settings page as `ano mcp edit` does in a terminal. The choice is saved
//! with the other settings (`settings::save_settings`).

use super::{error_response, saved_config, WebState};
use crate::infrastructure::mcp::{list_server_tools, redact_urls};
use axum::{extract::State, http::StatusCode, response::IntoResponse, response::Response, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Deserialize)]
pub(super) struct ToolsRequest {
    label: String,
}

/// Connect to the server `label` as the config file has it now, and answer
/// with every tool it offers: whether the config enables it (`enabled`),
/// whether enabling it has an effect (`available`, not so for a tool missing
/// from the server's `tool_catalog`), and whether the policy of the user
/// allows it (`allowed`). `unknown` are the names in the config that the
/// server does not offer.
///
/// A `POST`, since it may start the process of a stdio server: a page of
/// another site can send a `GET`.
pub(super) async fn list_tools(
    State(state): State<Arc<WebState>>,
    Json(request): Json<ToolsRequest>,
) -> Response {
    let saved = match saved_config(&state).await {
        Ok(saved) => saved,
        Err(response) => return response,
    };
    let config = saved.as_ref().unwrap_or(&state.config);
    let label = &request.label;
    let Some(server) = config
        .mcp_servers
        .iter()
        .find(|server| server.label == *label)
    else {
        return error_response(
            StatusCode::NOT_FOUND,
            &format!("unknown MCP server '{label}'"),
        );
    };
    let tools = match list_server_tools(server, &state.oauth).await {
        Ok(tools) => tools,
        Err(error) => {
            return error_response(StatusCode::BAD_GATEWAY, &redact_urls(&format!("{error:#}")))
        }
    };
    let policy = config.policy_for(&state.user, &[]);
    let listed: Vec<Value> = tools
        .iter()
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "enabled": server.offers_tool(&tool.name),
                "available": server.can_offer_tool(&tool.name),
                "allowed": !policy.is_mcp_tool_disabled(label, &tool.name)
                    && policy.is_mcp_tool_allowed(label, &tool.name),
            })
        })
        .collect();
    Json(json!({"label": label, "tools": listed, "unknown": server.unknown_tools(&tools)}))
        .into_response()
}
