//! ano inside an app. The iOS app talks to the web UI's API (docs/web.md)
//! through `ano_request`, with no socket in between; see
//! `ano::interface::web::EmbeddedWeb` and `include/ano_bridge.h`. The
//! screens of the iOS app and of the desktop app (apps/desktop) are in
//! [`app`].

use ano::{
    config::AppConfig,
    interface::web::{EmbeddedOptions, EmbeddedWeb},
    register_builtin_tools, McpGateway, McpPool, ToolRegistry,
};
use anyhow::{Context, Result};
use axum::{
    body::Body,
    http::{Request, Response},
};
use futures::StreamExt;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashMap},
    ffi::{c_char, c_void, CStr, CString},
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, LazyLock, Mutex, MutexGuard,
    },
};
use tokio::{runtime::Runtime, sync::oneshot, task::JoinHandle};

pub mod app;
mod history;

const HEAD: i32 = 0;
const BODY: i32 = 1;
const END: i32 = 2;
const ERROR: i32 = 3;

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
    /// Ends the response of a request when dropped or sent to.
    requests: Mutex<HashMap<u64, oneshot::Sender<()>>>,
    next_request: AtomicU64,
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
    requests: Mutex::default(),
    next_request: AtomicU64::new(1),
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
    config.validate()?;
    let embedded = cfg!(target_os = "ios") && history::wanted(&config.history);
    if embedded {
        config.history.token_env = Some(history::TOKEN_ENV.into());
        // Without it, ano keeps what it would send and sends it later.
        let data = options.config.with_file_name("chronotope");
        if let Err(error) = history::start_once(&data, &history::TOKEN).await {
            eprintln!("warning: chronotope could not start: {error}");
        }
    }
    let previous = running.take();
    if let Some(previous) = &previous {
        previous.watcher.abort();
        previous.web.close().await;
        previous.mcp.shutdown().await;
    }
    // Set only while no ano runs: other threads read the environment while
    // one does, and changing it under them is not safe.
    set_environment(&options.environment);
    if embedded {
        std::env::set_var(history::TOKEN_ENV, &*history::TOKEN);
    }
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

/// Where a response goes.
struct Receiver {
    context: *mut c_void,
    callback: AnoCallback,
}

pub type AnoCallback = extern "C" fn(*mut c_void, i32, i32, *const u8, usize);

// The app's callback may be called on any thread, one call at a time.
unsafe impl Send for Receiver {}
unsafe impl Sync for Receiver {}

impl Receiver {
    fn send(&self, kind: i32, status: i32, data: &[u8]) {
        (self.callback)(self.context, kind, status, data.as_ptr(), data.len());
    }
}

/// A part of a response, as `respond_to` hands it on.
enum Part {
    Head(u16, String),
    Body(Vec<u8>),
    End,
    Error(String),
}

impl From<Part> for ano_web_ui::Response {
    fn from(part: Part) -> Self {
        match part {
            Part::Head(status, _) => Self::Head(status),
            Part::Body(bytes) => Self::Body(bytes),
            Part::End => Self::End,
            Part::Error(error) => Self::Error(error),
        }
    }
}

async fn respond(request: Request<Body>, receiver: &Receiver, cancelled: oneshot::Receiver<()>) {
    respond_to(request, cancelled, |part| match part {
        Part::Head(status, headers) => receiver.send(HEAD, status.into(), headers.as_bytes()),
        Part::Body(bytes) => receiver.send(BODY, 0, &bytes),
        Part::End => receiver.send(END, 0, &[]),
        Part::Error(error) => receiver.send(ERROR, 0, error.as_bytes()),
    })
    .await
}

