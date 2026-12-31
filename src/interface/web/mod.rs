//! `ano web`: a browser UI that talks with the agent in sessions, each with
//! its own working directory, permissions, and model.
//!
//! The API is scoped to sessions (`/api/sessions/{id}/...`); for now one
//! session runs at a time. It listens on loopback by default; another
//! address makes it reachable from other machines, over plain HTTP. A
//! browser on this machine needs nothing more; one on another machine opens
//! the URL with the token printed at startup, which then stays in a cookie
//! (`access`).

mod access;
mod approval;
mod devices;
mod embedded;
mod events;
mod folders;
mod markdown;
mod mcp_login;
mod mcp_tools;
mod models;
mod queue;
mod saved;
mod session;
mod session_tools;
mod settings;
mod shared;
#[cfg(test)]
mod tests;

use crate::{
    application::{ports::McpGateway, registry::ToolRegistry},
    config::{AppConfig, ModelRequest, DEFAULT_PRESET},
    domain::approval::ApprovalMode,
    harness::Harness,
    infrastructure::{
        devices::DeviceStore, mcp_oauth::OAuthStore, mcp_tools::McpToolStore,
        tools::worktree::MissingBranch,
    },
};
use access::Access;
use anyhow::{bail, Context, Result};
use axum::{
    extract::{ConnectInfo, Path, Query, Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{
        sse::{Event, KeepAlive, Sse},
        Html, IntoResponse, Redirect, Response,
    },
    routing::{get, post},
    Json, Router,
};
use devices::Devices;
use events::Outgoing;
use futures::StreamExt;
use queue::Said;
use saved::SavedSessions;
use serde::Deserialize;
use serde_json::json;
use session::{
    MissingWorkspace, NewSession, Origin, RewindRefused, SendRefused, SessionCopy, TurnRefused,
    WebSession, Workbench,
};
use std::{
    collections::BTreeMap,
    convert::Infallible,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::PathBuf,
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};
use tokio::{net::TcpListener, sync::broadcast::error::RecvError, task::JoinSet};

/// Sessions that may exist at the same time, saved ones included.
const MAX_SESSIONS: usize = 50;
/// Longest message the page may send.
const MAX_MESSAGE_BYTES: usize = 100_000;
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
/// Sets a fixed token instead of a new one at every start.
pub const TOKEN_ENV: &str = "ANO_WEB_TOKEN";

const INDEX_HTML: &str = include_str!("assets/index.html");
const MAIN_JS: &str = include_str!("assets/main.js");
const STYLE_CSS: &str = include_str!("assets/style.css");
/// The UI, built from `web-ui/` with naui by `web-ui/build.sh`.
const UI_JS: &str = include_str!("assets/pkg/ano_web_ui.js");
const UI_WASM: &[u8] = include_bytes!("assets/pkg/ano_web_ui_bg.wasm");
/// Shown to a browser without the token.
const LOCKED_HTML: &str = "<!doctype html><html lang=\"ja\"><meta charset=\"utf-8\"><title>ano</title><link rel=\"stylesheet\" href=\"/assets/style.css\"><body class=\"locked\"><main><h1>ano</h1><p>ano web の起動時に表示された、トークン付きの URL を開いてください。</p></main></body></html>";
/// Scripts come only from this server (WebAssembly may be compiled), and
/// answers cannot load images from elsewhere (which could carry data out in
/// the URL). naui sets a few styles inline.
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'";

/// How `ano web` serves.
#[derive(Debug, Clone)]
pub struct WebOptions {
    /// The address and port to listen on. Other than loopback, other
    /// machines can reach the server (with the token, unless
    /// `authenticate` is off).
    pub bind: String,
    /// The workspace of sessions that name none, and the folder whose
    /// subfolders the page may choose unless `any_workspace`.
    pub workspace: PathBuf,
    /// Let the page choose any folder as a session's workspace.
    pub any_workspace: bool,
    /// The user whose policy and skills sessions use.
    pub user: String,
    /// The token other machines present.
    pub token: WebToken,
    /// Off, anyone who reaches the server may use it without the token.
    pub authenticate: bool,
    /// Where sessions are kept across restarts; `None` keeps them in memory
    /// only, so they end with the server.
    pub sessions_dir: Option<PathBuf>,
    /// The config file the settings page reads and writes, whether or not
    /// it exists yet.
    pub config_path: PathBuf,
}

/// Where the token of [`WebOptions`] comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebToken {
    /// This one, which is not kept.
    Given(String),
    /// The one kept across restarts, made at first.
    Kept,
    /// A new one that replaces the kept one once the server has started, so
    /// that a failed start leaves the registered devices as they are.
    New,
}

/// Why [`serve`] returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebExit {
    /// Stopped with Ctrl+C.
    Stopped,
    /// The settings page asked for a restart, so that the saved settings
    /// take effect. The new server keeps `token`, so that browsers on other
    /// machines stay signed in.
    Restart { token: Option<String> },
}

pub use embedded::{EmbeddedOptions, EmbeddedWeb};
pub use saved::default_sessions_dir;

struct WebState {
    harness: Harness,
    config: AppConfig,
    mcp: Arc<dyn McpGateway>,
    user: String,
    default_workspace: PathBuf,
    /// See `Workbench::workspace_root`.
    workspace_root: Option<PathBuf>,
    access: Access,
    sessions: RwLock<BTreeMap<String, Arc<WebSession>>>,
    /// Where sessions are kept, when they are.
    saved: Option<Arc<SavedSessions>>,
    /// Serializes session creation, so the limit holds.
    creating: tokio::sync::Mutex<()>,
    turns: Mutex<JoinSet<()>>,
    /// The config file the settings page edits.
    config_path: PathBuf,
    /// Asked by the settings page to start again with the saved settings.
    restart: tokio::sync::Notify,
    restarting: std::sync::atomic::AtomicBool,
    /// Differs at every start, so the page can tell that a restart is done.
    instance: String,
    /// The OAuth login to an MCP server that the settings page started.
    mcp_login: tokio::sync::Mutex<Option<mcp_login::McpLogin>>,
    /// Where that login saves the credentials.
    oauth: OAuthStore,
    /// The tools the MCP servers offered last.
    tool_store: McpToolStore,
    /// The user's other devices, where sessions can work too.
    devices: Devices,
    /// Held while the settings are brought to agree with another device's,
    /// which must not take it: it may be doing the same with this one.
    sharing: tokio::sync::Mutex<()>,
    /// Held while shared settings are compared and written.
    writing_shared: Mutex<()>,
    /// The server starts again once nothing runs.
    restart_waits: std::sync::atomic::AtomicBool,
    /// The server stops. That ends the event streams, which it would
    /// otherwise wait for; the pages follow again once it is back.
    closing: tokio::sync::watch::Sender<bool>,
}

