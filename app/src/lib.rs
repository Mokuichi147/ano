//! ano inside the app. The screens (web-ui) talk to the web UI's API
//! (docs/web.md) with no socket in between; see
//! `ano::interface::web::EmbeddedWeb`. The screens are in [`app`]: the iOS
//! app enters through the C functions of `include/ano_bridge.h`, and the
//! desktop app through `src/main.rs`.

use ano::{
    config::AppConfig,
    interface::web::{EmbeddedOptions, EmbeddedWeb},
    register_builtin_tools, McpGateway, McpPool, ToolRegistry,
};
use ano_web_ui::Response;
use anyhow::{Context, Result};
use axum::{body::Body, http::Request};
use futures::StreamExt;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex, MutexGuard},
};
use tokio::{runtime::Runtime, sync::oneshot, task::JoinHandle};

pub mod app;
mod history;

/// The user of the app; a device has one.
const USER: &str = "default";

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartOptions {
    /// The app's data directory.
    pub container: PathBuf,
    pub workspace: PathBuf,
    pub config: PathBuf,
    pub sessions: PathBuf,
    /// Set as environment variables, where ano reads API keys.
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
}

/// ano as it runs now.
struct Running {
    /// What it started from, to go back to when its successor cannot start.
    config: AppConfig,
    options: StartOptions,
    web: Arc<EmbeddedWeb>,
    mcp: Arc<dyn McpGateway>,
    /// Starts ano again when the settings page asks for it.
    watcher: JoinHandle<()>,
}

struct Core {
    runtime: Runtime,
    /// Held while ano starts or stops, so requests wait for it.
    running: tokio::sync::RwLock<Option<Running>>,
    /// The environment variables the app set, to clear those it drops.
    environment: Mutex<Vec<String>>,
    /// Why ano could not start last, for the requests that find it not
    /// running.
    failure: Mutex<Option<String>>,
}

static CORE: LazyLock<Core> = LazyLock::new(|| Core {
    runtime: tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("ano")
        // The run loop's futures are large; the default suits a desktop.
        .thread_stack_size(4 * 1024 * 1024)
        .build()
        .expect("the runtime starts"),
    running: tokio::sync::RwLock::new(None),
    environment: Mutex::default(),
    failure: Mutex::new(None),
});

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Start ano with `options`, ending the one that runs. When it cannot start
/// with them (a broken config file), the running one goes on, or starts
/// again as it was.
async fn start(options: StartOptions) -> Result<()> {
    let mut running = CORE.running.write().await;
    start_locked(&mut running, options).await
}

/// Start ano while holding `running`, as the app does at launch so that
/// the first requests wait for it. A failure is kept to tell them.
async fn start_with(
    mut running: tokio::sync::RwLockWriteGuard<'static, Option<Running>>,
    options: StartOptions,
) {
    if let Err(error) = start_locked(&mut running, options).await {
        eprintln!("warning: ano could not start: {error:#}");
    }
}

async fn start_locked(running: &mut Option<Running>, options: StartOptions) -> Result<()> {
    let result = start_running(running, options).await;
    *lock(&CORE.failure) = result.as_ref().err().map(|error| format!("{error:#}"));
    result
}

async fn start_running(running: &mut Option<Running>, options: StartOptions) -> Result<()> {
    if cfg!(target_os = "ios") {
        if let Err(error) = history::turn_on(&options.config) {
            eprintln!("warning: the history could not be turned on: {error:#}");
        }
    }
    let mut config = AppConfig::load_or_default(&options.config)?;
    if cfg!(target_os = "ios") {
        history::resolve(
            &mut config.history,
            &options.config.with_file_name("chronotope"),
        );
    }
    config.validate()?;
    let previous = running.take();
    if let Some(previous) = &previous {
        previous.watcher.abort();
        previous.web.close().await;
        previous.mcp.shutdown().await;
    }
    // Set only while no ano runs: other threads read the environment while
    // one does, and changing it under them is not safe.
    set_environment(&options.environment);
    let error = match open(config, options).await {
        Ok(started) => {
            *running = Some(started);
            return Ok(());
        }
        Err(error) => error,
    };
    if let Some(previous) = previous {
        set_environment(&previous.options.environment);
        match open(previous.config, previous.options).await {
            Ok(started) => *running = Some(started),
            Err(again) => eprintln!("warning: ano could not start again: {again:#}"),
        }
    }
    Err(error)
}

