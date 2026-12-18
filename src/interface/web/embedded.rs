//! The web UI's server inside an app: the app hands it requests directly
//! instead of over a socket, so nothing else on the device can reach it, and
//! it does not depend on a listener that iOS closes in the background. Every
//! request is the app's own, so none needs a token.

use super::{
    access::Access, restore_sessions, router, saved::SavedSessions, stop, web_state, StateOptions,
    WebState,
};
use crate::{
    application::{ports::McpGateway, registry::ToolRegistry},
    config::AppConfig,
    infrastructure::fs::atomic_write,
};
use anyhow::{Context, Result};
use axum::{body::Body, extract::ConnectInfo, http::Request, response::Response, Router};
use std::{
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
};
use tower::ServiceExt;

/// Names, in the sessions directory, the data directory of the last start.
const CONTAINER_FILE: &str = "container";

#[derive(Debug, Clone)]
pub struct EmbeddedOptions {
    /// The workspace of sessions that name none, and the folder whose
    /// subfolders sessions may choose.
    pub workspace: PathBuf,
    pub user: String,
    pub sessions_dir: PathBuf,
    pub config_path: PathBuf,
    /// The app's data directory, which holds the others. iOS may move it
    /// when the app is updated; saved sessions then follow it.
    pub container: PathBuf,
}

pub struct EmbeddedWeb {
    state: Arc<WebState>,
    router: Router,
}

impl EmbeddedWeb {
    /// Open the saved sessions and get ready for requests. The caller owns
    /// `mcp` and shuts it down after [`Self::close`].
    pub async fn start(
        config: AppConfig,
        mcp: Arc<dyn McpGateway>,
        registry: ToolRegistry,
        options: EmbeddedOptions,
    ) -> Result<Self> {
        config.validate()?;
        follow_container(&options, &config)?;
        let state = web_state(
            config,
            mcp,
            registry,
            Access::new(None, 0),
            StateOptions {
                workspace: options.workspace,
                any_workspace: false,
                user: options.user,
                sessions_dir: Some(options.sessions_dir),
                config_path: options.config_path,
            },
        )?;
        restore_sessions(&state).await;
        Ok(Self {
            router: router(Arc::clone(&state)),
            state,
        })
    }

    /// Answer `request`. An event stream's body goes on until the session
    /// ends or the response is dropped.
    pub async fn request(&self, mut request: Request<Body>) -> Response {
        let app = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        request.extensions_mut().insert(ConnectInfo(app));
        match self.router.clone().oneshot(request).await {
            Ok(response) => response,
            Err(never) => match never {},
        }
    }

    /// Wait until the settings page asks for a restart.
    pub async fn restart_requested(&self) {
        self.state.restart.notified().await;
    }

    /// End every session, cancelling running turns.
    pub async fn close(&self) {
        stop(&self.state).await;
    }
}

/// Point the saved sessions, and the history kept of them, at the data
/// directory when it moved since the last start. The move is recorded once
/// every session follows, so the next start tries again those that could
/// not.
fn follow_container(options: &EmbeddedOptions, config: &AppConfig) -> Result<()> {
    let container = std::fs::canonicalize(&options.container)
        .with_context(|| format!("cannot access {}", options.container.display()))?;
    std::fs::create_dir_all(&options.sessions_dir)
        .with_context(|| format!("failed to create {}", options.sessions_dir.display()))?;
    let record = options.sessions_dir.join(CONTAINER_FILE);
    let last = std::fs::read_to_string(&record).unwrap_or_default();
    if Path::new(&last) == container {
        return Ok(());
    }
    if !last.is_empty() {
        let last = Path::new(&last);
        let sessions =
            SavedSessions::new(&options.sessions_dir, &options.user)?.relocate(last, &container);
        let history =
            crate::infrastructure::chronotope::relocate_history(&config.history, last, &container);
        if let Err(error) = &history {
            eprintln!("warning: {error:#}");
        }
        if !sessions || history.is_err() {
            return Ok(());
        }
    }
    atomic_write(&record, container.display().to_string().as_bytes(), None)
}