impl WebState {
    fn workbench(&self) -> Workbench<'_> {
        Workbench {
            config: &self.config,
            harness: &self.harness,
            mcp: &self.mcp,
            user: &self.user,
            default_workspace: &self.default_workspace,
            workspace_root: self.workspace_root.as_deref(),
        }
    }

    fn session(&self, id: &str) -> Option<Arc<WebSession>> {
        self.sessions
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(id)
            .cloned()
    }

    /// Open a new session as `request` asks. Fails with [`SessionLimit`]
    /// when there are too many.
    async fn create_session(&self, request: NewSession) -> Result<Arc<WebSession>> {
        let _creating = self.creating.lock().await;
        self.add_session(Origin::New(request)).await
    }

    /// Open a session that continues a copy of the conversation of the
    /// session `id`, or of what it was before the turn `before`. `None`
    /// without the session.
    async fn fork_session(
        &self,
        id: &str,
        before: Option<&str>,
    ) -> Option<Result<Arc<WebSession>, RewindRefused>> {
        // Nor is the session deleted while it is copied.
        let _creating = self.creating.lock().await;
        let copy = match self.session(id)?.copy(before) {
            Ok(copied) => copied,
            Err(refused) => return Some(Err(refused)),
        };
        Some(self.open_copy(copy).await.map_err(RewindRefused::Failed))
    }

    async fn open_copy(&self, copy: SessionCopy) -> Result<Arc<WebSession>> {
        let id = copy.meta.id.clone();
        let opened = self.add_session(Origin::Copy(Box::new(copy))).await;
        if let (Err(_), Some(saved)) = (&opened, &self.saved) {
            // Part of it may have been written.
            if let Err(error) = saved.remove(&id) {
                eprintln!("warning: {error:#}");
            }
        }
        opened
    }

    /// Open a session from `origin`, which is not kept yet, while the caller
    /// holds `creating`.
    async fn add_session(&self, mut origin: Origin) -> Result<Arc<WebSession>> {
        if self.sessions().len() >= MAX_SESSIONS {
            return Err(SessionLimit.into());
        }
        let opened = match &mut origin {
            Origin::New(request) => folders::open_branch(&self.workbench(), request).await?,
            Origin::Saved(_) | Origin::Copy(_) => None,
        };
        let session = WebSession::open(self.workbench(), origin, self.saved.clone()).await;
        let session = match (session, opened) {
            (Err(error), Some(opened)) => {
                opened.undo().await;
                return Err(error);
            }
            (session, _) => session?,
        };
        self.sessions
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(session.id().to_string(), Arc::clone(&session));
        Ok(session)
    }

    /// Run `turn` in the background until the server stops.
    fn spawn_turn(&self, turn: impl std::future::Future<Output = ()> + Send + 'static) {
        let mut turns = self
            .turns
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while turns.try_join_next().is_some() {}
        turns.spawn(turn);
    }

    /// Waits until the server stops.
    fn closed(&self) -> impl std::future::Future<Output = ()> + Send + 'static {
        let mut closing = self.closing.subscribe();
        Box::pin(async move {
            closing.wait_for(|closing| *closing).await.ok();
        })
    }

    /// Whether a restart would cut something off.
    async fn is_busy(&self) -> bool {
        let running = |session: &Arc<WebSession>| {
            let status = session.status();
            status.progress.running || status.waiting_approval
        };
        self.sessions().iter().any(running)
            || self
                .mcp_login
                .lock()
                .await
                .as_ref()
                .is_some_and(|login| login.goes_on())
    }

    fn sessions(&self) -> Vec<Arc<WebSession>> {
        self.sessions
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .cloned()
            .collect()
    }
}

/// No more sessions can be created.
#[derive(Debug)]
struct SessionLimit;

impl std::fmt::Display for SessionLimit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{MAX_SESSIONS} sessions are open; delete one first"
        )
    }
}

impl std::error::Error for SessionLimit {}

/// Serve the web UI until Ctrl+C. Sessions share `mcp`; the caller owns it
/// and shuts it down after this returns.
pub async fn serve(
    config: AppConfig,
    mcp: Arc<dyn McpGateway>,
    registry: ToolRegistry,
    options: WebOptions,
) -> Result<WebExit> {
    config.validate()?;
    let address: SocketAddr = options
        .bind
        .parse()
        .with_context(|| format!("invalid address {}; use IP:PORT", options.bind))?;
    let replace_kept = options.authenticate && options.token == WebToken::New;
    let token = match options.token {
        _ if !options.authenticate => None,
        WebToken::Given(token) => {
            // The token goes into a URL and a cookie as it is.
            if token.is_empty()
                || !token
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~'))
            {
                bail!("{TOKEN_ENV} must be ASCII letters, digits, '-', '_', '.', and '~'");
            }
            Some(token)
        }
        // Without a place to keep one, a token for this run still works.
        WebToken::Kept => Some(access::kept_token().unwrap_or_else(|error| {
            eprintln!("warning: the token changes at the next start: {error:#}");
            access::make_token()
        })),
        WebToken::New => Some(access::make_token()),
    };
    let listener = TcpListener::bind(address)
        .await
        .with_context(|| format!("failed to listen on {address}"))?;
    let local = listener.local_addr()?;
    let state = web_state(
        config,
        mcp,
        registry,
        Access::new(token, local.port()),
        StateOptions {
            workspace: options.workspace,
            any_workspace: options.any_workspace,
            user: options.user,
            sessions_dir: options.sessions_dir,
            config_path: options.config_path,
        },
    )?;
    if let (true, Some(token)) = (replace_kept, state.access.token()) {
        access::keep_token(token)?;
    }
    restore_sessions(&state).await;
    println!(
        "{}\nCtrl+C stops the server.",
        startup_message(local, own_address(local), state.access.token())
    );
    if !local.ip().is_loopback() {
        match state.access.token() {
            Some(_) => eprintln!(
                "warning: ano web is reachable from other machines on {local}. The token and the conversation travel unencrypted over HTTP; use it only on networks you trust."
            ),
            None => eprintln!(
                "warning: ano web is reachable from other machines on {local} without authentication: anyone who can reach it can run the agent with its permissions. Use --no-auth only on networks you trust."
            ),
        }
    }
    let shutdown_state = Arc::clone(&state);
    let served = axum::serve(
        listener,
        router(Arc::clone(&state)).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = shutdown_state.restart.notified() => {}
        }
        close_sessions(&shutdown_state).await;
    })
    .await
    .context("web server stopped unexpectedly");
    stop(&state).await;
    served?;
    Ok(
        if state.restarting.load(std::sync::atomic::Ordering::SeqCst) {
            WebExit::Restart {
                token: state.access.token().map(str::to_string),
            }
        } else {
            WebExit::Stopped
        },
    )
}