async fn open(config: AppConfig, options: StartOptions) -> Result<Running> {
    std::fs::create_dir_all(&options.workspace)
        .with_context(|| format!("failed to create {}", options.workspace.display()))?;
    let registry = ToolRegistry::new();
    register_builtin_tools(&registry)?;
    let mcp: Arc<dyn McpGateway> = Arc::new(McpPool::new(config.mcp_servers.clone()));
    let web = EmbeddedWeb::start(
        config.clone(),
        Arc::clone(&mcp),
        registry,
        EmbeddedOptions {
            workspace: options.workspace.clone(),
            user: USER.into(),
            sessions_dir: options.sessions.clone(),
            config_path: options.config.clone(),
            container: options.container.clone(),
        },
    )
    .await?;
    let web = Arc::new(web);
    let watched = Arc::clone(&web);
    let again = options.clone();
    let watcher = tokio::spawn(async move {
        watched.restart_requested().await;
        drop(watched);
        // In a task of its own, because starting aborts this one.
        tokio::spawn(restart(again));
    });
    Ok(Running {
        config,
        options,
        web,
        mcp,
        watcher,
    })
}

/// Boxed, because `start` leads back here.
fn restart(options: StartOptions) -> futures::future::BoxFuture<'static, ()> {
    Box::pin(async move {
        if let Err(error) = start(options).await {
            eprintln!("warning: ano could not restart: {error:#}");
        }
    })
}

fn set_environment(environment: &BTreeMap<String, String>) {
    let mut set = lock(&CORE.environment);
    for name in set.drain(..) {
        if !environment.contains_key(&name) {
            std::env::remove_var(name);
        }
    }
    for (name, value) in environment {
        std::env::set_var(name, value);
        set.push(name.clone());
    }
}

/// Answer `request` with the ano that runs, handing the response on in
/// parts until it ends or `cancelled` says so; it always ends with `End` or
/// `Error`.
async fn respond_to(
    request: Request<Body>,
    cancelled: oneshot::Receiver<()>,
    mut emit: impl FnMut(Response),
) {
    let web = match &*CORE.running.read().await {
        Some(running) => Arc::clone(&running.web),
        None => {
            let error = match &*lock(&CORE.failure) {
                Some(failure) => format!("ano is not running: {failure}"),
                None => "ano is not running".into(),
            };
            emit(Response::Error(error));
            return;
        }
    };
    let answered = async {
        let response = web.request(request).await;
        // An event stream may stay open for long, and must not keep a
        // server that was replaced.
        drop(web);
        emit(Response::Head(response.status().as_u16()));
        let mut body = response.into_body().into_data_stream();
        while let Some(Ok(bytes)) = body.next().await {
            emit(Response::Body(bytes.to_vec()));
        }
    };
    tokio::select! {
        biased;
        () = answered => {}
        _ = cancelled => {}
    }
    emit(Response::End);
}

