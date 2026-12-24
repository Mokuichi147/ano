//! OAuth login to an MCP server from the settings page, for the apps, where
//! `ano mcp login` cannot run. The page starts a login, opens the URL it is
//! answered with, and waits for the login to finish. The authorization
//! server sends the browser back to a listener on 127.0.0.1, so the browser
//! must run on the device that runs ano.

use super::{error_response, saved_config, WebState};
use crate::infrastructure::mcp::{list_server_tools, redact_urls};
use anyhow::Result;
use axum::{extract::State, http::StatusCode, response::IntoResponse, response::Response, Json};
use serde::Deserialize;
use serde_json::json;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use tokio::{
    sync::oneshot,
    task::{AbortHandle, JoinHandle},
};

/// The login in progress. A new one replaces it, so at most one listener
/// waits for a callback.
pub(super) struct McpLogin {
    id: u64,
    label: String,
    /// The running ano has not connected to the server as saved, so its
    /// tools come only after a restart.
    restart: bool,
    abort: AbortHandle,
    /// Taken by the request that waits for it. Done when the credentials
    /// are saved; then the number of tools, or why ano could not list them.
    done: Option<JoinHandle<Result<Result<usize, String>>>>,
}

impl McpLogin {
    /// Whether the user has not finished it.
    pub(super) fn goes_on(&self) -> bool {
        !self.abort.is_finished()
    }
}

#[cfg(test)]
impl McpLogin {
    /// Whether a request waits for it.
    pub(super) fn awaited(&self) -> bool {
        self.done.is_none()
    }
}

static NEXT_LOGIN: AtomicU64 = AtomicU64::new(1);

#[derive(Deserialize)]
pub(super) struct LoginRequest {
    label: String,
}

/// Start logging in to the server `label` as the config file has it now,
/// and answer with the URL where the user authorizes ano.
pub(super) async fn start_login(
    State(state): State<Arc<WebState>>,
    Json(request): Json<LoginRequest>,
) -> Response {
    let saved = match saved_config(&state).await {
        Ok(saved) => saved,
        Err(response) => return response,
    };
    let config = saved.as_ref().unwrap_or(&state.config);
    let label = request.label;
    let Some(server) = config
        .mcp_servers
        .iter()
        .find(|server| server.label == label)
        .cloned()
    else {
        return error_response(
            StatusCode::NOT_FOUND,
            &format!("unknown MCP server '{label}'"),
        );
    };
    if !server.oauth {
        return error_response(
            StatusCode::BAD_REQUEST,
            &format!("MCP server '{label}' does not use OAuth"),
        );
    }
    let restart = !state.config.mcp_servers.iter().any(|running| {
        running.enabled && running.label == label && running.url == server.url && running.oauth
    });
    cancel(&state).await;

    let (url_sender, url_receiver) = oneshot::channel::<String>();
    let store = state.oauth.clone();
    let saved = state.tool_store.clone();
    let task = tokio::spawn(async move {
        store
            .login(&server, move |url| {
                url_sender.send(url.to_string()).ok();
            })
            .await?;
        // Another account may be offered other tools.
        saved.remove(&server);
        // Connect once, so that a login the server does not accept is
        // reported now rather than in the next conversation. The login
        // stands even when this fails: the server may only be slow.
        Ok(list_server_tools(&server, &store, &saved)
            .await
            .map(|tools| tools.len())
            .map_err(|error| redact_urls(&format!("{error:#}")).into_owned()))
    });
    let Ok(url) = url_receiver.await else {
        // The login ended before it had a URL to show.
        let message = match task.await {
            Ok(Err(error)) => redact_urls(&format!("{error:#}")).into_owned(),
            _ => "the login stopped before it could start".to_string(),
        };
        return error_response(StatusCode::BAD_GATEWAY, &message);
    };
    let login = McpLogin {
        id: NEXT_LOGIN.fetch_add(1, Ordering::Relaxed),
        label,
        restart,
        abort: task.abort_handle(),
        done: Some(task),
    };
    if let Some(previous) = state.mcp_login.lock().await.replace(login) {
        // Started while this one discovered its authorization server.
        previous.abort.abort();
    }
    Json(json!({"url": url})).into_response()
}

/// Wait for the login in progress to finish: the server's label, how many
/// tools it offers (`null`, with `check_error`, when ano logged in but could
/// not list them), and whether the tools come only after a restart.
pub(super) async fn wait_login(State(state): State<Arc<WebState>>) -> Response {
    let (id, label, restart, done) = {
        let mut slot = state.mcp_login.lock().await;
        let Some(login) = slot.as_mut() else {
            return error_response(StatusCode::CONFLICT, "no MCP login is in progress");
        };
        let Some(done) = login.done.take() else {
            return error_response(StatusCode::CONFLICT, "the MCP login is already awaited");
        };
        (login.id, login.label.clone(), login.restart, done)
    };
    let result = done.await;
    {
        let mut slot = state.mcp_login.lock().await;
        if slot.as_ref().is_some_and(|login| login.id == id) {
            *slot = None;
        }
    }
    match result {
        Ok(Ok(Ok(tools))) => {
            Json(json!({"label": label, "tools": tools, "restart": restart})).into_response()
        }
        Ok(Ok(Err(check_error))) => {
            eprintln!("warning: logged in to MCP server '{label}', but could not list its tools: {check_error}");
            Json(json!({
                "label": label,
                "tools": null,
                "check_error": check_error,
                "restart": restart,
            }))
            .into_response()
        }
        Ok(Err(error)) => {
            let message = redact_urls(&format!("{error:#}")).into_owned();
            eprintln!("warning: MCP login to '{label}' failed: {message}");
            error_response(StatusCode::BAD_GATEWAY, &message)
        }
        Err(error) if error.is_cancelled() => {
            error_response(StatusCode::CONFLICT, "the MCP login was cancelled")
        }
        Err(_) => error_response(StatusCode::INTERNAL_SERVER_ERROR, "the MCP login failed"),
    }
}

/// Stop the login in progress, if any, such as when the user closes the
/// page where they authorize ano.
pub(super) async fn cancel_login(State(state): State<Arc<WebState>>) -> Response {
    cancel(&state).await;
    Json(json!({})).into_response()
}

async fn cancel(state: &WebState) {
    if let Some(login) = state.mcp_login.lock().await.take() {
        login.abort.abort();
    }
}