/// Answer `request` with the ano that runs, handing the response on in
/// parts until it ends or `cancelled` says so; it always ends with `End` or
/// `Error`.
async fn respond_to<R: From<Part>>(
    request: Request<Body>,
    cancelled: oneshot::Receiver<()>,
    mut emit: impl FnMut(R),
) {
    let mut emit = move |part: Part| emit(part.into());
    let web = match &*CORE.running.read().await {
        Some(running) => Arc::clone(&running.web),
        None => {
            let error = match &*lock(&CORE.failure) {
                Some(failure) => format!("ano is not running: {failure}"),
                None => "ano is not running".into(),
            };
            emit(Part::Error(error));
            return;
        }
    };
    let answered = async {
        let response = web.request(request).await;
        // An event stream may stay open for long, and must not keep a
        // server that was replaced.
        drop(web);
        emit(Part::Head(
            response.status().as_u16(),
            headers_json(&response),
        ));
        let mut body = response.into_body().into_data_stream();
        while let Some(Ok(bytes)) = body.next().await {
            emit(Part::Body(bytes.to_vec()));
        }
    };
    tokio::select! {
        biased;
        () = answered => {}
        _ = cancelled => {}
    }
    emit(Part::End);
}

fn headers_json<B>(response: &Response<B>) -> String {
    let headers: BTreeMap<&str, &str> = response
        .headers()
        .iter()
        .filter_map(|(name, value)| Some((name.as_str(), value.to_str().ok()?)))
        .collect();
    serde_json::to_string(&headers).unwrap_or_else(|_| "{}".into())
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

unsafe fn text<'a>(pointer: *const c_char) -> Result<&'a str> {
    if pointer.is_null() {
        anyhow::bail!("a string is missing");
    }
    Ok(CStr::from_ptr(pointer).to_str()?)
}

/// # Safety
/// `options_json` is a NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn ano_start(options_json: *const c_char) -> *mut c_char {
    let started = text(options_json)
        .and_then(|json| Ok(serde_json::from_str::<StartOptions>(json)?))
        .and_then(|options| CORE.runtime.block_on(start(options)));
    match started {
        Ok(()) => std::ptr::null_mut(),
        Err(error) => CString::new(format!("{error:#}").replace('\0', " "))
            .unwrap_or_default()
            .into_raw(),
    }
}

/// # Safety
/// The strings are NUL-terminated, `body` has `length` bytes (or is null),
/// and `context` stays valid until `callback` received END or ERROR.
#[no_mangle]
pub unsafe extern "C" fn ano_request(
    method: *const c_char,
    path: *const c_char,
    headers_json: *const c_char,
    body: *const u8,
    length: usize,
    context: *mut c_void,
    callback: AnoCallback,
) -> u64 {
    let receiver = Receiver { context, callback };
    let body = if body.is_null() {
        Vec::new()
    } else {
        std::slice::from_raw_parts(body, length).to_vec()
    };
    let headers = if headers_json.is_null() {
        Ok(BTreeMap::new())
    } else {
        text(headers_json).and_then(|json| Ok(serde_json::from_str(json)?))
    };
    let request =
        headers.and_then(|headers| build_request(text(method)?, text(path)?, &headers, body));
    let id = CORE.next_request.fetch_add(1, Ordering::Relaxed);
    let (cancel, cancelled) = oneshot::channel();
    lock(&CORE.requests).insert(id, cancel);
    CORE.runtime.spawn(async move {
        let receiver = receiver;
        match request {
            Ok(request) => respond(request, &receiver, cancelled).await,
            Err(error) => receiver.send(ERROR, 0, format!("{error:#}").as_bytes()),
        }
        lock(&CORE.requests).remove(&id);
    });
    id
}

#[no_mangle]
pub extern "C" fn ano_cancel(request: u64) {
    if let Some(cancel) = lock(&CORE.requests).remove(&request) {
        cancel.send(()).ok();
    }
}