fn build_request(
    method: &str,
    path: &str,
    headers: &BTreeMap<String, String>,
    body: Vec<u8>,
) -> Result<Request<Body>> {
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(name, value);
    }
    Ok(request.body(Body::from(body))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    /// The status and the body of a request; `cancel_after_head` ends it
    /// once it answers. Without a head, the status is 0 and the body is
    /// the error.
    fn ask(method: &str, path: &str, body: &str, cancel_after_head: bool) -> (u16, Vec<u8>) {
        let headers = BTreeMap::from([("content-type".into(), "application/json".into())]);
        let request = build_request(method, path, &headers, body.as_bytes().to_vec()).unwrap();
        let (sender, receiver) = channel();
        let (cancel, cancelled) = oneshot::channel();
        CORE.runtime
            .spawn(respond_to(request, cancelled, move |response| {
                sender.send(response).ok();
            }));
        let mut cancel = Some(cancel);
        let (mut status, mut bytes) = (0, Vec::new());
        loop {
            match receiver.recv_timeout(Duration::from_secs(10)).unwrap() {
                Response::Head(head) => {
                    status = head;
                    if cancel_after_head {
                        cancel.take().unwrap().send(()).ok();
                    }
                }
                Response::Body(part) => bytes.extend(part),
                Response::End => break,
                Response::Error(error) => {
                    bytes = error.into_bytes();
                    break;
                }
            }
        }
        // Nothing follows the end.
        assert!(receiver.recv_timeout(Duration::from_millis(50)).is_err());
        (status, bytes)
    }

    fn json(bytes: &[u8]) -> serde_json::Value {
        serde_json::from_slice(bytes).unwrap()
    }

    fn start_with(options: &StartOptions) -> Result<()> {
        CORE.runtime.block_on(start(options.clone()))
    }

    /// The URL of an MCP server that answers only those with `token`.
    fn mcp_server(token: &'static str) -> String {
        use axum::{http::HeaderMap, http::StatusCode, response::IntoResponse, Json};
        use serde_json::{json, Value};
        let answer = move |headers: HeaderMap, Json(asked): Json<Value>| async move {
            let sent = headers.get("authorization");
            if sent.is_none_or(|sent| sent != format!("Bearer {token}").as_str()) {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            let result = match asked["method"].as_str() {
                Some("initialize") => json!({
                    "protocolVersion": "2025-06-18",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "fake", "version": "1"},
                }),
                Some("tools/list") => {
                    json!({"tools": [{"name": "read", "inputSchema": {"type": "object"}}]})
                }
                _ => return StatusCode::ACCEPTED.into_response(),
            };
            Json(json!({"jsonrpc": "2.0", "id": asked["id"], "result": result})).into_response()
        };
        CORE.runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/mcp", listener.local_addr().unwrap());
            let app = axum::Router::new().route("/mcp", axum::routing::post(answer));
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            url
        })
    }

    // One test, because the app runs one ano.
    #[test]
    fn the_app_starts_asks_cancels_and_restarts() {
        assert_eq!(ask("GET", "/api/options", "", false).0, 0);

        let root = tempfile::tempdir().unwrap();
        // Keep the stores of the features out of the real home.
        std::env::set_var("HOME", root.path());
        std::env::set_var("XDG_DATA_HOME", root.path());
        let config = root.path().join("config.toml");
        std::fs::write(
            &config,
            "[agent]\nmodel = 'm'\n[api]\nbase_url = 'http://127.0.0.1:9/v1'\n",
        )
        .unwrap();
        let options = StartOptions {
            container: root.path().into(),
            workspace: root.path().join("workspace"),
            config: config.clone(),
            sessions: root.path().join("sessions"),
            environment: BTreeMap::from([("ANO_BRIDGE_TEST".into(), "x".into())]),
        };
        start_with(&options).unwrap();
        assert_eq!(std::env::var("ANO_BRIDGE_TEST").unwrap(), "x");

        let (status, body) = ask("GET", "/api/options", "", false);
        assert_eq!(status, 200);
        let instance = json(&body)["instance"].clone();

        let (status, body) = ask("POST", "/api/sessions", "{}", false);
        assert_eq!(status, 201, "{}", json(&body));
        let id = json(&body)["id"].as_str().unwrap().to_string();
        // An event stream stays open until it is cancelled.
        assert_eq!(
            ask("GET", &format!("/api/sessions/{id}/events"), "", true).0,
            200
        );

        // The settings page's restart starts ano again in the same process.
        assert_eq!(ask("POST", "/api/restart", "", false).0, 202);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if json(&ask("GET", "/api/options", "", false).1)["instance"] != instance {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "no restart");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(ask("GET", &format!("/api/sessions/{id}"), "", false).0, 200);

        // The token of an MCP server, which the settings page of the iOS app
        // keeps in the keychain, is there once ano starts again with it.
        let before = std::fs::read_to_string(&config).unwrap();
        let url = mcp_server("typed-token");
        std::fs::write(
            &config,
            format!("{before}\n[[mcp_servers]]\nlabel = 'notes'\nurl = '{url}'\nauthorization_env = 'MCP_NOTES_TOKEN'\n"),
        )
        .unwrap();
        let list = || ask("POST", "/api/mcp/tools", r#"{"label":"notes"}"#, false);
        let (status, body) = list();
        assert_eq!(status, 502);
        assert!(json(&body)["error"]
            .as_str()
            .unwrap()
            .contains("MCP_NOTES_TOKEN"));
        let mut typed = options.clone();
        typed
            .environment
            .insert("MCP_NOTES_TOKEN".into(), "typed-token".into());
        start_with(&typed).unwrap();
        let (status, body) = list();
        assert_eq!(status, 200, "{}", json(&body));
        assert_eq!(json(&body)["tools"][0]["name"], "read");

        // A broken config file is reported, and the running ano goes on.
        std::fs::write(&config, "[").unwrap();
        assert!(start_with(&options).is_err());
        assert_eq!(ask("GET", "/api/options", "", false).0, 200);

        // So is one that reads but names a provider that does not exist.
        std::fs::write(&config, "[agent]\nprovider = 'missing'\n").unwrap();
        assert!(start_with(&options).is_err());
        assert_eq!(ask("GET", "/api/options", "", false).0, 200);
    }
}