/// What the state of a server is built from, however it is reached.
struct StateOptions {
    workspace: PathBuf,
    any_workspace: bool,
    user: String,
    sessions_dir: Option<PathBuf>,
    config_path: PathBuf,
}

fn web_state(
    config: AppConfig,
    mcp: Arc<dyn McpGateway>,
    registry: ToolRegistry,
    access: Access,
    options: StateOptions,
) -> Result<Arc<WebState>> {
    let default_workspace = std::fs::canonicalize(&options.workspace).with_context(|| {
        format!(
            "workspace does not exist or cannot be accessed: {}",
            options.workspace.display()
        )
    })?;
    if !default_workspace.is_dir() {
        bail!(
            "workspace is not a directory: {}",
            options.workspace.display()
        );
    }
    let saved = options
        .sessions_dir
        .as_deref()
        .map(|dir| SavedSessions::new(dir, &options.user).map(Arc::new))
        .transpose()?;
    let state = Arc::new(WebState {
        harness: Harness::with_registry(registry, &config)?,
        config,
        mcp,
        user: options.user,
        workspace_root: (!options.any_workspace).then(|| default_workspace.clone()),
        default_workspace,
        access,
        sessions: RwLock::default(),
        saved,
        creating: tokio::sync::Mutex::new(()),
        turns: Mutex::new(JoinSet::new()),
        config_path: options.config_path,
        restart: tokio::sync::Notify::new(),
        restarting: std::sync::atomic::AtomicBool::new(false),
        instance: uuid::Uuid::new_v4().simple().to_string(),
        mcp_login: tokio::sync::Mutex::new(None),
        oauth: OAuthStore::default_location(),
        tool_store: McpToolStore::default_location(),
        devices: Devices::new(DeviceStore::default_location())?,
        sharing: tokio::sync::Mutex::new(()),
        writing_shared: Mutex::new(()),
        restart_waits: std::sync::atomic::AtomicBool::new(false),
        closing: tokio::sync::watch::Sender::new(false),
    });
    if state.config.sessions.enabled {
        session_tools::register(&state)?;
    }
    Ok(state)
}

/// End every session, and wait a little for their turns to stop.
async fn stop(state: &WebState) {
    close_sessions(state).await;
    let mut turns = std::mem::take(
        &mut *state
            .turns
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
    );
    if tokio::time::timeout(SHUTDOWN_TIMEOUT, async {
        while turns.join_next().await.is_some() {}
    })
    .await
    .is_err()
    {
        turns.abort_all();
    }
}

/// Open the saved sessions again, most recently used first, up to the
/// limit. A session whose preset moved to another endpoint follows it,
/// and one whose preset was removed goes on with the default. A session
/// that cannot be opened (its folder is gone, or a conversation compacted
/// by its old endpoint cannot move) is reported and left on disk.
async fn restore_sessions(state: &WebState) {
    let Some(saved) = &state.saved else {
        return;
    };
    let list = saved.list();
    let mut restored = 0;
    for meta in list.into_iter().take(MAX_SESSIONS) {
        let id = meta.id.clone();
        match WebSession::open(
            state.workbench(),
            Origin::Saved(meta),
            Some(Arc::clone(saved)),
        )
        .await
        {
            Ok(session) => {
                restored += 1;
                state
                    .sessions
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(id, session);
            }
            Err(error) => eprintln!("warning: cannot restore web session {id}: {error:#}"),
        }
    }
    if restored > 0 {
        println!("ano web: restored {restored} saved sessions");
    }
}

/// Where to open the UI. A browser on this machine needs no token; other
/// machines get the token's URL. An unspecified address (`0.0.0.0`, `::`)
/// is shown as this machine's loopback, which it also listens on, and to
/// other machines as `own`, when it is known.
fn startup_message(local: SocketAddr, own: Option<IpAddr>, token: Option<&str>) -> String {
    let port = local.port();
    let this_machine = match local.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        IpAddr::V6(ip) if ip.is_unspecified() => Some(IpAddr::V6(Ipv6Addr::LOCALHOST)),
        ip if ip.is_loopback() => Some(ip),
        _ => None,
    };
    match (this_machine, token) {
        (Some(ip), Some(token)) if local.ip().is_unspecified() => format!(
            "ano web UI: http://{}/\nFrom other machines: http://{}/?token={token}",
            SocketAddr::new(ip, port),
            own.map_or_else(
                || format!("<this machine's address>:{port}"),
                |own| SocketAddr::new(own, port).to_string()
            )
        ),
        (Some(ip), _) => format!("ano web UI: http://{}/", SocketAddr::new(ip, port)),
        (None, Some(token)) => format!("ano web UI: http://{local}/?token={token}"),
        (None, None) => format!("ano web UI: http://{local}/"),
    }
}