/// # Safety
/// `string` came from `ano_start` and was not freed yet, or is null.
#[no_mangle]
pub unsafe extern "C" fn ano_string_free(string: *mut c_char) {
    if !string.is_null() {
        drop(CString::from_raw(string));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{channel, Sender};
    use std::time::Duration;

    type Event = (i32, i32, Vec<u8>);

    extern "C" fn collect(
        context: *mut c_void,
        kind: i32,
        status: i32,
        data: *const u8,
        length: usize,
    ) {
        let data = unsafe { std::slice::from_raw_parts(data, length) }.to_vec();
        let sender = unsafe { &*context.cast::<Sender<Event>>() };
        sender.send((kind, status, data)).unwrap();
    }

    fn c(text: &str) -> CString {
        CString::new(text).unwrap()
    }

    /// The events of a request; `cancel_after_head` ends it once it answers.
    fn ask(method: &str, path: &str, body: &str, cancel_after_head: bool) -> Vec<Event> {
        let (sender, receiver) = channel::<Event>();
        let sender = Box::into_raw(Box::new(sender));
        let id = unsafe {
            ano_request(
                c(method).as_ptr(),
                c(path).as_ptr(),
                c(r#"{"content-type":"application/json"}"#).as_ptr(),
                body.as_ptr(),
                body.len(),
                sender.cast(),
                collect,
            )
        };
        let mut events = Vec::new();
        loop {
            let event = receiver.recv_timeout(Duration::from_secs(10)).unwrap();
            let kind = event.0;
            events.push(event);
            if kind == HEAD && cancel_after_head {
                ano_cancel(id);
            }
            if kind == END || kind == ERROR {
                // Nothing follows the end.
                assert!(receiver.recv_timeout(Duration::from_millis(50)).is_err());
                drop(unsafe { Box::from_raw(sender) });
                return events;
            }
        }
    }

    fn body(events: &[Event]) -> serde_json::Value {
        let bytes: Vec<u8> = events
            .iter()
            .filter(|event| event.0 == BODY)
            .flat_map(|event| event.2.clone())
            .collect();
        serde_json::from_slice(&bytes).unwrap()
    }

    // One test, because the app runs one ano.
    #[test]
    fn the_app_starts_asks_cancels_and_restarts() {
        assert_eq!(ask("GET", "/api/options", "", false)[0].0, ERROR);

        let root = tempfile::tempdir().unwrap();
        // Keep the stores of the features out of the real home.
        std::env::set_var("HOME", root.path());
        std::env::set_var("XDG_DATA_HOME", root.path());
        let config = root.path().join("config.toml");
        std::fs::write(&config, "[api]\nbase_url = 'http://127.0.0.1:9/v1'\n").unwrap();
        let options = serde_json::json!({
            "container": root.path(),
            "workspace": root.path().join("workspace"),
            "config": config,
            "sessions": root.path().join("sessions"),
            "environment": {"ANO_BRIDGE_TEST": "x"},
        });
        let error = unsafe { ano_start(c(&options.to_string()).as_ptr()) };
        assert!(error.is_null());
        assert_eq!(std::env::var("ANO_BRIDGE_TEST").unwrap(), "x");

        let events = ask("GET", "/api/options", "", false);
        assert_eq!((events[0].0, events[0].1), (HEAD, 200));
        let instance = body(&events)["instance"].clone();

        let events = ask("POST", "/api/sessions", "{}", false);
        assert_eq!(events[0].1, 201, "{}", body(&events));
        let id = body(&events)["id"].as_str().unwrap().to_string();
        // An event stream stays open until it is cancelled.
        let events = ask("GET", &format!("/api/sessions/{id}/events"), "", true);
        assert_eq!(events.last().unwrap().0, END);

        // The settings page's restart starts ano again in the same process.
        assert_eq!(ask("POST", "/api/restart", "", false)[0].1, 202);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if body(&ask("GET", "/api/options", "", false))["instance"] != instance {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "no restart");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            ask("GET", &format!("/api/sessions/{id}"), "", false)[0].1,
            200
        );

        // A broken config file is reported, and the running ano goes on.
        std::fs::write(&config, "[").unwrap();
        let error = unsafe { ano_start(c(&options.to_string()).as_ptr()) };
        assert!(!error.is_null());
        unsafe { ano_string_free(error) };
        assert_eq!(ask("GET", "/api/options", "", false)[0].1, 200);

        // So is one that reads but names a provider that does not exist.
        std::fs::write(&config, "[agent]\nprovider = 'missing'\n").unwrap();
        let error = unsafe { ano_start(c(&options.to_string()).as_ptr()) };
        assert!(!error.is_null());
        unsafe { ano_string_free(error) };
        assert_eq!(ask("GET", "/api/options", "", false)[0].1, 200);
    }
}
