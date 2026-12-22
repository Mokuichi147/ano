//! The tools an MCP server offers, for choosing the enabled ones in the
//! settings page as `ano mcp edit` does in a terminal. The choice is saved
//! with the other settings (`settings::save_settings`).

use super::{error_response, saved_config, WebState};
use crate::{
    config::AppConfig,
    domain::mcp::{McpServerConfig, McpToolCatalog},
    infrastructure::{
        mcp::{list_server_tools, redact_urls, saved_server_tools},
        mcp_tools::McpToolStore,
    },
};
use axum::{extract::State, http::StatusCode, response::IntoResponse, response::Response, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Deserialize)]
pub(super) struct ToolsRequest {
    label: String,
}

/// Connect to the server `label` as the config file has it now, keep the
/// tools it offers for the runs that follow, and answer with them
/// ([`listing`]).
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
    match list_server_tools(server, &state.oauth, &state.tool_store).await {
        Ok(tools) => Json(listing(config, &state.user, server, &tools)).into_response(),
        Err(error) => error_response(StatusCode::BAD_GATEWAY, &redact_urls(&format!("{error:#}"))),
    }
}

/// The tools of every server of `config` that ano has connected to before,
/// as they were then.
pub(super) fn saved_listings(config: &AppConfig, user: &str, store: &McpToolStore) -> Vec<Value> {
    config
        .mcp_servers
        .iter()
        .filter_map(|server| {
            let tools = saved_server_tools(server, store)?;
            Some(listing(config, user, server, &tools))
        })
        .collect()
}

/// Every tool in `tools`, which `server` offers: whether the config enables
/// it (`enabled`), whether enabling it has an effect (`available`, not so for
/// a tool missing from the server's `tool_catalog`), and whether the policy
/// of `user` allows it (`allowed`). `unknown` are the names in the config
/// that the server does not offer.
fn listing(
    config: &AppConfig,
    user: &str,
    server: &McpServerConfig,
    tools: &[McpToolCatalog],
) -> Value {
    let label = &server.label;
    let policy = config.policy_for(user, &[]);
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
    json!({"label": label, "tools": listed, "unknown": server.unknown_tools(tools)})
}