/// The address other machines reach this one at: the one the system sends
/// from by default. Connecting a UDP socket only looks the route up, and
/// sends nothing; the address asked about is one kept for documents.
fn own_address(local: SocketAddr) -> Option<IpAddr> {
    let v4 = || route((Ipv4Addr::UNSPECIFIED, 0).into(), "192.0.2.1:9");
    let v6 = || route((Ipv6Addr::UNSPECIFIED, 0).into(), "[2001:db8::1]:9");
    fn route(from: SocketAddr, to: &str) -> Option<IpAddr> {
        let socket = std::net::UdpSocket::bind(from).ok()?;
        socket.connect(to).ok()?;
        let ip = socket.local_addr().ok()?.ip();
        (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
    }
    if local.is_ipv6() {
        v6()
    } else {
        v4()
    }
}

/// End every session. Dropping them ends their event streams, so the
/// server's graceful shutdown does not wait on pages.
async fn close_sessions(state: &WebState) {
    state.closing.send_replace(true);
    let sessions = std::mem::take(
        &mut *state
            .sessions
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
    );
    for session in sessions.values() {
        session.close();
    }
    let ended = futures::future::join_all(sessions.values().map(|session| session.stop()));
    if tokio::time::timeout(SHUTDOWN_TIMEOUT, ended).await.is_err() {
        eprintln!("warning: a turn did not stop in time");
    }
}

fn router(state: Arc<WebState>) -> Router {
    let api = Router::new()
        .route("/options", get(options))
        .route("/sessions", get(list_sessions).post(create_session))
        .route("/sessions/{id}", get(get_session).delete(delete_session))
        .route("/sessions/{id}/messages", post(send_message))
        .route("/sessions/{id}/cancel", post(cancel_turn))
        .route("/sessions/{id}/rewind", post(rewind_session))
        .route("/sessions/{id}/fork", post(fork_session))
        .route("/sessions/{id}/preset", post(set_preset))
        .route("/sessions/{id}/approvals/{approval}", post(answer_approval))
        .route("/sessions/{id}/events", get(session_events))
        .route(
            "/folders",
            get(folders::list_folders).post(folders::create_folder),
        )
        .route("/branches", get(folders::list_branches))
        .route("/models", get(models::list_models))
        .route(
            "/mcp/login",
            post(mcp_login::start_login).delete(mcp_login::cancel_login),
        )
        .route("/mcp/login/wait", post(mcp_login::wait_login))
        .route("/mcp/tools", post(mcp_tools::list_tools))
        .route(
            "/devices",
            get(devices::list_devices).post(devices::add_device),
        )
        .route(
            "/devices/{id}",
            axum::routing::put(devices::change_device).delete(devices::remove_device),
        )
        .route("/devices/{id}/share", post(shared::share))
        .route(
            "/devices/{id}/api/{*path}",
            axum::routing::any(devices::forward),
        )
        .route("/home", get(home))
        .route("/feed", get(list_feed))
        .route("/spaces", get(list_spaces))
        .route("/characters", get(list_characters).post(create_character))
        .route(
            "/characters/{id}",
            axum::routing::put(update_character).delete(delete_character),
        )
        .route("/feed/{item}", post(update_feed_item))
        .route(
            "/settings",
            get(settings::read_settings).put(settings::save_settings),
        )
        .route(
            "/shared-settings",
            get(shared::read_shared).put(shared::change_shared),
        )
        .route("/restart", post(settings::restart))
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_access,
        ));
    Router::new()
        .route("/", get(index))
        .route("/assets/main.js", get(|| asset("text/javascript", MAIN_JS)))
        .route("/assets/style.css", get(|| asset("text/css", STYLE_CSS)))
        .route(
            "/assets/pkg/ano_web_ui.js",
            get(|| asset("text/javascript", UI_JS)),
        )
        .route(
            "/assets/pkg/ano_web_ui_bg.wasm",
            get(|| asset("application/wasm", UI_WASM)),
        )
        .route("/spaces/{name}", get(space_page))
        .route("/spaces/{name}/frame", get(space_frame))
        .nest("/api", api)
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
}

async fn security_headers(request: Request, next: Next) -> Response {
    if !access::same_origin(request.method(), request.headers()) {
        return error_response(StatusCode::FORBIDDEN, "cross-origin request refused");
    }
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    // Spaces set their own, stricter policy.
    if !headers.contains_key(header::CONTENT_SECURITY_POLICY) {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(CONTENT_SECURITY_POLICY),
        );
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

async fn asset(content_type: &'static str, body: impl IntoResponse) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
}

async fn require_access(
    State(state): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    if state.access.admits(peer, request.headers()) {
        next.run(request).await
    } else {
        error_response(
            StatusCode::UNAUTHORIZED,
            "open the URL with the token that ano web printed, or send the token as a bearer token",
        )
    }
}

#[derive(Deserialize)]
struct IndexQuery {
    token: Option<String>,
}

/// The page. Opened with the token, it stores the token in a cookie and
/// reloads without it, so the token leaves the address bar.
async fn index(
    State(state): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(query): Query<IndexQuery>,
    headers: HeaderMap,
) -> Response {
    if let Some(token) = query.token {
        if !state.access.is_token(&token) {
            return (StatusCode::UNAUTHORIZED, Html(LOCKED_HTML)).into_response();
        }
        let Some(Ok(value)) = state
            .access
            .cookie()
            .map(|cookie| HeaderValue::from_str(&cookie))
        else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        let mut response = Redirect::to("/").into_response();
        response.headers_mut().insert(header::SET_COOKIE, value);
        return response;
    }
    if state.access.admits(peer, &headers) {
        ([(header::CACHE_CONTROL, "no-cache")], Html(INDEX_HTML)).into_response()
    } else {
        (StatusCode::UNAUTHORIZED, Html(LOCKED_HTML)).into_response()
    }
}

/// What the page offers when it creates a session.
async fn options(State(state): State<Arc<WebState>>) -> Response {
    let config = &state.config;
    let presets: Vec<_> = config
        .presets
        .iter()
        .map(|(name, preset)| {
            json!({
                "name": name,
                "summary": preset.summary(),
                // Choosing one whose provider or model is off fails.
                "enabled": config.select_model(&[ModelRequest::preset(name)]).is_ok(),
            })
        })
        .collect();
    let default = config
        .select_model(&[])
        .map(|selection| selection.describe())
        .unwrap_or_default();
    Json(json!({
        "user": state.user,
        "default_workspace": state.default_workspace,
        "workspace_root": state.workspace_root,
        "default_approval_mode": config.agent.approval_mode,
        "approval_modes": ApprovalMode::NAMES,
        "default_preset": {"name": DEFAULT_PRESET, "summary": default},
        "presets": presets,
        "max_sessions": MAX_SESSIONS,
        // Where processes cannot start (iOS), sessions run no commands.
        "can_run_commands": crate::infrastructure::tools::CAN_START_PROCESSES,
        // Told apart by it, and named by it at first, on other devices.
        "instance": state.instance,
        "name": folders::machine_name(),
        // `/api/folders` lists and makes folders, and a new session takes a `branch`.
        "can_choose_folders": true,
        "can_choose_branches": crate::infrastructure::tools::CAN_START_PROCESSES,
    }))
    .into_response()
}

/// The sessions, most recently used first.
async fn list_sessions(State(state): State<Arc<WebState>>) -> Response {
    let mut sessions: Vec<_> = state
        .sessions()
        .iter()
        .map(|session| session.status())
        .collect();
    sessions.sort_by_key(|session| std::cmp::Reverse(session.info.updated_at_unix));
    Json(sessions).into_response()
}

async fn create_session(
    State(state): State<Arc<WebState>>,
    Json(mut request): Json<NewSession>,
) -> Response {
    // Which worktrees are ano's to remove is not for the page to say.
    request.worktree = None;
    // To the end, even when the page leaves: git cut off while it makes a
    // worktree would leave half of one.
    let created = tokio::spawn(async move { state.create_session(request).await });
    match created.await.map_err(anyhow::Error::from).flatten() {
        Ok(session) => (StatusCode::CREATED, Json(session.status())).into_response(),
        Err(error) if error.is::<SessionLimit>() => {
            error_response(StatusCode::CONFLICT, &format!("{error:#}"))
        }
        // The page asks whether to create the folder or the branch, and asks
        // again with `create_workspace` or `create_branch`.
        Err(error) => {
            let mut answer = json!({"error": format!("{error:#}")});
            if let Some(missing) = error.downcast_ref::<MissingWorkspace>() {
                answer["missing_workspace"] = json!(missing.0);
            }
            if let Some(missing) = error.downcast_ref::<MissingBranch>() {
                answer["missing_branch"] = json!(missing.0);
            }
            (StatusCode::BAD_REQUEST, Json(answer)).into_response()
        }
    }
}

async fn get_session(State(state): State<Arc<WebState>>, Path(id): Path<String>) -> Response {
    match state.session(&id) {
        Some(session) => Json(session.status()).into_response(),
        None => session_not_found(),
    }
}

/// End a session, cancelling its turn, and answer once the turn has
/// stopped. Completed actions are not undone. Its raw history is deleted
/// too, from chronotope as well; when that fails, the answer carries a
/// `warning` that says whether the next sync tries it again. The worktree
/// it worked in goes too, or is named as `kept_worktree` when something in
/// it would be lost.
async fn delete_session(State(state): State<Arc<WebState>>, Path(id): Path<String>) -> Response {
    // No session is created until this one has stopped, so the limit holds.
    let creating = state.creating.lock().await;
    let removed = state
        .sessions
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(&id);
    match removed {
        Some(session) => {
            session.stop().await;
            // The last event there is: the turn has stopped.
            session.log.push(events::UiEvent::Closed);
            let erasure = session.erase_history();
            if let Err(error) = session.forget() {
                eprintln!("warning: {error:#}");
            }
            let kept = folders::release_worktree(&state, &session).await;
            // chronotope may take a while to answer.
            drop(creating);
            let erased = match erasure {
                Ok(Some(erasure)) => erasure.send().await.map_err(|error| {
                    anyhow::anyhow!("{error:#}\n\n次に履歴を同期するときに、もう一度消します。")
                }),
                Ok(None) => Ok(()),
                Err(error) => Err(error),
            };
            let warning = erased.err().map(|error| format!("{error:#}"));
            if let Some(warning) = &warning {
                eprintln!("warning: session {id}: {warning}");
            }
            if warning.is_none() && kept.is_none() {
                return StatusCode::NO_CONTENT.into_response();
            }
            Json(json!({ "warning": warning, "kept_worktree": kept })).into_response()
        }
        None => session_not_found(),
    }
}

/// What the home page shows: the character, what is remembered, active
/// objectives, upcoming routines, the feed's open items, and the spaces.
/// Each is `null` when its feature is disabled; one that cannot be read
/// carries its error instead.
async fn home(State(state): State<Arc<WebState>>) -> Response {
    let harness = state.harness.clone();
    let user = state.user.clone();
    let built = tokio::task::spawn_blocking(move || {
        let part = |result: anyhow::Result<serde_json::Value>| {
            result.unwrap_or_else(|error| json!({"error": format!("{error:#}")}))
        };
        let now = crate::application::clock::unix_now();
        json!({
            "character": harness.character.as_ref().map(|store| part(
                store.read(&user).map(|character| json!(character))
            )),
            // `character` is `null` both when it is off and when there is
            // none yet; the page of the character is there whenever it is on.
            "character_enabled": harness.character.is_some(),
            // Every character, for choosing one for a session and reading
            // its replies in its voice.
            "characters": harness.character.as_ref().map(|store| part(
                store.list(&user).map(characters_json)
            )),
            // The first character's memory, which is all of it while there
            // is one character.
            "memory": harness.memory.as_ref().map(|book| part(
                book.facts(&user).map(|facts| json!(facts))
            )),
            // What each character remembers, when there are characters.
            "character_memory": harness.memory.as_ref().zip(harness.character.as_ref()).map(
                |(book, store)| part(character_memory(book, store, &user))
            ),
            "objectives": harness.objectives.as_ref().map(|book| part(book.list(&user).map(|list| {
                json!(list
                    .iter()
                    .filter(|objective| objective.status == crate::domain::objective::Status::Active)
                    .map(|objective| json!({"id": objective.id, "summary": objective.summary()}))
                    .collect::<Vec<_>>())
            }))),
            "routines": harness.routines.as_ref().map(|book| part(book.upcoming(&user, now).map(|list| {
                json!(list
                    .iter()
                    .take(10)
                    .map(|(at, routine)| json!({
                        "id": routine.id,
                        "kind": routine.kind.name(),
                        "title": routine.title,
                        "at": crate::infrastructure::automation::schedule::local_time(*at),
                    }))
                    .collect::<Vec<_>>())
            }))),
            "feed": harness.feed.as_ref().map(|feed| part(feed.items(&user).map(|items| {
                json!(items.into_iter().filter(|item| !item.done).take(30).collect::<Vec<_>>())
            }))),
            "spaces": harness.spaces.as_ref().map(|spaces| part(
                spaces.list(&user).map(|list| json!(list))
            )),
        })
    })
    .await;
    match built {
        Ok(home) => Json(home).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// The user's feed, newest first; empty when the feed is disabled.
async fn list_feed(State(state): State<Arc<WebState>>) -> Response {
    let Some(feed) = state.harness.feed.clone() else {
        return Json(json!({"enabled": false, "items": []})).into_response();
    };
    let user = state.user.clone();
    match tokio::task::spawn_blocking(move || feed.items(&user)).await {
        Ok(Ok(items)) => Json(json!({"enabled": true, "items": items})).into_response(),
        Ok(Err(error)) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &format!("{error:#}")),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FeedItemUpdate {
    /// 1, -1, or 0 to clear.
    rating: Option<i8>,
    done: Option<bool>,
}

/// The user's characters, the first one first, each with its `id`;
/// disabled says so. A character file that cannot be read is an error, so
/// the page does not offer to write over it.
async fn list_characters(State(state): State<Arc<WebState>>) -> Response {
    let Some(store) = state.harness.character.clone() else {
        return Json(json!({"enabled": false, "characters": []})).into_response();
    };
    let user = state.user.clone();
    match tokio::task::spawn_blocking(move || store.list(&user)).await {
        Ok(Ok(list)) => {
            Json(json!({"enabled": true, "characters": characters_json(list)})).into_response()
        }
        Ok(Err(error)) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &format!("{error:#}")),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn characters_json(list: Vec<(String, crate::domain::character::Character)>) -> serde_json::Value {
    json!(list
        .into_iter()
        .map(|(id, character)| {
            let mut value = json!(character);
            value["id"] = json!(id);
            value
        })
        .collect::<Vec<_>>())
}

/// Each of `user`'s characters with the facts it remembers: `id`, `name`,
/// and `facts`.
fn character_memory(
    book: &crate::infrastructure::user_memory::MemoryBook,
    store: &crate::infrastructure::character::CharacterStore,
    user: &str,
) -> anyhow::Result<serde_json::Value> {
    let mut list = Vec::new();
    for (id, character) in store.list(user)? {
        let facts = book.facts(crate::infrastructure::user_memory::Owner::new(user, &id))?;
        list.push(json!({"id": id, "name": character.name, "facts": facts}));
    }
    Ok(json!(list))
}

/// A change to a character from the page: the fields given replace the
/// current ones, and the others stay, so a page without the voice (the
/// browser's) keeps the one the app chose.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CharacterChange {
    name: Option<String>,
    tagline: Option<String>,
    soul: Option<String>,
    /// The name of a voice of the device; "" for the device's own setting.
    voice: Option<String>,
    /// The name a model is chosen by; "" for the default.
    model: Option<String>,
}

impl CharacterChange {
    /// The update this change asks for, once its model is one the settings
    /// have (`default` is the default's own name).
    // The error is the response itself, made once per request.
    #[allow(clippy::result_large_err)]
    fn update(
        self,
        config: &AppConfig,
    ) -> std::result::Result<crate::domain::character::CharacterUpdate, Response> {
        let model = self.model.map(|name| {
            if name.trim() == DEFAULT_PRESET {
                String::new()
            } else {
                name
            }
        });
        if let Some(name) = model.as_deref().map(str::trim) {
            if !name.is_empty() && config.preset(name).is_err() {
                return Err(error_response(
                    StatusCode::BAD_REQUEST,
                    &format!(
                        "no model is named '{name}'; register it under [models] in the settings"
                    ),
                ));
            }
        }
        Ok(crate::domain::character::CharacterUpdate {
            name: self.name,
            tagline: self.tagline,
            soul: self.soul,
            voice: self.voice,
            model,
        })
    }
}

/// The store of characters, or the response that says they are off.
#[allow(clippy::result_large_err)]
fn character_store(
    state: &WebState,
) -> std::result::Result<Arc<crate::infrastructure::character::CharacterStore>, Response> {
    state.harness.character.clone().ok_or_else(|| {
        error_response(
            StatusCode::NOT_FOUND,
            "the character is disabled; turn on [character] in the settings",
        )
    })
}

/// Make a character: the first one when there is none yet, otherwise
/// another. It needs a name.
async fn create_character(
    State(state): State<Arc<WebState>>,
    Json(change): Json<CharacterChange>,
) -> Response {
    let store = match character_store(&state) {
        Ok(store) => store,
        Err(response) => return response,
    };
    let update = match change.update(&state.config) {
        Ok(update) => update,
        Err(response) => return response,
    };
    let user = state.user.clone();
    match tokio::task::spawn_blocking(move || store.create(&user, &update)).await {
        Ok(Ok((id, character))) => {
            let mut value = json!(character);
            value["id"] = json!(id);
            (StatusCode::CREATED, Json(value)).into_response()
        }
        Ok(Err(error)) => error_response(StatusCode::BAD_REQUEST, &format!("{error:#}")),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn update_character(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
    Json(change): Json<CharacterChange>,
) -> Response {
    let store = match character_store(&state) {
        Ok(store) => store,
        Err(response) => return response,
    };
    let update = match change.update(&state.config) {
        Ok(update) => update,
        Err(response) => return response,
    };
    let user = state.user.clone();
    let id_for_store = id.clone();
    match tokio::task::spawn_blocking(move || store.update_of(&user, &id_for_store, &update)).await
    {
        Ok(Ok((character, _))) => {
            let mut value = json!(character);
            value["id"] = json!(id);
            Json(value).into_response()
        }
        Ok(Err(error)) => error_response(StatusCode::BAD_REQUEST, &format!("{error:#}")),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Remove a character other than the first. Sessions that talk as it go on
/// as the first one when they open again.
async fn delete_character(State(state): State<Arc<WebState>>, Path(id): Path<String>) -> Response {
    let store = match character_store(&state) {
        Ok(store) => store,
        Err(response) => return response,
    };
    let user = state.user.clone();
    match tokio::task::spawn_blocking(move || store.delete(&user, &id)).await {
        Ok(Ok(true)) => StatusCode::NO_CONTENT.into_response(),
        Ok(Ok(false)) => error_response(StatusCode::NOT_FOUND, "there is no such character"),
        Ok(Err(error)) => error_response(StatusCode::BAD_REQUEST, &format!("{error:#}")),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// The user's spaces, most recently updated first; empty when spaces are
/// disabled.
async fn list_spaces(State(state): State<Arc<WebState>>) -> Response {
    let Some(spaces) = state.harness.spaces.clone() else {
        return Json(json!({"enabled": false, "spaces": []})).into_response();
    };
    let user = state.user.clone();
    match tokio::task::spawn_blocking(move || spaces.list(&user)).await {
        Ok(Ok(list)) => Json(json!({"enabled": true, "spaces": list})).into_response(),
        Ok(Err(error)) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &format!("{error:#}")),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// The content of a space, isolated: the policy gives it no origin (so it
/// cannot use the session's cookie or the API) and lets it load and send
/// nothing. It is shown only inside its frame page, whose own policy
/// (`frame-src` from `default-src 'self'`) keeps the frame from navigating
/// to another site, which could carry the data out in the URL.
const SPACE_POLICY: &str = "sandbox allow-scripts allow-forms allow-modals; default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; font-src data:; media-src data:; connect-src 'none'; form-action 'none'; base-uri 'none'; frame-ancestors 'self'";

/// The page of a space: a frame around its content. The page has the
/// server's usual policy; the frame is sandboxed without popups or top
/// navigation, so the content can neither leave the frame nor send the
/// frame elsewhere.
async fn space_page(
    State(state): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    if !state.access.admits(peer, &headers) {
        return (StatusCode::UNAUTHORIZED, Html(LOCKED_HTML)).into_response();
    }
    let Some(info) = read_space(&state, name).await.map(|(info, _, _)| info) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let title = crate::interface::escape_html(&info.title);
    let page = format!(
        "<!doctype html><html lang=\"ja\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>{title}</title><style>html,body{{margin:0;height:100%;background:#fff}}iframe{{border:0;display:block;width:100%;height:100%}}</style><iframe sandbox=\"allow-scripts allow-forms allow-modals\" referrerpolicy=\"no-referrer\" title=\"{title}\" src=\"/spaces/{}/frame\"></iframe></html>",
        info.name
    );
    ([(header::CACHE_CONTROL, "no-cache")], Html(page)).into_response()
}

/// The content of a space, for its frame page.
async fn space_frame(
    State(state): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    if !state.access.admits(peer, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match read_space(&state, name).await {
        Some((info, html, data)) => (
            [
                (header::CONTENT_SECURITY_POLICY, SPACE_POLICY),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            Html(crate::infrastructure::spaces::render_page(
                &info, &html, &data,
            )),
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn read_space(
    state: &WebState,
    name: String,
) -> Option<(
    crate::infrastructure::spaces::SpaceInfo,
    String,
    serde_json::Value,
)> {
    let spaces = state.harness.spaces.clone()?;
    let user = state.user.clone();
    tokio::task::spawn_blocking(move || spaces.read(&user, &name))
        .await
        .ok()?
        .ok()
        .flatten()
}

/// Rate an item of the feed, or mark it done.
async fn update_feed_item(
    State(state): State<Arc<WebState>>,
    Path(item): Path<String>,
    Json(update): Json<FeedItemUpdate>,
) -> Response {
    let Some(feed) = state.harness.feed.clone() else {
        return error_response(StatusCode::NOT_FOUND, "the feed is disabled");
    };
    let user = state.user.clone();
    let changed = tokio::task::spawn_blocking(move || {
        let mut changed = None;
        if let Some(rating) = update.rating {
            changed = Some(feed.rate(&user, &item, rating)?);
        }
        if let Some(done) = update.done {
            changed = Some(feed.mark_done(&user, &item, done)?);
        }
        changed.context("give rating or done")
    })
    .await;
    match changed {
        Ok(Ok(item)) => Json(item).into_response(),
        Ok(Err(error)) => error_response(StatusCode::BAD_REQUEST, &format!("{error:#}")),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Added to the instructions of a turn whose reply is read aloud.
const SPOKEN_REPLY: &str = concat!(
    "The reply to this message will be read aloud by text-to-speech, not shown as text. Write it the way you would say it: short, plain sentences in the language the user wrote in. Do not use Markdown, headings, bullet or numbered lists, tables, code blocks, emoji, or URLs. Do not read out file paths, commands or code; say briefly what they are for instead, and offer to show the details as text if they matter. Spell out symbols and abbreviations the way they are spoken. Keep it brief: give the answer first, and leave out what the listener does not need.\n\n",
    include_str!("voice-tags.txt")
);

/// The same, for what the user says while a turn runs.
const SPOKEN_FROM_HERE: &str = concat!(
    "the user now listens to your replies read aloud by text-to-speech. Write what follows the way you would say it: short, plain sentences, without Markdown, lists, tables, code, or URLs.\n\n",
    include_str!("voice-tags.txt")
);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageRequest {
    text: String,
    /// The reply will be read aloud: ask for one that sounds right spoken.
    #[serde(default)]
    spoken: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PresetRequest {
    preset: String,
}

/// Continue session `id` with another preset, between turns.
async fn set_preset(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
    Json(request): Json<PresetRequest>,
) -> Response {
    let Some(session) = state.session(&id) else {
        return session_not_found();
    };
    match session.set_preset(&state.config, &request.preset) {
        Ok(()) => Json(session.status()).into_response(),
        Err(error) => error_response(StatusCode::CONFLICT, &format!("{error:#}")),
    }
}

async fn send_message(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
    Json(request): Json<MessageRequest>,
) -> Response {
    let Some(session) = state.session(&id) else {
        return session_not_found();
    };
    if request.text.trim().is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "the message is empty");
    }
    if request.text.len() > MAX_MESSAGE_BYTES {
        return error_response(StatusCode::BAD_REQUEST, "the message is too long");
    }
    let turn = match session.send_message(Said::new(request.text, request.spoken)) {
        Ok(Some(turn)) => turn,
        // It waits for the running turn, which takes it.
        Ok(None) => return StatusCode::ACCEPTED.into_response(),
        Err(SendRefused::Full) => {
            return error_response(StatusCode::CONFLICT, "too many messages are waiting")
        }
        Err(SendRefused::Turn(TurnRefused::Busy)) => {
            return error_response(
                StatusCode::CONFLICT,
                "the session is busy; send the message again",
            )
        }
        Err(SendRefused::Turn(TurnRefused::Closed)) => return session_not_found(),
    };
    state.spawn_turn(turn);
    StatusCode::ACCEPTED.into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RewindRequest {
    /// The `turn` of a `user_message`.
    turn: String,
    /// Say what was said in that turn again, for another answer.
    #[serde(default)]
    resend: bool,
    /// With `resend`, as of a message.
    #[serde(default)]
    spoken: bool,
}

/// Take session `id` back to before a turn, between turns. Completed actions
/// are not undone.
async fn rewind_session(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
    Json(request): Json<RewindRequest>,
) -> Response {
    let Some(session) = state.session(&id) else {
        return session_not_found();
    };
    if request.resend {
        return match session.rerun(&request.turn, request.spoken) {
            Ok(turn) => {
                state.spawn_turn(turn);
                StatusCode::ACCEPTED.into_response()
            }
            Err(refused) => rewind_refused(refused),
        };
    }
    match session.rewind(&request.turn) {
        Ok(text) => Json(json!({ "text": text })).into_response(),
        Err(refused) => rewind_refused(refused),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ForkRequest {
    /// The `turn` of a `user_message`, to branch off before it; without it,
    /// the whole conversation is copied.
    #[serde(default)]
    before: Option<String>,
}

/// Open a session that goes on from a copy of session `id`, which stays as
/// it is.
async fn fork_session(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
    Json(request): Json<ForkRequest>,
) -> Response {
    match state.fork_session(&id, request.before.as_deref()).await {
        Some(Ok(session)) => (
            StatusCode::CREATED,
            Json(json!({ "session": session.status() })),
        )
            .into_response(),
        Some(Err(refused)) => rewind_refused(refused),
        None => session_not_found(),
    }
}

fn rewind_refused(refused: RewindRefused) -> Response {
    match refused {
        RewindRefused::Turn(TurnRefused::Closed) => session_not_found(),
        RewindRefused::Turn(busy) => error_response(StatusCode::CONFLICT, &busy.to_string()),
        RewindRefused::Unknown => error_response(
            StatusCode::NOT_FOUND,
            "that turn is not in the conversation any more",
        ),
        RewindRefused::Failed(error) => error_response(StatusCode::CONFLICT, &format!("{error:#}")),
    }
}

async fn cancel_turn(State(state): State<Arc<WebState>>, Path(id): Path<String>) -> Response {
    match state.session(&id) {
        Some(session) => Json(json!({"cancelled": session.cancel()})).into_response(),
        None => session_not_found(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalAnswer {
    approved: bool,
}

async fn answer_approval(
    State(state): State<Arc<WebState>>,
    Path((id, approval)): Path<(String, String)>,
    Json(answer): Json<ApprovalAnswer>,
) -> Response {
    let Some(session) = state.session(&id) else {
        return session_not_found();
    };
    if session.approvals.answer(&approval, answer.approved) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        error_response(StatusCode::NOT_FOUND, "no such approval request is waiting")
    }
}

/// The session's events as server-sent events: those after the
/// `Last-Event-ID` the browser sends when it reconnects, then live ones.
async fn session_events(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    // The session is not gone, only this server: follow again later.
    if *state.closing.borrow() {
        return devices::event_stream(axum::body::Body::from("retry: 1000\n\n"));
    }
    let Some(session) = state.session(&id) else {
        return session_not_found();
    };
    // The numbers start over with the server, so an id says of which start
    // it is. After one of another, the page starts over too.
    let last = headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok());
    let after = last.map(|id| {
        let (instance, number) = id.rsplit_once('-')?;
        (instance == state.instance)
            .then(|| number.parse().ok())
            .flatten()
    });
    let (backlog, receiver) = match after {
        Some(Some(after)) => session.log.subscribe(after),
        Some(None) => session.log.subscribe_anew(),
        None => session.log.subscribe(0),
    };
    // The stream must not keep a closed session alive.
    drop(session);
    let closed = state.closed();
    let instance = state.instance.clone();
    // A page that falls behind is disconnected; it reconnects and reads the
    // missed events from the log.
    let live = futures::stream::unfold(receiver, |mut receiver| async move {
        match receiver.recv().await {
            Ok(event) => Some((event, receiver)),
            Err(RecvError::Lagged(_) | RecvError::Closed) => None,
        }
    });
    let stream = futures::stream::iter(backlog)
        .chain(live)
        .map(move |event| Ok::<_, Infallible>(sse_event(&event, &instance)))
        .take_until(closed);
    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

fn sse_event(event: &Outgoing, instance: &str) -> Event {
    let sse = Event::default().data(&*event.data);
    match event.id {
        Some(id) => sse.id(format!("{instance}-{id}")),
        None => sse,
    }
}

fn session_not_found() -> Response {
    error_response(StatusCode::NOT_FOUND, "session not found")
}

/// The config file as it is now, so that what the settings page saved a
/// moment ago is used without a restart; `None` when there is no file.
async fn saved_config(state: &WebState) -> Result<Option<AppConfig>, Response> {
    let path = state.config_path.clone();
    match tokio::task::spawn_blocking(move || {
        path.exists().then(|| AppConfig::load(&path)).transpose()
    })
    .await
    {
        Ok(Ok(saved)) => Ok(saved),
        Ok(Err(error)) => Err(error_response(StatusCode::CONFLICT, &format!("{error:#}"))),
        Err(_) => Err(error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "reading settings failed",
        )),
    }
}

fn error_response(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}
