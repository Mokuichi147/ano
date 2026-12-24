use super::{
    access::Access,
    close_sessions,
    devices::Devices,
    queue::Said,
    restore_sessions, router,
    saved::SavedSessions,
    serve,
    session::{SendRefused, TurnRefused},
    startup_message, WebOptions, WebState, MAX_SESSIONS, TOKEN_ENV,
};
use crate::{
    application::registry::ToolRegistry,
    config::AppConfig,
    domain::tool::ToolDefinition,
    harness::Harness,
    infrastructure::{
        devices::DeviceStore, mcp::McpPool, mcp_oauth::OAuthStore, mcp_tools::McpToolStore,
    },
};
use axum::{http::StatusCode, routing::post, Json, Router};
use futures::StreamExt;
use serde_json::{json, Value};
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};
use tokio::{sync::Notify, task::JoinSet};

mod devices;
mod folders;
mod shared;

const TOKEN: &str = "secret-token";
/// The cookie that holds the token on the test server.
const COOKIE: &str = "ano_web_1";
/// The host that a browser on another machine names.
const OTHER_HOST: &str = "192.168.1.5:8787";

#[test]
fn form_fonts_prevent_focus_zoom_without_restricting_page_zoom() {
    // Keep the font rule before the first media query so it is not gated by
    // touch/hover capabilities:
    // an iOS device can also have a mouse or trackpad attached.
    let base_css = super::STYLE_CSS.split("@media").next().unwrap();
    assert!(base_css.contains("input, textarea, select { font-size: 16px !important; }"));

    // Keep pinch-to-zoom available rather than hiding the problem by
    // restricting the viewport's scale.
    let viewport = super::INDEX_HTML
        .lines()
        .find(|line| line.contains("name=\"viewport\""))
        .unwrap();
    assert!(viewport.contains("content=\"width=device-width, initial-scale=1\""));
}

/// A Responses API that answers by the last input item: "approve" calls the
/// tool that needs approval (after loading it with `tool_search`), "hang"
/// never answers, and anything else gets a Markdown answer.
async fn fake_api(hanging: Arc<Notify>) -> String {
    let app = Router::new().route(
        "/v1/responses",
        post(move |Json(payload): Json<Value>| {
            let hanging = Arc::clone(&hanging);
            async move {
                let last = payload["input"].as_array().unwrap().last().unwrap().clone();
                let text = last["content"][0]["text"].as_str().unwrap_or_default();
                let output = if text == "hang" {
                    hanging.notify_one();
                    return std::future::pending::<Json<Value>>().await;
                } else if text == "approve" {
                    json!([{"type": "function_call", "call_id": "search", "name": "tool_search", "arguments": "{\"query\":\"guarded_tool\"}"}])
                } else if last["call_id"] == "search" {
                    json!([{"type": "function_call", "call_id": "guarded", "name": "guarded_tool", "arguments": "{}"}])
                } else if payload["instructions"]
                    .as_str()
                    .is_some_and(|instructions| instructions.contains(super::SPOKEN_REPLY))
                {
                    json!([{"type": "message", "content": [{"type": "output_text", "text": "spoken"}]}])
                } else if last["call_id"] == "guarded" {
                    let answer = format!("result: {}", last["output"].as_str().unwrap_or_default());
                    json!([{"type": "message", "content": [{"type": "output_text", "text": answer}]}])
                } else {
                    json!([{"type": "message", "content": [{"type": "output_text", "text": "**done**"}]}])
                };
                Json(json!({"id": "response", "status": "completed", "output": output}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

struct Server {
    url: String,
    state: Arc<WebState>,
    http: reqwest::Client,
    _workspace: tempfile::TempDir,
}

impl Server {
    async fn start(api_url: &str) -> Self {
        Self::start_saving(api_url, None).await
    }

    /// A server that keeps sessions in `saved` and opens those kept there.
    async fn start_saving(api_url: &str, saved: Option<&std::path::Path>) -> Self {
        Self::start_with(api_url, saved, |_| {}).await
    }

    /// `start_saving`, with the harness changed by `configure`.
    async fn start_with(
        api_url: &str,
        saved: Option<&std::path::Path>,
        configure: impl FnOnce(&mut Harness),
    ) -> Self {
        let config = format!(
            "[agent]\nprovider = 'fake'\n[providers.fake]\nbase_url = '{api_url}'\nmodel = 'fake-model'\nstream = false\nmax_retries = 0\n[presets.quick]\nprovider = 'fake'\nmodel = 'quick-model'"
        );
        Self::start_configured(&config, saved, configure).await
    }

    /// A server with the settings `config`, keeping sessions in `saved`.
    async fn start_configured(
        config: &str,
        saved: Option<&std::path::Path>,
        configure: impl FnOnce(&mut Harness),
    ) -> Self {
        let config = AppConfig::parse(config).unwrap();
        let registry = ToolRegistry::new();
        registry
            .register(
                ToolDefinition::new(
                    "guarded_tool",
                    "A test tool that needs approval",
                    json!({"type": "object", "properties": {}, "additionalProperties": false}),
                )
                .with_approval(),
                |_| async { Ok(json!("ran")) },
            )
            .unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let mut harness = Harness::bare(registry);
        configure(&mut harness);
        let state = Arc::new(WebState {
            harness,
            config,
            mcp: Arc::new(McpPool::new(Vec::new())),
            user: "default".into(),
            default_workspace: workspace.path().to_path_buf(),
            workspace_root: None,
            access: Access::new(Some(TOKEN.into()), 1),
            sessions: RwLock::default(),
            saved: saved.map(|dir| Arc::new(SavedSessions::new(dir, "default").unwrap())),
            creating: tokio::sync::Mutex::new(()),
            turns: Mutex::new(JoinSet::new()),
            config_path: workspace.path().join(".ano/config.toml"),
            restart: Notify::new(),
            restarting: std::sync::atomic::AtomicBool::new(false),
            instance: uuid::Uuid::new_v4().to_string(),
            mcp_login: tokio::sync::Mutex::new(None),
            oauth: OAuthStore::new(workspace.path().join("oauth")),
            tool_store: McpToolStore::new(workspace.path().join("mcp-tools")),
            closing: tokio::sync::watch::Sender::new(false),
            devices: Devices::new(DeviceStore::new(workspace.path().join("devices"))).unwrap(),
            sharing: tokio::sync::Mutex::new(()),
            writing_shared: Mutex::new(()),
            restart_waits: std::sync::atomic::AtomicBool::new(false),
        });
        restore_sessions(&state).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = router(Arc::clone(&state)).into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            url,
            state,
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            _workspace: workspace,
        }
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.url))
            .header("cookie", format!("other=1; {COOKIE}={TOKEN}"))
    }

    async fn post(&self, path: &str, body: Value) -> reqwest::Response {
        self.request(reqwest::Method::POST, path)
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    /// The session's logged events, once one of `kind` has arrived.
    async fn wait_for(&self, id: &str, kind: &str, count: usize) -> Vec<Value> {
        let session = self.state.session(id).unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let events: Vec<Value> = session
                    .log
                    .subscribe(0)
                    .0
                    .iter()
                    .filter(|event| event.id.is_some())
                    .map(|event| serde_json::from_str(&event.data).unwrap())
                    .collect();
                if events.iter().filter(|event| event["type"] == kind).count() >= count {
                    return events;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no {kind} event"))
    }
}

#[tokio::test]
async fn this_machine_needs_no_token_but_other_machines_and_sites_do() {
    let server = Server::start("http://127.0.0.1:9/v1").await;
    let http = &server.http;
    let get = |path: &str, host: &str, cookie: Option<String>| {
        let mut request = http
            .get(format!("{}{path}", server.url))
            .header("host", host.to_string());
        if let Some(cookie) = cookie {
            request = request.header("cookie", cookie);
        }
        request.send()
    };

    // A browser on this machine.
    let api = http
        .get(format!("{}/api/sessions", server.url))
        .send()
        .await
        .unwrap();
    assert_eq!(api.status(), StatusCode::OK);
    assert_eq!(api.json::<Value>().await.unwrap(), json!([]));
    let page = http.get(format!("{}/", server.url)).send().await.unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    assert!(page.text().await.unwrap().contains("/assets/main.js"));

    // Another site whose name resolves to this machine (DNS rebinding).
    let rebound = get("/api/sessions", "attacker.example:8787", None)
        .await
        .unwrap();
    assert_eq!(rebound.status(), StatusCode::UNAUTHORIZED);

    // Another machine: the token, then the cookie.
    let locked = get("/", OTHER_HOST, None).await.unwrap();
    assert_eq!(locked.status(), StatusCode::UNAUTHORIZED);
    assert!(locked.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .contains("default-src 'self'"));
    let wrong = get("/?token=nope", OTHER_HOST, None).await.unwrap();
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
    let login = get(&format!("/?token={TOKEN}"), OTHER_HOST, None)
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::SEE_OTHER);
    assert_eq!(login.headers()["location"], "/");
    let cookie = login.headers()["set-cookie"].to_str().unwrap();
    assert!(
        cookie.starts_with(&format!("{COOKIE}={TOKEN};")),
        "{cookie}"
    );
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
    let page = get("/", OTHER_HOST, Some(format!("{COOKIE}={TOKEN}")))
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let api = get(
        "/api/sessions",
        OTHER_HOST,
        Some(format!("{COOKIE}={TOKEN}")),
    )
    .await
    .unwrap();
    assert_eq!(api.status(), StatusCode::OK);
    let wrong = get(
        "/api/sessions",
        OTHER_HOST,
        Some(format!("{COOKIE}=secret-tokem")),
    )
    .await
    .unwrap();
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);

    // A page of another site cannot change anything, token or not.
    let forged = server
        .request(reqwest::Method::POST, "/api/sessions")
        .header("origin", "https://attacker.example")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(forged.status(), StatusCode::FORBIDDEN);
    assert!(server.state.sessions().is_empty());

    for (path, content_type) in [
        ("/assets/main.js", "text/javascript"),
        ("/assets/style.css", "text/css"),
        ("/assets/pkg/ano_web_ui.js", "text/javascript"),
        ("/assets/pkg/ano_web_ui_bg.wasm", "application/wasm"),
    ] {
        let asset = get(path, OTHER_HOST, None).await.unwrap();
        assert_eq!(asset.status(), StatusCode::OK, "{path}");
        assert_eq!(asset.headers()["content-type"], content_type, "{path}");
    }
}

/// The events of a session that tell where its messages went, in order.
fn messages_in(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| {
            let kind = event["type"].as_str().unwrap();
            let text = event["text"].as_str().unwrap_or_default();
            match kind {
                "user_message" | "message_queued" | "message_dropped" | "message" => {
                    Some(format!("{kind}: {text}"))
                }
                "turn_started" | "turn_finished" => Some(kind.to_string()),
                _ => None,
            }
        })
        .collect()
}

#[tokio::test]
async fn what_is_said_while_a_turn_runs_joins_it_or_starts_the_next() {
    let hanging = Arc::new(Notify::new());
    let server = Server::start(&fake_api(Arc::clone(&hanging)).await).await;
    let created: Value = server
        .post("/api/sessions", json!({"approval_mode": "ask"}))
        .await
        .json()
        .await
        .unwrap();
    let id = created["id"].as_str().unwrap().to_string();
    let say = async |text: &str| {
        let sent = server
            .post(
                &format!("/api/sessions/{id}/messages"),
                json!({ "text": text }),
            )
            .await;
        assert_eq!(sent.status(), StatusCode::ACCEPTED);
    };

    // Said while a tool waits for approval: the model gets it with the
    // tool's result, in the same turn.
    say("approve").await;
    let events = server.wait_for(&id, "approval_requested", 1).await;
    say("and this").await;
    let approval = events.last().unwrap()["id"].as_str().unwrap().to_string();
    server
        .post(
            &format!("/api/sessions/{id}/approvals/{approval}"),
            json!({"approved": true}),
        )
        .await;
    let events = server.wait_for(&id, "turn_finished", 1).await;
    assert_eq!(
        messages_in(&events),
        [
            "user_message: approve",
            "turn_started",
            "message_queued: and this",
            "user_message: and this",
            "message: **done**",
            "turn_finished",
        ]
    );
    let queued = |kind: &str, field: &str| {
        events
            .iter()
            .filter(|event| event["type"] == kind)
            .find_map(|event| event[field].as_str().map(str::to_string))
    };
    assert_eq!(
        queued("message_queued", "id"),
        queued("user_message", "queued")
    );

    // Stopping a turn drops what waited for it; the next message starts a
    // turn as usual.
    say("hang").await;
    tokio::time::timeout(Duration::from_secs(5), hanging.notified())
        .await
        .unwrap();
    say("never sent").await;
    server
        .post(&format!("/api/sessions/{id}/cancel"), json!(null))
        .await;
    let before = server.wait_for(&id, "turn_finished", 2).await.len();
    say("hello").await;
    let events = server.wait_for(&id, "turn_finished", 3).await;
    assert_eq!(
        messages_in(&events)[6..11],
        [
            "user_message: hang",
            "turn_started",
            "message_queued: never sent",
            "message_dropped: never sent",
            "turn_finished",
        ]
    );
    assert!(messages_in(&events[before..]).contains(&"user_message: hello".to_string()));
}

/// A Responses API that answers once `release` lets it.
async fn slow_api(asked: Arc<Notify>, release: Arc<Notify>) -> String {
    let app = Router::new().route(
        "/v1/responses",
        post(move |Json(payload): Json<Value>| {
            let (asked, release) = (Arc::clone(&asked), Arc::clone(&release));
            async move {
                asked.notify_one();
                release.notified().await;
                let last = payload["input"].as_array().unwrap().last().unwrap().clone();
                let heard = last["content"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|part| part["text"].as_str())
                    .filter(|text| !text.starts_with("Runtime notice"))
                    .collect::<Vec<_>>()
                    .join("+");
                Json(json!({"id": "response", "status": "completed", "output": [
                    {"type": "message", "content": [{"type": "output_text", "text": heard}]}
                ]}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

#[tokio::test]
async fn what_waits_when_the_answer_comes_starts_one_next_turn() {
    let (asked, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let server = Server::start(&slow_api(Arc::clone(&asked), Arc::clone(&release)).await).await;
    let created: Value = server
        .post("/api/sessions", json!({}))
        .await
        .json()
        .await
        .unwrap();
    let id = created["id"].as_str().unwrap().to_string();
    let path = format!("/api/sessions/{id}/messages");
    server.post(&path, json!({"text": "one"})).await;
    tokio::time::timeout(Duration::from_secs(5), asked.notified())
        .await
        .unwrap();
    for text in ["two", "three"] {
        let sent = server.post(&path, json!({ "text": text })).await;
        assert_eq!(sent.status(), StatusCode::ACCEPTED);
    }
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), asked.notified())
        .await
        .unwrap();
    release.notify_one();
    let events = server.wait_for(&id, "turn_finished", 2).await;
    assert_eq!(
        messages_in(&events),
        [
            "user_message: one",
            "turn_started",
            "message_queued: two",
            "message_queued: three",
            "message: one",
            "turn_finished",
            "user_message: two",
            "user_message: three",
            "turn_started",
            "message: two+three",
            "turn_finished",
        ]
    );
}

#[tokio::test]
async fn a_session_works_in_its_folder_and_asks_the_page_for_approval() {
    let hanging = Arc::new(Notify::new());
    let server = Server::start(&fake_api(Arc::clone(&hanging)).await).await;
    let options: Value = server
        .request(reqwest::Method::GET, "/api/options")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(options["max_sessions"], MAX_SESSIONS);
    assert_eq!(
        options["can_run_commands"],
        crate::infrastructure::tools::CAN_START_PROCESSES
    );
    assert_eq!(options["default_preset"]["name"], "default");
    assert_eq!(options["default_approval_mode"], "auto");

    let folder = tempfile::tempdir().unwrap();
    let missing = server
        .post(
            "/api/sessions",
            json!({"workspace": folder.path().join("missing")}),
        )
        .await;
    assert_eq!(missing.status(), StatusCode::BAD_REQUEST);
    assert!(missing.json::<Value>().await.unwrap()["error"]
        .as_str()
        .unwrap()
        .contains("workspace does not exist"));

    // A missing folder is created only once the page confirms it.
    let new_folder = folder.path().join("new");
    let missing = server
        .post("/api/sessions", json!({"workspace": new_folder}))
        .await;
    assert_eq!(missing.status(), StatusCode::BAD_REQUEST);
    let missing: Value = missing.json().await.unwrap();
    assert_eq!(
        missing["missing_workspace"],
        json!(std::fs::canonicalize(folder.path()).unwrap().join("new"))
    );
    assert!(!new_folder.exists());
    let confirmed = server
        .post(
            "/api/sessions",
            json!({"workspace": new_folder, "create_workspace": true}),
        )
        .await;
    assert_eq!(confirmed.status(), StatusCode::CREATED);
    assert!(new_folder.is_dir());
    let id = confirmed.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    server
        .request(reqwest::Method::DELETE, &format!("/api/sessions/{id}"))
        .send()
        .await
        .unwrap();

    let created = server
        .post(
            "/api/sessions",
            json!({"workspace": folder.path(), "allow_writes": true, "approval_mode": "ask"}),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let session: Value = created.json().await.unwrap();
    let id = session["id"].as_str().unwrap().to_string();
    assert_eq!(
        session["workspace"],
        json!(std::fs::canonicalize(folder.path()).unwrap())
    );
    assert_eq!(session["allow_writes"], true);
    assert_eq!(session["running"], false);
    assert!(session["model"].as_str().unwrap().contains("fake-model"));
    // Sessions open side by side.
    let second = server
        .post("/api/sessions", json!({"workspace": folder.path()}))
        .await;
    assert_eq!(second.status(), StatusCode::CREATED);
    let listed: Value = server
        .request(reqwest::Method::GET, "/api/sessions")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 2);

    // A plain turn: the answer arrives as rendered Markdown.
    let sent = server
        .post(
            &format!("/api/sessions/{id}/messages"),
            json!({"text": "hello"}),
        )
        .await;
    assert_eq!(sent.status(), StatusCode::ACCEPTED);
    let events = server.wait_for(&id, "turn_finished", 1).await;
    let message = events
        .iter()
        .find(|event| event["type"] == "message")
        .unwrap();
    assert_eq!(message["html"], "<p><strong>done</strong></p>\n");
    let finished = events.last().unwrap();
    assert_eq!(finished["type"], "turn_finished");
    assert_eq!(finished["outcome"], "completed");
    assert_eq!(finished["usage"]["responses"], 1);

    // A turn whose tool needs approval waits for the page's answer.
    server
        .post(
            &format!("/api/sessions/{id}/messages"),
            json!({"text": "approve"}),
        )
        .await;
    let events = server.wait_for(&id, "approval_requested", 1).await;
    let request = events
        .iter()
        .find(|event| event["type"] == "approval_requested")
        .unwrap();
    assert_eq!(request["target"], "guarded_tool");
    assert_eq!(request["mcp"], false);
    let status: Value = server
        .request(reqwest::Method::GET, &format!("/api/sessions/{id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["running"], true);
    let approval = request["id"].as_str().unwrap();
    let answered = server
        .post(
            &format!("/api/sessions/{id}/approvals/{approval}"),
            json!({"approved": true}),
        )
        .await;
    assert_eq!(answered.status(), StatusCode::NO_CONTENT);
    let events = server.wait_for(&id, "turn_finished", 2).await;
    assert!(events
        .iter()
        .any(|event| event["type"] == "approval_resolved" && event["approved"] == true));
    let answer = events
        .iter()
        .rev()
        .find(|event| event["type"] == "message")
        .unwrap();
    assert_eq!(answer["text"], "result: \"ran\"");
    let repeated = server
        .post(
            &format!("/api/sessions/{id}/approvals/{approval}"),
            json!({"approved": true}),
        )
        .await;
    assert_eq!(repeated.status(), StatusCode::NOT_FOUND);

    // A page that reconnects reads what it missed after its last event.
    let last_id = events.len() - 1;
    let stream = server
        .request(reqwest::Method::GET, &format!("/api/sessions/{id}/events"))
        .header(
            "last-event-id",
            format!("{}-{last_id}", server.state.instance),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(stream.headers()["content-type"], "text/event-stream");
    let mut body = stream.bytes_stream();
    let chunk = String::from_utf8(body.next().await.unwrap().unwrap().to_vec()).unwrap();
    let next = format!("id: {}-{}", server.state.instance, last_id + 1);
    assert!(chunk.contains(&next), "{chunk}");
    assert!(chunk.contains("turn_finished"), "{chunk}");
    assert!(!chunk.contains("user_message"), "{chunk}");
    drop(body);

    // Stopping a hanging turn ends it; the conversation goes on.
    server
        .post(
            &format!("/api/sessions/{id}/messages"),
            json!({"text": "hang"}),
        )
        .await;
    tokio::time::timeout(Duration::from_secs(5), hanging.notified())
        .await
        .unwrap();
    let cancelled: Value = server
        .post(&format!("/api/sessions/{id}/cancel"), json!(null))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(cancelled["cancelled"], true);
    let events = server.wait_for(&id, "turn_finished", 3).await;
    assert_eq!(events.last().unwrap()["cancelled"], true);
    server
        .post(
            &format!("/api/sessions/{id}/messages"),
            json!({"text": "hello"}),
        )
        .await;
    server.wait_for(&id, "turn_finished", 4).await;

    // Ending the session makes room for a new one.
    let ended = server
        .request(reqwest::Method::DELETE, &format!("/api/sessions/{id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(ended.status(), StatusCode::NO_CONTENT);
    let gone = server
        .request(reqwest::Method::GET, &format!("/api/sessions/{id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(gone.status(), StatusCode::NOT_FOUND);
    let next = server
        .post("/api/sessions", json!({"workspace": folder.path()}))
        .await;
    assert_eq!(next.status(), StatusCode::CREATED);
    assert_eq!(next.json::<Value>().await.unwrap()["approval_mode"], "auto");
}

#[tokio::test]
async fn shutting_down_ends_the_event_streams_of_open_pages() {
    let server = Server::start("http://127.0.0.1:9/v1").await;
    let created: Value = server
        .post("/api/sessions", json!({}))
        .await
        .json()
        .await
        .unwrap();
    let id = created["id"].as_str().unwrap();
    let mut events = server
        .request(reqwest::Method::GET, &format!("/api/sessions/{id}/events"))
        .send()
        .await
        .unwrap()
        .bytes_stream();

    close_sessions(&server.state).await;

    let mut received = String::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(chunk) = events.next().await {
            received.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
        }
    })
    .await
    .expect("the event stream stays open");
    // Which is not the end of the session.
    assert!(!received.contains(r#""closed""#), "{received}");
    let again = server
        .request(reqwest::Method::GET, &format!("/api/sessions/{id}/events"))
        .send()
        .await
        .unwrap();
    assert_eq!(again.status(), StatusCode::OK);
    assert!(again.text().await.unwrap().starts_with("retry: "));
    assert!(server.state.sessions().is_empty());
}

#[tokio::test]
async fn ending_a_running_session_stops_its_turn_before_it_reports_the_end() {
    let hanging = Arc::new(Notify::new());
    let server = Server::start(&fake_api(Arc::clone(&hanging)).await).await;
    let created: Value = server
        .post("/api/sessions", json!({}))
        .await
        .json()
        .await
        .unwrap();
    let id = created["id"].as_str().unwrap().to_string();
    let session = server.state.session(&id).unwrap();
    server
        .post(
            &format!("/api/sessions/{id}/messages"),
            json!({"text": "hang"}),
        )
        .await;
    tokio::time::timeout(Duration::from_secs(5), hanging.notified())
        .await
        .unwrap();

    let ended = server
        .request(reqwest::Method::DELETE, &format!("/api/sessions/{id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(ended.status(), StatusCode::NO_CONTENT);

    // The turn had stopped when the deletion was answered, and nothing
    // follows the end.
    let types: Vec<Value> = session
        .log
        .subscribe(0)
        .0
        .iter()
        .map(|event| serde_json::from_str::<Value>(&event.data).unwrap()["type"].clone())
        .collect();
    assert_eq!(
        types[types.len() - 2..],
        [json!("turn_finished"), json!("closed")]
    );
    assert!(
        session.send_message(Said::new("again".into(), false)).err()
            == Some(SendRefused::Turn(TurnRefused::Closed))
    );
    let sent = server
        .post(
            &format!("/api/sessions/{id}/messages"),
            json!({"text": "again"}),
        )
        .await;
    assert_eq!(sent.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_server_needs_a_token_fit_for_urls_and_cookies() {
    let start = |bind: &str, token: &str| {
        serve(
            AppConfig::without_features(),
            Arc::new(McpPool::new(Vec::new())),
            ToolRegistry::new(),
            WebOptions {
                bind: bind.into(),
                workspace: std::env::temp_dir(),
                any_workspace: false,
                user: "default".into(),
                token: super::WebToken::Given(token.into()),
                authenticate: true,
                sessions_dir: None,
                config_path: std::env::temp_dir().join("ano-missing-config.toml"),
            },
        )
    };
    for token in ["", "abc;xyz", "a b", "トークン"] {
        let error = start("127.0.0.1:0", token).await.unwrap_err().to_string();
        assert!(error.contains(TOKEN_ENV), "{error}");
    }
}

#[test]
fn the_printed_urls_need_the_token_only_from_other_machines() {
    let message = |address: &str, token| startup_message(address.parse().unwrap(), None, token);
    assert_eq!(
        message("127.0.0.1:8787", Some("t")),
        "ano web UI: http://127.0.0.1:8787/"
    );
    assert_eq!(
        message("0.0.0.0:8787", Some("t")),
        "ano web UI: http://127.0.0.1:8787/\nFrom other machines: http://<this machine's address>:8787/?token=t"
    );
    assert_eq!(
        startup_message(
            "0.0.0.0:8787".parse().unwrap(),
            Some("192.168.1.5".parse().unwrap()),
            Some("t")
        ),
        "ano web UI: http://127.0.0.1:8787/\nFrom other machines: http://192.168.1.5:8787/?token=t"
    );
    assert_eq!(message("[::]:8787", None), "ano web UI: http://[::1]:8787/");
    assert_eq!(
        message("192.168.1.5:8787", Some("t")),
        "ano web UI: http://192.168.1.5:8787/?token=t"
    );
    assert_eq!(
        message("192.168.1.5:8787", None),
        "ano web UI: http://192.168.1.5:8787/"
    );
}

/// A session continues with another preset between turns, and opens with
/// it after a restart; a preset that does not exist changes nothing.
#[tokio::test]
async fn a_session_switches_its_preset_and_keeps_it() {
    let api = fake_api(Arc::new(Notify::new())).await;
    let saved = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let id = {
        let server = Server::start_saving(&api, Some(saved.path())).await;
        let session: Value = server
            .post("/api/sessions", json!({"workspace": folder.path()}))
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(session["preset"], "default");
        let id = session["id"].as_str().unwrap().to_string();
        let path = format!("/api/sessions/{id}/preset");

        let unknown = server.post(&path, json!({"preset": "missing"})).await;
        assert_eq!(unknown.status(), StatusCode::CONFLICT);
        let switched = server.post(&path, json!({"preset": "quick"})).await;
        assert_eq!(switched.status(), StatusCode::OK);
        let switched: Value = switched.json().await.unwrap();
        assert_eq!(switched["preset"], "quick");
        assert!(switched["model"].as_str().unwrap().contains("quick-model"));

        server
            .post(
                &format!("/api/sessions/{id}/messages"),
                json!({"text": "hi"}),
            )
            .await;
        server.wait_for(&id, "turn_finished", 1).await;
        close_sessions(&server.state).await;
        id
    };

    let server = Server::start_saving(&api, Some(saved.path())).await;
    let status = server.state.session(&id).unwrap().status();
    assert_eq!(status.info.preset, "quick");
    assert!(status.info.model.contains("quick-model"));
    let back = server
        .post(
            &format!("/api/sessions/{id}/preset"),
            json!({"preset": "default"}),
        )
        .await;
    let back: Value = back.json().await.unwrap();
    assert!(back["model"].as_str().unwrap().contains("fake-model"));
}

/// A saved session is open again after the server restarts, with its title
/// and what was said, and continues its conversation; deleting it removes
/// its files.
#[tokio::test]
async fn saved_sessions_survive_a_restart() {
    let api = fake_api(Arc::new(Notify::new())).await;
    let saved = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let id = {
        let server = Server::start_saving(&api, Some(saved.path())).await;
        let created = server
            .post("/api/sessions", json!({"workspace": folder.path()}))
            .await;
        assert_eq!(created.status(), StatusCode::CREATED);
        let session: Value = created.json().await.unwrap();
        assert_eq!(session["saved"], true);
        let id = session["id"].as_str().unwrap().to_string();
        server
            .post(
                &format!("/api/sessions/{id}/messages"),
                json!({"text": "hello\nmore"}),
            )
            .await;
        server.wait_for(&id, "turn_finished", 1).await;
        close_sessions(&server.state).await;
        id
    };
    assert!(saved
        .path()
        .join("default")
        .join(&id)
        .join("conversation.json")
        .is_file());

    let server = Server::start_saving(&api, Some(saved.path())).await;
    let listed: Value = server
        .request(reqwest::Method::GET, "/api/sessions")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let session = &listed[0];
    assert_eq!(session["id"], id.as_str());
    assert_eq!(session["title"], "hello");
    assert_eq!(
        session["workspace"],
        json!(std::fs::canonicalize(folder.path()).unwrap())
    );
    let restored = server.state.session(&id).unwrap();
    let (backlog, _) = restored.log.subscribe(0);
    let kinds: Vec<Value> = backlog
        .iter()
        .map(|event| serde_json::from_str::<Value>(&event.data).unwrap()["type"].clone())
        .collect();
    assert_eq!(kinds, [json!("user_message"), json!("message")]);

    // The conversation goes on from where it was.
    server
        .post(
            &format!("/api/sessions/{id}/messages"),
            json!({"text": "again"}),
        )
        .await;
    let events = server.wait_for(&id, "turn_finished", 1).await;
    assert_eq!(events.last().unwrap()["usage"]["responses"], 2);

    server
        .request(reqwest::Method::DELETE, &format!("/api/sessions/{id}"))
        .send()
        .await
        .unwrap();
    assert!(!saved.path().join("default").join(&id).exists());
}

/// A provider that is off takes the models on it from the choice, not the
/// sessions on other models.
#[tokio::test]
async fn a_role_on_a_provider_that_is_off_does_not_stop_sessions() {
    let config = "[agent]\nmodel = 'main'\n[agent.roles]\nreview = 'gone'\n[providers.on]\nbase_url = 'http://127.0.0.1:9/v1'\n[providers.off]\nbase_url = 'http://127.0.0.1:9/v1'\nenabled = false\n[models.main]\nprovider = 'on'\n[models.gone]\nprovider = 'off'\n";
    let server = Server::start_configured(config, None, |_| {}).await;
    let options: Value = server
        .request(reqwest::Method::GET, "/api/options")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let enabled = |name: &str| {
        let presets = options["presets"].as_array().unwrap();
        let preset = presets.iter().find(|preset| preset["name"] == name);
        preset.unwrap()["enabled"].clone()
    };
    assert_eq!(enabled("main"), true);
    assert_eq!(enabled("gone"), false);

    let folder = tempfile::tempdir().unwrap();
    let created = |preset: &str| {
        server.post(
            "/api/sessions",
            json!({"workspace": folder.path(), "preset": preset}),
        )
    };
    let main = created("default").await;
    assert!(main.status().is_success(), "{}", main.text().await.unwrap());
    assert!(created("gone").await.status().is_client_error());
}

/// Settings whose `default` preset uses `default_api` and whose `other`
/// preset uses `other_api`, when there is one.
fn two_endpoints(default_api: &str, other_api: Option<&str>) -> String {
    let mut config = format!(
        "[agent]\nprovider = 'first'\n[providers.first]\nbase_url = '{default_api}'\nmodel = 'first-model'\nstream = false\nmax_retries = 0\n"
    );
    if let Some(other_api) = other_api {
        config.push_str(&format!(
            "[providers.second]\nbase_url = '{other_api}'\nmodel = 'second-model'\nstream = false\nmax_retries = 0\n[presets.other]\nprovider = 'second'\n"
        ));
    }
    config
}

/// A saved session with one turn, made on a server with `config` in
/// `preset`, working in a folder under `saved`; the server is stopped
/// before this returns.
async fn saved_session(config: &str, saved: &std::path::Path, preset: Option<&str>) -> String {
    let server = Server::start_configured(config, Some(saved), |_| {}).await;
    let mut body = json!({"workspace": saved});
    if let Some(preset) = preset {
        body["preset"] = json!(preset);
    }
    let created = server.post("/api/sessions", body).await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let id = created.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    server
        .post(
            &format!("/api/sessions/{id}/messages"),
            json!({"text": "hello"}),
        )
        .await;
    server.wait_for(&id, "turn_finished", 1).await;
    close_sessions(&server.state).await;
    id
}

/// The session `id` is open on `server` with `preset`, and goes on with
/// its conversation.
async fn continues(server: &Server, id: &str, preset: &str, endpoint: &str) {
    let session = server
        .state
        .session(id)
        .unwrap_or_else(|| panic!("session {id} was not restored"));
    let status = serde_json::to_value(session.status()).unwrap();
    assert_eq!(status["preset"], preset);
    assert_eq!(status["endpoint"], endpoint);
    server
        .post(
            &format!("/api/sessions/{id}/messages"),
            json!({"text": "again"}),
        )
        .await;
    let events = server.wait_for(id, "turn_finished", 1).await;
    let finished = events.last().unwrap();
    assert_eq!(finished["error"], Value::Null, "{finished}");
    assert_eq!(finished["usage"]["responses"], 2);
}

/// A session switched to a preset on another endpoint is open again after
/// a restart.
#[tokio::test]
async fn a_session_switched_to_another_endpoint_survives_a_restart() {
    let (first, second) = (
        fake_api(Arc::new(Notify::new())).await,
        fake_api(Arc::new(Notify::new())).await,
    );
    let config = two_endpoints(&first, Some(&second));
    let saved = tempfile::tempdir().unwrap();
    let id = saved_session(&config, saved.path(), None).await;
    {
        let server = Server::start_configured(&config, Some(saved.path()), |_| {}).await;
        let switched = server
            .post(
                &format!("/api/sessions/{id}/preset"),
                json!({"preset": "other"}),
            )
            .await;
        assert_eq!(switched.status(), StatusCode::OK);
        close_sessions(&server.state).await;
    }
    let server = Server::start_configured(&config, Some(saved.path()), |_| {}).await;
    continues(&server, &id, "other", &second).await;
}

/// When the settings move a session's preset to another endpoint, the
/// session follows it there after the restart instead of disappearing.
#[tokio::test]
async fn a_session_follows_its_preset_to_another_endpoint() {
    let (first, second, third) = (
        fake_api(Arc::new(Notify::new())).await,
        fake_api(Arc::new(Notify::new())).await,
        fake_api(Arc::new(Notify::new())).await,
    );
    let saved = tempfile::tempdir().unwrap();
    let other = saved_session(
        &two_endpoints(&first, Some(&second)),
        saved.path(),
        Some("other"),
    )
    .await;
    let default = saved_session(&two_endpoints(&first, Some(&second)), saved.path(), None).await;

    // `other` moves to the third endpoint, `default` to the second.
    let server = Server::start_configured(
        &two_endpoints(&second, Some(&third)),
        Some(saved.path()),
        |_| {},
    )
    .await;
    continues(&server, &other, "other", &third).await;
    continues(&server, &default, "default", &second).await;
}

/// A session whose preset was removed from the settings continues with
/// `default`, and keeps that.
#[tokio::test]
async fn a_session_whose_preset_was_removed_continues_with_the_default() {
    let (first, second) = (
        fake_api(Arc::new(Notify::new())).await,
        fake_api(Arc::new(Notify::new())).await,
    );
    let saved = tempfile::tempdir().unwrap();
    let id = saved_session(
        &two_endpoints(&first, Some(&second)),
        saved.path(),
        Some("other"),
    )
    .await;
    let config = two_endpoints(&first, None);
    {
        let server = Server::start_configured(&config, Some(saved.path()), |_| {}).await;
        continues(&server, &id, "default", &first).await;
        close_sessions(&server.state).await;
    }
    let server = Server::start_configured(&config, Some(saved.path()), |_| {}).await;
    assert!(server.state.session(&id).is_some());
}

/// The page reads the feed and rates its items; without a feed, the list
/// says so.
#[tokio::test]
async fn the_page_reads_and_rates_the_feed() {
    let api = fake_api(Arc::new(Notify::new())).await;
    let server = Server::start(&api).await;
    let feed: Value = server
        .request(reqwest::Method::GET, "/api/feed")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(feed, json!({"enabled": false, "items": []}));

    let dir = tempfile::tempdir().unwrap();
    crate::infrastructure::feed::Feed::new(dir.path())
        .post(
            "default",
            crate::domain::feed::FeedKind::Idea,
            "Morning walk",
            "",
            None,
            Some("Plan a walk"),
        )
        .unwrap();
    let server = Server::start_with(&api, None, |harness| {
        harness.feed = Some(Arc::new(crate::infrastructure::feed::Feed::new(dir.path())));
    })
    .await;
    let feed: Value = server
        .request(reqwest::Method::GET, "/api/feed")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(feed["items"][0]["action"], "Plan a walk");
    let rated = server
        .post("/api/feed/f1", json!({"rating": 1, "done": true}))
        .await;
    assert_eq!(rated.status(), StatusCode::OK);
    let item: Value = rated.json().await.unwrap();
    assert_eq!(
        (item["rating"].clone(), item["done"].clone()),
        (json!(1), json!(true))
    );
    let missing = server.post("/api/feed/f9", json!({"rating": 1})).await;
    assert_eq!(missing.status(), StatusCode::BAD_REQUEST);
}

/// A space is served isolated: no origin, nothing to connect to, with its
/// data given to its scripts.
#[tokio::test]
async fn spaces_are_served_isolated_with_their_data() {
    let api = fake_api(Arc::new(Notify::new())).await;
    let dir = tempfile::tempdir().unwrap();
    let spaces = crate::infrastructure::spaces::Spaces::new(dir.path());
    spaces
        .save(
            "default",
            "habits",
            "習慣",
            "<html><head></head><body><script>document.body.textContent = ANO_SPACE.data.days</script></body></html>",
            Some(&json!({"days": 3})),
        )
        .unwrap();
    let server = Server::start_with(&api, None, |harness| {
        harness.spaces = Some(Arc::new(crate::infrastructure::spaces::Spaces::new(
            dir.path(),
        )));
    })
    .await;
    let listed: Value = server
        .request(reqwest::Method::GET, "/api/spaces")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed["spaces"][0]["name"], "habits");

    // The page frames the content; its own policy keeps the frame on this
    // server, so the content cannot navigate it elsewhere with the data in
    // the URL.
    let page = server
        .request(reqwest::Method::GET, "/spaces/habits")
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let policy = page.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .to_string();
    assert!(policy.starts_with("default-src 'self'"), "{policy}");
    let html = page.text().await.unwrap();
    assert!(
        html.contains(r#"<iframe sandbox="allow-scripts allow-forms allow-modals" referrerpolicy="no-referrer" title="習慣" src="/spaces/habits/frame">"#),
        "{html}"
    );

    let frame = server
        .request(reqwest::Method::GET, "/spaces/habits/frame")
        .send()
        .await
        .unwrap();
    assert_eq!(frame.status(), StatusCode::OK);
    let policy = frame.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .to_string();
    // Its scripts run with no origin and may not connect anywhere, so they
    // cannot reach /api with the page's cookie.
    assert!(policy.starts_with("sandbox allow-scripts"), "{policy}");
    assert!(
        !policy.contains("allow-same-origin") && !policy.contains("allow-popups"),
        "{policy}"
    );
    assert!(
        policy.contains("connect-src 'none'") && policy.ends_with("frame-ancestors 'self'"),
        "{policy}"
    );
    let html = frame.text().await.unwrap();
    assert!(
        html.contains(r#"window.ANO_SPACE = {"name":"habits","title":"習慣","data":{"days":3}};"#),
        "{html}"
    );

    for missing in ["/spaces/none", "/spaces/..%2Fx", "/spaces/none/frame"] {
        let response = server
            .request(reqwest::Method::GET, missing)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{missing}");
    }
}

/// The page lists, makes, changes, and removes the characters. A change
/// keeps what it leaves out, the voice included, and a disabled character
/// says so.
#[tokio::test]
async fn characters_are_made_changed_and_removed() {
    let api = fake_api(Arc::new(Notify::new())).await;
    let disabled = Server::start(&api).await;
    let read: Value = disabled
        .request(reqwest::Method::GET, "/api/characters")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(read, json!({"enabled": false, "characters": []}));
    let refused = disabled
        .post("/api/characters", json!({"name": "Mira"}))
        .await;
    assert_eq!(refused.status(), StatusCode::NOT_FOUND);

    let characters = tempfile::tempdir().unwrap();
    let server = Server::start_with(&api, None, |harness| {
        harness.character = Some(Arc::new(
            crate::infrastructure::character::CharacterStore::new(characters.path()),
        ));
    })
    .await;
    let put = |id: &str, body: Value| {
        server
            .request(reqwest::Method::PUT, &format!("/api/characters/{id}"))
            .json(&body)
            .send()
    };
    let list = || async {
        server
            .request(reqwest::Method::GET, "/api/characters")
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["characters"]
            .clone()
    };
    assert_eq!(list().await, json!([]));
    // A character needs a name.
    assert_eq!(
        server
            .post("/api/characters", json!({"voice": "mira"}))
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    let first = server
        .post(
            "/api/characters",
            json!({"name": "Mira", "soul": "Calm.", "voice": "mira"}),
        )
        .await;
    assert_eq!(first.status(), StatusCode::CREATED);
    assert_eq!(first.json::<Value>().await.unwrap()["id"], "main");
    // The browser's page sends no voice: the app's stays.
    put("main", json!({"name": "Luna", "tagline": "A partner."}))
        .await
        .unwrap();
    assert_eq!(
        list().await,
        json!([{"id": "main", "name": "Luna", "tagline": "A partner.", "soul": "Calm.", "voice": "mira", "model": ""}])
    );
    put("main", json!({"voice": ""})).await.unwrap();
    assert_eq!(list().await[0]["voice"], "");
    assert_eq!(
        put("main", json!({"model": "missing"}))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    for invalid in [json!({"name": " "}), json!({"color": "red"})] {
        let status = put("main", invalid.clone()).await.unwrap().status();
        assert!(status.is_client_error(), "{invalid}: {status}");
    }

    let second: Value = server
        .post("/api/characters", json!({"name": "Sol", "model": "quick"}))
        .await
        .json()
        .await
        .unwrap();
    let second = second["id"].as_str().unwrap().to_string();
    assert_ne!(second, "main");
    assert_eq!(list().await[1]["name"], "Sol");
    assert_eq!(
        put("c-missing", json!({"name": "X"}))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );

    // A new session left to the default talks through its character's
    // model, and says which character it talks as.
    let folder = tempfile::tempdir().unwrap();
    let new_session = |body: Value| server.post("/api/sessions", body);
    let session: Value = new_session(json!({"workspace": folder.path()}))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        (session["character"].as_str(), session["preset"].as_str()),
        (Some("main"), Some("default"))
    );
    let session: Value = new_session(json!({"workspace": folder.path(), "character": second}))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(session["character"], second.as_str());
    assert_eq!(session["preset"], "quick");
    assert!(session["model"].as_str().unwrap().contains("quick-model"));
    let missing = new_session(json!({"workspace": folder.path(), "character": "c-missing"})).await;
    assert!(missing.status().is_client_error());

    let removed = server
        .request(
            reqwest::Method::DELETE,
            &format!("/api/characters/{second}"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(removed.status(), StatusCode::NO_CONTENT);
    let first_stays = server
        .request(reqwest::Method::DELETE, "/api/characters/main")
        .send()
        .await
        .unwrap();
    assert_eq!(first_stays.status(), StatusCode::BAD_REQUEST);
    assert_eq!(list().await.as_array().unwrap().len(), 1);
}

/// Every file under `root`.
fn walk(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(root).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

/// A session saved as one character talks as it again when it opens, and as
/// the first one when that character was removed. A session saved before
/// there were several characters has none, and its file does not change.
#[tokio::test]
async fn a_saved_session_keeps_its_character() {
    let api = fake_api(Arc::new(Notify::new())).await;
    let saved = tempfile::tempdir().unwrap();
    let characters = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let store = crate::infrastructure::character::CharacterStore::new(characters.path());
    let named = |name: &str| crate::domain::character::CharacterUpdate {
        name: Some(name.into()),
        ..Default::default()
    };
    store.create("default", &named("Mira")).unwrap();
    let (second, _) = store.create("default", &named("Sol")).unwrap();
    let start = || {
        Server::start_with(&api, Some(saved.path()), |harness| {
            harness.character = Some(Arc::new(
                crate::infrastructure::character::CharacterStore::new(characters.path()),
            ));
        })
    };
    let (plain, chosen) = {
        let server = start().await;
        let plain: Value = server
            .post("/api/sessions", json!({"workspace": folder.path()}))
            .await
            .json()
            .await
            .unwrap();
        let chosen: Value = server
            .post(
                "/api/sessions",
                json!({"workspace": folder.path(), "character": second}),
            )
            .await
            .json()
            .await
            .unwrap();
        let id = chosen["id"].as_str().unwrap();
        server
            .post(
                &format!("/api/sessions/{id}/messages"),
                json!({"text": "hi"}),
            )
            .await;
        server.wait_for(id, "turn_finished", 1).await;
        close_sessions(&server.state).await;
        (
            plain["id"].as_str().unwrap().to_string(),
            chosen["id"].as_str().unwrap().to_string(),
        )
    };
    let files: Vec<String> = walk(saved.path())
        .into_iter()
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .map(|path| std::fs::read_to_string(path).unwrap())
        .collect();
    assert!(files
        .iter()
        .all(|text| !text.contains("\"character\": null")));
    // The request and the conversation say which character it is with.
    assert_eq!(
        files.iter().filter(|text| text.contains(&second)).count(),
        2,
        "{files:?}"
    );

    let status = |server: &Server, id: &str| {
        let request = server.request(reqwest::Method::GET, &format!("/api/sessions/{id}"));
        async move { request.send().await.unwrap().json::<Value>().await.unwrap() }
    };
    {
        let server = start().await;
        assert_eq!(status(&server, &plain).await["character"], "main");
        assert_eq!(status(&server, &chosen).await["character"], second.as_str());
        close_sessions(&server.state).await;
    }
    // With the character turned off, the session is not moved for good.
    {
        let server = Server::start_with(&api, Some(saved.path()), |_| {}).await;
        assert_eq!(status(&server, &chosen).await["character"], second.as_str());
        close_sessions(&server.state).await;
    }
    {
        let server = start().await;
        assert_eq!(status(&server, &chosen).await["character"], second.as_str());
        close_sessions(&server.state).await;
    }
    store.delete("default", &second).unwrap();
    let server = start().await;
    assert_eq!(status(&server, &chosen).await["character"], "main");
    server
        .post(
            &format!("/api/sessions/{chosen}/messages"),
            json!({"text": "again"}),
        )
        .await;
    server.wait_for(&chosen, "turn_finished", 1).await;
    close_sessions(&server.state).await;
    let files: Vec<String> = walk(saved.path())
        .into_iter()
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .map(|path| std::fs::read_to_string(path).unwrap())
        .collect();
    assert!(
        files.iter().all(|text| !text.contains(&second)),
        "{files:?}"
    );
}

/// Each character talks with its own soul and remembers its own facts: a
/// session as one character is told nothing the other remembers, and the
/// home page shows what each remembers.
#[tokio::test]
async fn each_character_talks_with_its_own_memory() {
    let told = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let app = Router::new().route(
        "/v1/responses",
        post({
            let told = Arc::clone(&told);
            move |Json(payload): Json<Value>| {
                let told = Arc::clone(&told);
                async move {
                    told.lock().unwrap().push(
                        payload["instructions"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string(),
                    );
                    Json(json!({"id": "response", "status": "completed", "output": [
                        {"type": "message", "content": [{"type": "output_text", "text": "ok"}]}
                    ]}))
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let characters = tempfile::tempdir().unwrap();
    let memory = tempfile::tempdir().unwrap();
    let store = crate::infrastructure::character::CharacterStore::new(characters.path());
    let book = crate::infrastructure::user_memory::MemoryBook::new(memory.path());
    let named = |name: &str, soul: &str| crate::domain::character::CharacterUpdate {
        name: Some(name.into()),
        soul: Some(soul.into()),
        ..Default::default()
    };
    store
        .create("default", &named("Mira", "Speaks briskly."))
        .unwrap();
    let (sol, _) = store
        .create("default", &named("Sol", "Speaks gently."))
        .unwrap();
    book.save("default", "Plays the cello with Mira.").unwrap();
    book.save(
        crate::infrastructure::user_memory::Owner::new("default", &sol),
        "Walks by the harbor with Sol.",
    )
    .unwrap();
    let server = Server::start_with(&api, None, |harness| {
        harness.character = Some(Arc::new(
            crate::infrastructure::character::CharacterStore::new(characters.path()),
        ));
        harness.memory = Some(Arc::new(
            crate::infrastructure::user_memory::MemoryBook::new(memory.path()),
        ));
    })
    .await;
    let folder = tempfile::tempdir().unwrap();
    let mut instructions = Vec::new();
    for character in [None, Some(sol.as_str())] {
        let mut body = json!({"workspace": folder.path()});
        if let Some(character) = character {
            body["character"] = json!(character);
        }
        let session: Value = server
            .post("/api/sessions", body)
            .await
            .json()
            .await
            .unwrap();
        let id = session["id"].as_str().unwrap();
        server
            .post(
                &format!("/api/sessions/{id}/messages"),
                json!({"text": "hi"}),
            )
            .await;
        server.wait_for(id, "turn_finished", 1).await;
        instructions.push(told.lock().unwrap().last().cloned().unwrap());
    }
    let [mira, sol_told] = &instructions[..] else {
        panic!("{instructions:?}");
    };
    for (told, own, other) in [
        (
            mira,
            ["Mira", "briskly", "cello"],
            ["Sol", "gently", "harbor"],
        ),
        (
            sol_told,
            ["Sol", "gently", "harbor"],
            ["Mira", "briskly", "cello"],
        ),
    ] {
        for word in own {
            assert!(told.contains(word), "{word} missing: {told}");
        }
        for word in other {
            assert!(!told.contains(word), "{word} leaked: {told}");
        }
    }

    let home: Value = server
        .request(reqwest::Method::GET, "/api/home")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(home["memory"], json!(["Plays the cello with Mira."]));
    assert_eq!(
        home["character_memory"],
        json!([
            {"id": "main", "name": "Mira", "facts": ["Plays the cello with Mira."]},
            {"id": sol, "name": "Sol", "facts": ["Walks by the harbor with Sol."]},
        ])
    );
}

/// The home page gets each enabled feature's part, and `null` for the
/// others.
#[tokio::test]
async fn the_home_page_gets_what_is_enabled() {
    let api = fake_api(Arc::new(Notify::new())).await;
    let memory = tempfile::tempdir().unwrap();
    let feed = tempfile::tempdir().unwrap();
    crate::infrastructure::user_memory::MemoryBook::new(memory.path())
        .save("default", "Likes green tea.")
        .unwrap();
    let server = Server::start_with(&api, None, |harness| {
        harness.memory = Some(Arc::new(
            crate::infrastructure::user_memory::MemoryBook::new(memory.path()),
        ));
        harness.feed = Some(Arc::new(crate::infrastructure::feed::Feed::new(
            feed.path(),
        )));
    })
    .await;
    let home: Value = server
        .request(reqwest::Method::GET, "/api/home")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(home["memory"], json!(["Likes green tea."]));
    assert_eq!(home["feed"], json!([]));
    for disabled in ["character", "objectives", "routines", "spaces"] {
        assert!(home[disabled].is_null(), "{disabled}: {home}");
    }
}

/// The settings page reads the config file, saves what it changes, refuses
/// a save over a change made elsewhere, and restarts only with a config the
/// server can start with.
#[tokio::test]
async fn settings_are_read_saved_and_put_into_effect_by_a_restart() {
    let server = Server::start("http://127.0.0.1:9/v1").await;
    let read = server
        .request(reqwest::Method::GET, "/api/settings")
        .send()
        .await
        .unwrap();
    assert_eq!(read.status(), StatusCode::OK);
    let read: Value = read.json().await.unwrap();
    assert_eq!(read["exists"], false);
    assert!(read["schema"]
        .as_array()
        .unwrap()
        .iter()
        .any(|field| field["key"] == "memory" && field["kind"] == "table"));
    assert_eq!(read["defaults"]["memory"]["enabled"], true);

    let save = |revision: Value, values: Value| {
        server
            .request(reqwest::Method::PUT, "/api/settings")
            .json(&json!({"revision": revision, "values": values}))
            .send()
    };
    let saved = save(
        read["revision"].clone(),
        json!({"memory": {"enabled": false}}),
    )
    .await
    .unwrap();
    assert_eq!(saved.status(), StatusCode::OK);
    let saved: Value = saved.json().await.unwrap();
    assert_eq!(saved["exists"], true);
    assert_eq!(saved["values"]["memory"]["enabled"], false);
    assert!(
        !AppConfig::load(&server.state.config_path)
            .unwrap()
            .memory
            .enabled
    );

    let stale = save(read["revision"].clone(), json!({})).await.unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let invalid = save(
        saved["revision"].clone(),
        json!({"agent": {"roles": {"review": "missing"}}}),
    )
    .await
    .unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);

    // Another site cannot save.
    let forged = server
        .http
        .put(format!("{}/api/settings", server.url))
        .header("origin", "https://attacker.example")
        .json(&json!({"revision": saved["revision"], "values": {}}))
        .send()
        .await
        .unwrap();
    assert_eq!(forged.status(), StatusCode::FORBIDDEN);

    let restart = server.post("/api/restart", json!({})).await;
    assert_eq!(restart.status(), StatusCode::ACCEPTED);
    assert!(server
        .state
        .restarting
        .load(std::sync::atomic::Ordering::SeqCst));
}

/// The workspace, sessions, and config of an app whose data directory is
/// `container`.
fn embedded_options(container: &std::path::Path) -> super::EmbeddedOptions {
    let workspace = container.join("Documents/workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    super::EmbeddedOptions {
        workspace,
        user: "default".into(),
        sessions_dir: container.join("Library/web-sessions"),
        config_path: container.join("Library/config.toml"),
        container: container.to_path_buf(),
    }
}

async fn embedded(api_url: &str, container: &std::path::Path) -> super::EmbeddedWeb {
    let config = AppConfig::parse(&format!(
        "[agent]\nprovider = 'fake'\n[providers.fake]\nbase_url = '{api_url}'\nmodel = 'fake-model'\nstream = false\nmax_retries = 0\n[character]\nenabled = false\n[memory]\nenabled = false\n[objectives]\nenabled = false\n[routines]\nenabled = false\n[feed]\nenabled = false\n[spaces]\nenabled = false\n[agenda]\nenabled = false\n[events]\nenabled = false\n[history]\nenabled = true\nmode = 'server'\nbase_url = 'http://127.0.0.1:9'\ndata_dir = '{}'\n[skills]\nenabled = false",
        // Kept, and not sent: no chronotope listens there.
        container.join("Library/history").display()
    ))
    .unwrap();
    super::EmbeddedWeb::start(
        config,
        Arc::new(McpPool::new(Vec::new())),
        ToolRegistry::new(),
        embedded_options(container),
    )
    .await
    .unwrap()
}

async fn ask(web: &super::EmbeddedWeb, method: &str, path: &str, body: Value) -> (u16, Value) {
    let request = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let response = web.request(request).await;
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Send `text` to the session at `path`, and wait for its turn to end.
async fn say(web: &super::EmbeddedWeb, path: &str, text: &str) {
    let (status, _) = ask(
        web,
        "POST",
        &format!("{path}/messages"),
        json!({"text": text}),
    )
    .await;
    assert_eq!(status, 202);
    tokio::time::timeout(Duration::from_secs(5), async {
        while ask(web, "GET", path, Value::Null).await.1["running"] == true {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn an_app_asks_without_a_socket_and_its_sessions_follow_its_data_directory() {
    let api = fake_api(Arc::default()).await;
    let root = tempfile::tempdir().unwrap();
    let before = root.path().join("before");
    let web = embedded(&api, &before).await;
    let (status, session) = ask(&web, "POST", "/api/sessions", json!({})).await;
    assert_eq!(status, 201, "{session}");
    let id = session["id"].as_str().unwrap().to_string();
    let path = format!("/api/sessions/{id}");
    say(&web, &path, "hello").await;
    web.close().await;
    drop(web);

    // The system moves the app's data when the app is updated.
    let after = root.path().join("after");
    std::fs::rename(&before, &after).unwrap();
    let web = embedded(&api, &after).await;
    let (status, session) = ask(&web, "GET", &path, Value::Null).await;
    assert_eq!(status, 200, "{session}");
    assert_eq!(session["title"], "hello");
    let workspace = std::fs::canonicalize(after.join("Documents/workspace")).unwrap();
    assert_eq!(session["workspace"], json!(workspace));
    // The history kept of it follows too, so the conversation goes on.
    say(&web, &path, "again").await;
    let timeline = after.join(format!("Library/web-sessions/default/{id}/timeline.jsonl"));
    let texts = std::fs::read_to_string(timeline).unwrap();
    assert_eq!(texts.matches("**done**").count(), 2, "{texts}");
    web.close().await;
}

#[tokio::test]
async fn a_reply_that_is_read_aloud_is_asked_for_as_speech_for_that_turn_only() {
    let api = fake_api(Arc::default()).await;
    let server = Server::start(&api).await;
    let folder = tempfile::tempdir().unwrap();
    let created = server
        .post("/api/sessions", json!({"workspace": folder.path()}))
        .await;
    let session: Value = created.json().await.unwrap();
    let id = session["id"].as_str().unwrap().to_string();
    let path = format!("/api/sessions/{id}/messages");
    let replies = |events: &[Value]| -> Vec<String> {
        events
            .iter()
            .filter(|event| event["type"] == "message")
            .map(|event| event["text"].as_str().unwrap_or_default().to_string())
            .collect()
    };

    let sent = server
        .post(&path, json!({"text": "hello", "spoken": true}))
        .await;
    assert_eq!(sent.status(), StatusCode::ACCEPTED);
    let events = server.wait_for(&id, "turn_finished", 1).await;
    assert_eq!(replies(&events), ["spoken"]);
    // The next turn, not read aloud, gets the usual instructions.
    server.post(&path, json!({"text": "hello"})).await;
    let events = server.wait_for(&id, "turn_finished", 2).await;
    assert_eq!(replies(&events).last().unwrap(), "**done**");
}

#[tokio::test]
async fn the_models_of_the_provider_are_listed() {
    let app = Router::new().route(
        "/v1/models",
        axum::routing::get(|| async { Json(json!({"data": [{"id": "b"}, {"id": "a"}]})) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let server = Server::start(&url).await;
    let response = server
        .request(reqwest::Method::GET, "/api/models")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({"models": ["a", "b"], "provider": "fake"})
    );
    // Another provider by name, and one that is not there.
    let named = server
        .request(reqwest::Method::GET, "/api/models?provider=fake")
        .send()
        .await
        .unwrap();
    assert_eq!(named.json::<Value>().await.unwrap()["provider"], "fake");
    let missing = server
        .request(reqwest::Method::GET, "/api/models?provider=nowhere")
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn a_provider_that_lists_no_models_offers_its_own() {
    // An endpoint without /models.
    let app = Router::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let config = format!(
        "[providers.sub]\nbase_url = '{url}'\nmodels = ['gpt-b', 'gpt-a']\nenabled = false\n[providers.bare]\nbase_url = '{url}'"
    );
    let server = Server::start_configured(&config, None, |_| {}).await;
    let listed = |provider: &'static str| {
        server
            .request(
                reqwest::Method::GET,
                &format!("/api/models?provider={provider}"),
            )
            .send()
    };
    let sub = listed("sub").await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(sub["models"], json!(["gpt-a", "gpt-b"]));
    let bare = listed("bare").await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(bare["models"], Value::Null);
}

/// An MCP server that requires OAuth, with its authorization server: it
/// registers any client, authorizes at once, and offers one tool to the
/// token it issues, or when `broken`, fails to list it.
async fn fake_oauth_mcp(broken: bool) -> String {
    use axum::{
        extract::{Form, Query},
        http::HeaderMap,
        response::{IntoResponse, Redirect},
        routing::get,
    };
    use std::collections::HashMap;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get({
                let base = base.clone();
                move || async move {
                    Json(json!({"resource": format!("{base}/mcp"), "authorization_servers": [base]}))
                }
            }),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get({
                let base = base.clone();
                move || async move {
                    Json(json!({
                        "issuer": base,
                        "authorization_endpoint": format!("{base}/authorize"),
                        "token_endpoint": format!("{base}/token"),
                        "registration_endpoint": format!("{base}/register"),
                        "response_types_supported": ["code"],
                        "grant_types_supported": ["authorization_code", "refresh_token"],
                        "code_challenge_methods_supported": ["S256"],
                        "token_endpoint_auth_methods_supported": ["none"],
                    }))
                }
            }),
        )
        .route(
            "/register",
            post(|Json(mut client): Json<Value>| async move {
                client["client_id"] = json!("fake-client");
                (StatusCode::CREATED, Json(client))
            }),
        )
        .route(
            "/authorize",
            get(|Query(query): Query<HashMap<String, String>>| async move {
                Redirect::to(&format!(
                    "{}?code=fake-code&state={}",
                    query["redirect_uri"], query["state"]
                ))
            }),
        )
        .route(
            "/token",
            post(|Form(form): Form<HashMap<String, String>>| async move {
                assert_eq!(form["code"], "fake-code");
                Json(json!({"access_token": "fake-token", "token_type": "Bearer", "expires_in": 3600}))
            }),
        )
        .route(
            "/mcp",
            post(move |headers: HeaderMap, Json(message): Json<Value>| async move {
                if headers.get("authorization").and_then(|value| value.to_str().ok())
                    != Some("Bearer fake-token")
                {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                let result = match message["method"].as_str() {
                    Some("initialize") => json!({
                        "protocolVersion": message["params"]["protocolVersion"],
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "fake", "version": "1"},
                    }),
                    Some("tools/list") if broken => {
                        return StatusCode::INTERNAL_SERVER_ERROR.into_response()
                    }
                    Some("tools/list") => json!({
                        "tools": [{"name": "look", "inputSchema": {"type": "object"}}],
                    }),
                    _ => return StatusCode::ACCEPTED.into_response(),
                };
                Json(json!({"jsonrpc": "2.0", "id": message["id"], "result": result}))
                    .into_response()
            })
            .get(|| async { StatusCode::METHOD_NOT_ALLOWED })
            .delete(|| async { StatusCode::OK }),
        );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

fn oauth_server_config(api_url: &str, mcp: &str) -> String {
    format!(
        "[agent]\nprovider = 'fake'\n[providers.fake]\nbase_url = '{api_url}'\nmodel = 'fake-model'\nstream = false\nmax_retries = 0\n[[mcp_servers]]\nlabel = 'docs'\ntransport = 'streamable_http'\nurl = '{mcp}/mcp'\noauth = true\n[[mcp_servers]]\nlabel = 'plain'\ntransport = 'streamable_http'\nurl = '{mcp}/mcp'"
    )
}

#[tokio::test]
async fn the_settings_page_logs_in_to_an_oauth_mcp_server() {
    let api = fake_api(Arc::default()).await;
    let mcp = fake_oauth_mcp(false).await;
    let server = Server::start_configured(&oauth_server_config(&api, &mcp), None, |_| {}).await;

    let started = server
        .post("/api/mcp/login", json!({"label": "docs"}))
        .await;
    assert_eq!(started.status(), 200);
    let url = started.json::<Value>().await.unwrap()["url"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(url.starts_with(&format!("{mcp}/authorize?")), "{url}");

    let waiting = tokio::spawn({
        let request = server.request(reqwest::Method::POST, "/api/mcp/login/wait");
        async move { request.send().await.unwrap() }
    });
    // The browser: the authorization server sends it back to ano.
    let page = reqwest::get(&url).await.unwrap().text().await.unwrap();
    assert!(page.contains("Authorization finished"), "{page}");

    let finished = tokio::time::timeout(Duration::from_secs(10), waiting)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(finished.status(), 200);
    assert_eq!(
        finished.json::<Value>().await.unwrap(),
        json!({"label": "docs", "tools": 1, "restart": false})
    );
    assert!(server.state.mcp_login.lock().await.is_none());
}

/// A server that was off when ano started is used only after a restart.
#[tokio::test]
async fn logging_in_to_a_server_that_was_off_asks_for_a_restart() {
    let api = fake_api(Arc::default()).await;
    let mcp = fake_oauth_mcp(false).await;
    let on = oauth_server_config(&api, &mcp);
    let off = on.replace("label = 'docs'\n", "label = 'docs'\nenabled = false\n");
    let server = Server::start_configured(&off, None, |_| {}).await;
    let path = &server.state.config_path;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, on).unwrap();

    let started = server
        .post("/api/mcp/login", json!({"label": "docs"}))
        .await;
    assert_eq!(started.status(), 200);
    let started = started.json::<Value>().await.unwrap();
    let waiting = tokio::spawn({
        let request = server.request(reqwest::Method::POST, "/api/mcp/login/wait");
        async move { request.send().await.unwrap() }
    });
    reqwest::get(started["url"].as_str().unwrap())
        .await
        .unwrap();
    let finished = tokio::time::timeout(Duration::from_secs(10), waiting)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        finished.json::<Value>().await.unwrap(),
        json!({"label": "docs", "tools": 1, "restart": true})
    );
}

/// The settings page lists the tools of an MCP server and saves which of
/// them are on, with the other settings.
#[tokio::test]
async fn the_settings_page_chooses_the_tools_of_an_mcp_server() {
    let script = r#"while read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fake","version":"1"}}}\n' "$id" ;;
    *'"tools/list"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"read","description":"Read a file","inputSchema":{"type":"object"}},{"name":"write","inputSchema":{"type":"object"}}]}}\n' "$id" ;;
  esac
done"#;
    let server = Server::start("http://127.0.0.1:9/v1").await;
    let path = &server.state.config_path;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path,
        format!(
            "[[mcp_servers]]\nlabel = 'files'\ntransport = 'stdio'\ncommand = 'sh'\nargs = ['-c', '''{script}''']\ndisabled_tools = ['gone'] # old\n\n[users.default]\ndisabled_tools = ['files:write']\n"
        ),
    )
    .unwrap();
    let list = || async {
        let response = server
            .post("/api/mcp/tools", json!({"label": "files"}))
            .await;
        assert_eq!(response.status(), 200);
        response.json::<Value>().await.unwrap()
    };
    let known = || async {
        let settings = server.request(reqwest::Method::GET, "/api/settings");
        let settings = settings.send().await.unwrap();
        settings.json::<Value>().await.unwrap()["mcp_tools"].clone()
    };
    // Reading the settings starts no server.
    assert_eq!(known().await, json!([]));
    // The config saved after the server started is the one that counts.
    assert_eq!(
        list().await,
        json!({
            "label": "files",
            "tools": [
                {"name": "read", "description": "Read a file", "enabled": true, "available": true, "allowed": true},
                {"name": "write", "description": null, "enabled": true, "available": true, "allowed": false},
            ],
            "unknown": ["gone"],
        })
    );
    assert_eq!(known().await, json!([list().await]));
    let missing = server
        .post("/api/mcp/tools", json!({"label": "none"}))
        .await;
    assert_eq!(missing.status(), 404);

    let save = |allowed: Option<Value>, choice: Value| {
        let server = &server;
        async move {
            let read = server
                .request(reqwest::Method::GET, "/api/settings")
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            let mut values = read["values"].clone();
            if let Some(allowed) = allowed {
                values["mcp_servers"][0]["allowed_tools"] = allowed;
            }
            let body =
                json!({"revision": read["revision"], "values": values, "mcp_tools": [choice]});
            server
                .request(reqwest::Method::PUT, "/api/settings")
                .json(&body)
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }
    };
    assert_eq!(
        save(None, json!({"server": 0, "disable": ["read"]})).await,
        200
    );
    let saved = AppConfig::load(path).unwrap();
    assert_eq!(saved.mcp_servers[0].disabled_tools, ["gone", "read"]);
    assert_eq!(saved.mcp_servers[0].allowed_tools, None);
    assert!(std::fs::read_to_string(path).unwrap().contains("# old"));
    assert_eq!(list().await["tools"][0]["enabled"], false);

    // On top of an allowlist changed in the same save. Turning the last one
    // off leaves an empty list, which allows none, not a missing one.
    let choice = json!({"server": 0, "enable": ["read"], "disable": ["write"]});
    assert_eq!(save(Some(json!(["write"])), choice).await, 200);
    let saved = AppConfig::load(path).unwrap();
    assert_eq!(
        saved.mcp_servers[0].allowed_tools,
        Some(vec!["read".into()])
    );
    assert_eq!(
        save(None, json!({"server": 0, "disable": ["read"]})).await,
        200
    );
    let saved = AppConfig::load(path).unwrap();
    assert_eq!(saved.mcp_servers[0].allowed_tools, Some(Vec::new()));

    // The tools of a server turned off can still be listed and chosen.
    let text = std::fs::read_to_string(path).unwrap();
    let off = text.replace("label = 'files'\n", "label = 'files'\nenabled = false\n");
    std::fs::write(path, off).unwrap();
    assert_eq!(list().await["tools"][0]["enabled"], false);
    assert_eq!(
        save(None, json!({"server": 0, "enable": ["read"]})).await,
        200
    );
    let saved = AppConfig::load(path).unwrap();
    assert!(!saved.mcp_servers[0].enabled);
    assert_eq!(
        saved.mcp_servers[0].allowed_tools,
        Some(vec!["read".into()])
    );

    let before = std::fs::read_to_string(path).unwrap();
    assert_eq!(
        save(None, json!({"server": 3, "disable": ["read"]})).await,
        400
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), before);
}

#[tokio::test]
async fn an_mcp_login_can_be_cancelled_and_needs_an_oauth_server() {
    let api = fake_api(Arc::default()).await;
    let mcp = fake_oauth_mcp(false).await;
    let server = Server::start_configured(&oauth_server_config(&api, &mcp), None, |_| {}).await;
    let status = |response: reqwest::Response| response.status().as_u16();

    assert_eq!(
        status(
            server
                .post("/api/mcp/login", json!({"label": "none"}))
                .await
        ),
        404
    );
    assert_eq!(
        status(
            server
                .post("/api/mcp/login", json!({"label": "plain"}))
                .await
        ),
        400
    );
    assert_eq!(
        status(server.post("/api/mcp/login/wait", json!({})).await),
        409
    );

    let started = server
        .post("/api/mcp/login", json!({"label": "docs"}))
        .await;
    assert_eq!(started.status(), 200);
    let waiting = tokio::spawn({
        let request = server.request(reqwest::Method::POST, "/api/mcp/login/wait");
        async move { request.send().await.unwrap() }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !server
            .state
            .mcp_login
            .lock()
            .await
            .as_ref()
            .is_some_and(|login| login.awaited())
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let cancelled = server
        .request(reqwest::Method::DELETE, "/api/mcp/login")
        .send()
        .await
        .unwrap();
    assert_eq!(cancelled.status(), 200);
    let finished = waiting.await.unwrap();
    assert_eq!(finished.status(), 409);
    let error = finished.json::<Value>().await.unwrap();
    assert!(
        error["error"].as_str().unwrap().contains("cancelled"),
        "{error}"
    );
}

#[tokio::test]
async fn an_mcp_login_stands_when_listing_the_tools_fails() {
    let api = fake_api(Arc::default()).await;
    let mcp = fake_oauth_mcp(true).await;
    let server = Server::start_configured(&oauth_server_config(&api, &mcp), None, |_| {}).await;
    let started = server
        .post("/api/mcp/login", json!({"label": "docs"}))
        .await;
    let url = started.json::<Value>().await.unwrap()["url"]
        .as_str()
        .unwrap()
        .to_string();
    let waiting = tokio::spawn({
        let request = server.request(reqwest::Method::POST, "/api/mcp/login/wait");
        async move { request.send().await.unwrap() }
    });
    reqwest::get(&url).await.unwrap();
    let finished = tokio::time::timeout(Duration::from_secs(10), waiting)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(finished.status(), 200);
    let finished = finished.json::<Value>().await.unwrap();
    assert_eq!(finished["tools"], Value::Null);
    assert!(
        finished["check_error"].as_str().unwrap().contains("docs"),
        "{finished}"
    );
}

/// A Responses API that keeps the texts of each request's input in `asked`
/// and answers `answer N`. "boom" fails.
async fn counting_api(asked: Arc<Mutex<Vec<Vec<String>>>>) -> String {
    let app = Router::new().route(
        "/v1/responses",
        post(move |Json(payload): Json<Value>| {
            let asked = Arc::clone(&asked);
            async move {
                let texts: Vec<String> = payload["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .flat_map(|item| item["content"].as_array().cloned().unwrap_or_default())
                    .filter_map(|part| part["text"].as_str().map(str::to_string))
                    .collect();
                let failed = texts.last().is_some_and(|text| text == "boom");
                let count = {
                    let mut asked = asked.lock().unwrap();
                    asked.push(texts);
                    asked.len()
                };
                if failed {
                    return Err(StatusCode::BAD_REQUEST);
                }
                Ok(Json(json!({"id": "response", "status": "completed", "output": [
                    {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": format!("answer {count}")}]}
                ]})))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

/// Say `text` in the session `id` and wait for the turn to end. Returns the
/// turn's id.
async fn say_in(server: &Server, id: &str, text: &str) -> String {
    server
        .post(
            &format!("/api/sessions/{id}/messages"),
            json!({"text": text}),
        )
        .await;
    idle(server, id).await;
    turns_of(server, id).pop().unwrap()
}

/// Wait until no turn runs in the session and it takes changes.
async fn idle(server: &Server, id: &str) {
    let session = server.state.session(id).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while session.log.progress().running || !session.is_between_turns() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the turn did not end");
}

/// What a page that opens the session now shows as said.
fn shown(server: &Server, id: &str) -> Vec<String> {
    let events = events_of(server, id);
    messages_and_replies(&events)
}

fn events_of(server: &Server, id: &str) -> Vec<Value> {
    let session = server.state.session(id).unwrap();
    let (backlog, _) = session.log.subscribe(0);
    backlog
        .iter()
        .map(|event| serde_json::from_str(&event.data).unwrap())
        .collect()
}

fn messages_and_replies(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .filter(|event| event["type"] == "user_message" || event["type"] == "message")
        .map(|event| event["text"].as_str().unwrap().to_string())
        .collect()
}

fn turns_of(server: &Server, id: &str) -> Vec<String> {
    events_of(server, id)
        .iter()
        .filter_map(|event| event["turn"].as_str())
        .map(str::to_string)
        .collect()
}

async fn new_session(server: &Server) -> String {
    let created: Value = server
        .post("/api/sessions", json!({}))
        .await
        .json()
        .await
        .unwrap();
    created["id"].as_str().unwrap().to_string()
}

/// Going back takes what followed out of what the model is sent, not only
/// off the page, and holds after a restart; saying the same again asks for
/// another answer.
#[tokio::test]
async fn a_session_goes_back_and_answers_again() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let api = counting_api(Arc::clone(&asked)).await;
    let folder = tempfile::tempdir().unwrap();
    for saved in [None, Some(folder.path())] {
        asked.lock().unwrap().clear();
        let server = Server::start_saving(&api, saved).await;
        let id = new_session(&server).await;
        let rewind = format!("/api/sessions/{id}/rewind");
        let one = say_in(&server, &id, "one").await;
        let two = say_in(&server, &id, "two").await;
        say_in(&server, &id, "three").await;

        let back = server.post(&rewind, json!({"turn": two})).await;
        assert_eq!(back.status(), StatusCode::OK);
        let back: Value = back.json().await.unwrap();
        assert_eq!(back["text"], "two");
        assert_eq!(shown(&server, &id), ["one", "answer 1"]);
        // It is gone, so there is no going back to it.
        let gone = server.post(&rewind, json!({"turn": two})).await;
        assert_eq!(gone.status(), StatusCode::NOT_FOUND);
        // Nor to answer it again, after which the session goes on.
        let gone = server
            .post(&rewind, json!({"turn": two, "resend": true}))
            .await;
        assert_eq!(gone.status(), StatusCode::NOT_FOUND);

        say_in(&server, &id, "other").await;
        assert_eq!(
            asked.lock().unwrap().last().unwrap(),
            &["one", "answer 1", "other"]
        );

        // The first message again: everything after it goes.
        let again = server
            .post(&rewind, json!({"turn": one, "resend": true}))
            .await;
        assert_eq!(again.status(), StatusCode::ACCEPTED);
        idle(&server, &id).await;
        assert_eq!(asked.lock().unwrap().last().unwrap(), &["one"]);
        assert_eq!(shown(&server, &id), ["one", "answer 5"]);
        assert_eq!(server.state.session(&id).unwrap().title(), "one");

        // A turn that failed can be tried again.
        let failed = say_in(&server, &id, "boom").await;
        let again = server
            .post(&rewind, json!({"turn": failed, "resend": true}))
            .await;
        assert_eq!(again.status(), StatusCode::ACCEPTED);
        idle(&server, &id).await;
        assert_eq!(
            asked.lock().unwrap().last().unwrap(),
            &["one", "answer 5", "boom"]
        );

        let Some(saved) = saved else { continue };
        close_sessions(&server.state).await;
        let server = Server::start_saving(&api, Some(saved)).await;
        assert_eq!(shown(&server, &id), ["one", "answer 5", "boom"]);
        let turns = turns_of(&server, &id);
        assert_eq!(turns.len(), 2);
        let back = server.post(&rewind, json!({"turn": turns[0]})).await;
        assert_eq!(back.status(), StatusCode::OK);
        assert!(shown(&server, &id).is_empty());
        // The next message names the session, as it has none left.
        say_in(&server, &id, "fresh").await;
        assert_eq!(asked.lock().unwrap().last().unwrap(), &["fresh"]);
        assert_eq!(server.state.session(&id).unwrap().title(), "fresh");
    }
}

/// Neither going back nor branching off gets in the way of a running turn.
#[tokio::test]
async fn a_running_session_neither_goes_back_nor_branches_off() {
    let hanging = Arc::new(Notify::new());
    let api = fake_api(Arc::clone(&hanging)).await;
    let server = Server::start(&api).await;
    let id = new_session(&server).await;
    let turn = say_in(&server, &id, "hello").await;
    server
        .post(
            &format!("/api/sessions/{id}/messages"),
            json!({"text": "hang"}),
        )
        .await;
    hanging.notified().await;
    for (path, body) in [
        ("rewind", json!({"turn": turn})),
        ("rewind", json!({"turn": turn, "resend": true})),
        ("fork", json!({"before": turn})),
        ("fork", json!({})),
    ] {
        let refused = server
            .post(&format!("/api/sessions/{id}/{path}"), body)
            .await;
        assert_eq!(refused.status(), StatusCode::CONFLICT, "{path}");
    }
    let missing = server.post("/api/sessions/00000000/fork", json!({})).await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    // The turn still runs, and stops as usual.
    assert!(server.state.session(&id).unwrap().cancel());
    idle(&server, &id).await;
    assert_eq!(shown(&server, &id), ["hello", "**done**", "hang"]);
}

/// A branch goes on from a copy: neither session sees what is said in the
/// other, and deleting the branch, also from the raw history, leaves the
/// original able to go on.
#[tokio::test(flavor = "multi_thread")]
async fn a_branch_goes_on_apart_from_its_original() {
    use crate::infrastructure::chronotope::{Chronotope, HistorySettings};
    let asked = Arc::new(Mutex::new(Vec::new()));
    let api = counting_api(Arc::clone(&asked)).await;
    let root = tempfile::tempdir().unwrap();
    let history = Arc::new(
        Chronotope::new(HistorySettings {
            enabled: true,
            store_dir: Some(root.path().join("chronotope")),
            data_dir: Some(root.path().join("history")),
            ..Default::default()
        })
        .unwrap(),
    );
    let folder = root.path().join("sessions");
    for saved in [None, Some(folder.as_path())] {
        asked.lock().unwrap().clear();
        let start = || {
            Server::start_with(&api, saved, |harness| {
                harness.history = Some(Arc::clone(&history));
            })
        };
        let mut server = start().await;
        // A folder that outlives the server the session was made on.
        let created: Value = server
            .post("/api/sessions", json!({"workspace": root.path()}))
            .await
            .json()
            .await
            .unwrap();
        let id = created["id"].as_str().unwrap().to_string();
        say_in(&server, &id, "one").await;
        let two = say_in(&server, &id, "two").await;

        let fork = format!("/api/sessions/{id}/fork");
        let whole = server.post(&fork, json!({})).await;
        assert_eq!(whole.status(), StatusCode::CREATED);
        let whole: Value = whole.json().await.unwrap();
        assert_eq!(whole["session"]["title"], "one（分岐）");
        let whole = whole["session"]["id"].as_str().unwrap().to_string();
        assert_ne!(whole, id);
        let early: Value = server
            .post(&fork, json!({"before": two}))
            .await
            .json()
            .await
            .unwrap();
        let early = early["session"]["id"].as_str().unwrap().to_string();
        assert_eq!(shown(&server, &early), ["one", "answer 1"]);

        if saved.is_some() {
            close_sessions(&server.state).await;
            server = start().await;
        }
        say_in(&server, &whole, "in the branch").await;
        assert_eq!(
            asked.lock().unwrap().last().unwrap(),
            &["one", "answer 1", "two", "answer 2", "in the branch"]
        );
        say_in(&server, &early, "instead").await;
        assert_eq!(
            asked.lock().unwrap().last().unwrap(),
            &["one", "answer 1", "instead"]
        );
        // The branch can go back into what it copied.
        let turns = turns_of(&server, &whole);
        let back = server
            .post(
                &format!("/api/sessions/{whole}/rewind"),
                json!({"turn": turns[1]}),
            )
            .await;
        assert_eq!(back.status(), StatusCode::OK);
        assert_eq!(shown(&server, &whole), ["one", "answer 1"]);

        for branch in [&whole, &early] {
            let deleted = server
                .request(reqwest::Method::DELETE, &format!("/api/sessions/{branch}"))
                .send()
                .await
                .unwrap();
            assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
        }
        assert_eq!(shown(&server, &id), ["one", "answer 1", "two", "answer 2"]);
        say_in(&server, &id, "still here").await;
        assert_eq!(
            asked.lock().unwrap().last().unwrap(),
            &["one", "answer 1", "two", "answer 2", "still here"]
        );
    }
}

/// What the agent of another session wrote is said again as an agent's
/// words, not as the user's.
#[tokio::test]
async fn an_agents_message_said_again_stays_an_agents() {
    let api = fake_api(Arc::new(Notify::new())).await;
    let server = Server::start(&api).await;
    let id = new_session(&server).await;
    let session = server.state.session(&id).unwrap();
    let turn = session
        .start_agent_turn("do it".into(), "origin".into())
        .unwrap();
    server.state.spawn_turn(turn);
    idle(&server, &id).await;
    let turn = turns_of(&server, &id).pop().unwrap();
    let rewind = format!("/api/sessions/{id}/rewind");
    server
        .post(&rewind, json!({"turn": turn, "resend": true}))
        .await;
    idle(&server, &id).await;
    assert!(session.agent_turn());
    let events = events_of(&server, &id);
    let said = events
        .iter()
        .find(|event| event["type"] == "user_message")
        .unwrap();
    assert_eq!(said["from"], "origin");
    // Nor does it come back as something the user typed.
    let turn = turns_of(&server, &id).pop().unwrap();
    let back: Value = server
        .post(&rewind, json!({"turn": turn}))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(back["text"], "");
}

/// What the user said while an agent's turn ran is still the user's when that
/// turn runs again.
#[tokio::test]
async fn what_the_user_added_to_an_agents_turn_stays_the_users() {
    let api = fake_api(Arc::new(Notify::new())).await;
    let server = Server::start(&api).await;
    let created: Value = server
        .post("/api/sessions", json!({"approval_mode": "ask"}))
        .await
        .json()
        .await
        .unwrap();
    let id = created["id"].as_str().unwrap().to_string();
    let approve = async || {
        let events = server.wait_for(&id, "approval_requested", 1).await;
        let asked = events
            .iter()
            .find(|event| event["type"] == "approval_requested")
            .unwrap();
        let approval = asked["id"].as_str().unwrap();
        let path = format!("/api/sessions/{id}/approvals/{approval}");
        server.post(&path, json!({"approved": true})).await;
        idle(&server, &id).await;
    };
    let session = server.state.session(&id).unwrap();
    let turn = session
        .start_agent_turn("approve".into(), "origin".into())
        .unwrap();
    server.state.spawn_turn(turn);
    server.wait_for(&id, "approval_requested", 1).await;
    server
        .post(
            &format!("/api/sessions/{id}/messages"),
            json!({"text": "do not push"}),
        )
        .await;
    approve().await;

    let turn = turns_of(&server, &id).pop().unwrap();
    server
        .post(
            &format!("/api/sessions/{id}/rewind"),
            json!({"turn": turn, "resend": true}),
        )
        .await;
    // It comes with the first tool's result this time, after which this model
    // asks for no other tool.
    idle(&server, &id).await;
    let events = events_of(&server, &id);
    assert_eq!(
        messages_in(&events),
        [
            "user_message: approve",
            "turn_started",
            "message_queued: do not push",
            "user_message: do not push",
            "message: **done**",
            "turn_finished",
        ]
    );
    let from: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "user_message")
        .map(|event| event["from"].as_str())
        .collect();
    assert_eq!(from, [Some("origin"), None]);
}

/// What was taken back does not return when the file of what was said could
/// not be written then.
#[tokio::test]
async fn a_timeline_that_could_not_be_written_is_written_whole_later() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let api = counting_api(asked).await;
    let saved = tempfile::tempdir().unwrap();
    let server = Server::start_saving(&api, Some(saved.path())).await;
    let id = new_session(&server).await;
    say_in(&server, &id, "one").await;
    let two = say_in(&server, &id, "two").await;

    let folder = saved.path().join("default").join(&id);
    let (file, aside) = (folder.join("timeline.jsonl"), folder.join("aside"));
    // A folder in its place cannot be replaced.
    std::fs::rename(&file, &aside).unwrap();
    std::fs::create_dir(&file).unwrap();
    std::fs::write(file.join("x"), "").unwrap();
    let rewind = format!("/api/sessions/{id}/rewind");
    let back = server.post(&rewind, json!({"turn": two})).await;
    assert_eq!(back.status(), StatusCode::OK);
    std::fs::remove_dir_all(&file).unwrap();
    std::fs::rename(&aside, &file).unwrap();

    say_in(&server, &id, "three").await;
    let kept = std::fs::read_to_string(&file).unwrap();
    let texts: Vec<Value> = kept
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["text"].clone())
        .collect();
    assert_eq!(texts, ["one", "answer 1", "three", "answer 3"]);
}

/// Deleting a session deletes its conversation from chronotope too. When
/// that cannot be done now, the session is deleted all the same and the
/// answer says so.
#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_session_deletes_its_conversation_from_chronotope() {
    use crate::infrastructure::chronotope::{Chronotope, HistorySettings};
    let root = tempfile::tempdir().unwrap();
    let api = fake_api(Arc::new(Notify::new())).await;
    let history = |server: bool| {
        Arc::new(
            Chronotope::new(HistorySettings {
                enabled: true,
                // No server answers here.
                base_url: server.then(|| "http://127.0.0.1:9".into()),
                store_dir: Some(root.path().join("chronotope")),
                data_dir: Some(root.path().join("history")),
                ..Default::default()
            })
            .unwrap(),
        )
    };
    for (used, status) in [
        (history(false), StatusCode::NO_CONTENT),
        (history(true), StatusCode::OK),
    ] {
        let saved = tempfile::tempdir().unwrap();
        let server = Server::start_with(&api, Some(saved.path()), |harness| {
            harness.history = Some(Arc::clone(&used));
        })
        .await;
        let created: Value = server
            .post("/api/sessions", json!({}))
            .await
            .json()
            .await
            .unwrap();
        let id = created["id"].as_str().unwrap().to_string();
        server
            .post(
                &format!("/api/sessions/{id}/messages"),
                json!({"text": "ここだけの話"}),
            )
            .await;
        server.wait_for(&id, "turn_finished", 1).await;
        let deleted = server
            .request(reqwest::Method::DELETE, &format!("/api/sessions/{id}"))
            .send()
            .await
            .unwrap();
        assert_eq!(deleted.status(), status);
        if status == StatusCode::OK {
            let reply: Value = deleted.json().await.unwrap();
            let warning = reply["warning"].as_str().unwrap();
            assert!(warning.contains("chronotope"), "{warning}");
            assert!(warning.contains("もう一度消します"), "{warning}");
        }
        assert!(server.state.session(&id).is_none());
        // It is gone from this device even while the server is not reached.
        let left = used
            .query("default", "history_conversations", json!({}))
            .await
            .unwrap();
        assert_eq!(left["results"]["conversations"], json!([]), "{left}");
        let deleted = status == StatusCode::NO_CONTENT;
        assert_eq!(left["local_sync"]["synchronized"], deleted, "{left}");
    }
}

/// A conversation that could not even be marked is not tried again, so the
/// answer names it and the command that deletes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_history_that_cannot_be_marked_as_deleted_is_named_in_the_answer() {
    use crate::infrastructure::chronotope::{Chronotope, HistorySettings};
    let root = tempfile::tempdir().unwrap();
    let api = fake_api(Arc::new(Notify::new())).await;
    let history = Chronotope::new(HistorySettings {
        enabled: true,
        store_dir: Some(root.path().join("chronotope")),
        data_dir: Some(root.path().join("history")),
        ..Default::default()
    })
    .unwrap();
    let server = Server::start_with(&api, None, |harness| {
        harness.history = Some(Arc::new(history));
    })
    .await;
    let created: Value = server
        .post("/api/sessions", json!({}))
        .await
        .json()
        .await
        .unwrap();
    let id = created["id"].as_str().unwrap().to_string();
    server
        .post(
            &format!("/api/sessions/{id}/messages"),
            json!({"text": "ここだけの話"}),
        )
        .await;
    server.wait_for(&id, "turn_finished", 1).await;

    // A folder where the mark goes: the mark cannot be written.
    let folders = |dir: &std::path::Path| -> Vec<std::path::PathBuf> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.is_dir())
            .collect()
    };
    let owner = folders(&root.path().join("history")).remove(0);
    let conversation = folders(&owner).remove(0);
    std::fs::create_dir(conversation.join("erased")).unwrap();
    let name = conversation.file_name().unwrap().to_str().unwrap();

    let deleted = server
        .request(reqwest::Method::DELETE, &format!("/api/sessions/{id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::OK);
    let reply: Value = deleted.json().await.unwrap();
    let warning = reply["warning"].as_str().unwrap();
    assert!(
        warning.contains(&format!("ano history delete {name}")),
        "{warning}"
    );
    assert!(!warning.contains("もう一度消します"), "{warning}");
    assert!(server.state.session(&id).is_none());
}

/// A role on a provider that cannot be set up (here without an API key, or
/// turned off) leaves the models of the others usable.
#[tokio::test]
async fn a_role_that_cannot_connect_does_not_stop_other_providers() {
    let url = fake_api(Arc::new(Notify::new())).await;
    for broken in [
        "wire_api = 'anthropic'\napi_key_env = 'ANO_TEST_UNSET_KEY'",
        "base_url = 'http://127.0.0.1:9/v1'\nenabled = false",
    ] {
        for role in ["approval", "review", "delegate", "triage"] {
            let config = format!(
                "[agent]\nmodel = 'x'\n[agent.roles]\n{role} = 'y'\n[providers.api]\n{broken}\n[providers.lan]\nbase_url = '{url}'\nstream = false\n[models.x]\nprovider = 'lan'\n[models.y]\nprovider = 'api'\n"
            );
            let server = Server::start_configured(&config, None, |_| {}).await;
            let created = server.post("/api/sessions", json!({})).await;
            assert_eq!(created.status(), StatusCode::CREATED, "{role}: {broken}");
            let id = created.json::<Value>().await.unwrap()["id"]
                .as_str()
                .unwrap()
                .to_string();
            server
                .post(
                    &format!("/api/sessions/{id}/messages"),
                    json!({"text": "hi"}),
                )
                .await;
            let events = server.wait_for(&id, "turn_finished", 1).await;
            assert_eq!(events.last().unwrap()["error"], Value::Null, "{role}");
            // The model of the broken provider itself still says so.
            let refused = server.post("/api/sessions", json!({"preset": "y"})).await;
            assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        }
    }
}

/// Call the session tool `name` as the agent of session `caller` does once
/// the call is approved.
async fn session_tool(
    server: &Server,
    caller: &str,
    name: &str,
    arguments: Value,
) -> anyhow::Result<Value> {
    server
        .state
        .harness
        .registry
        .execute_with_context(name, arguments, &in_session(caller))
        .await
}

fn in_session(id: &str) -> crate::domain::tool::ToolContext {
    crate::domain::tool::ToolContext {
        session: id.into(),
        ..Default::default()
    }
}

/// Whether the tool `name` is there for the agent of session `caller` now.
fn can_run(server: &Server, caller: &str, name: &str) -> bool {
    let definition = server.state.harness.registry.definition(name).unwrap();
    definition.can_run(&in_session(caller))
}

/// A session made as the page does, after the user said `text` in it.
async fn talked_session(server: &Server, request: Value, text: &str) -> String {
    let created = server.post("/api/sessions", request).await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let id = created.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let path = format!("/api/sessions/{id}/messages");
    server.post(&path, json!({"text": text})).await;
    server.wait_for(&id, "turn_finished", 1).await;
    id
}

/// A session starts a task in another one, which gets no more than it has,
/// watches it, and answers it; what it sends is never taken for the user's.
#[tokio::test]
async fn a_session_starts_watches_and_answers_another() {
    let saved = tempfile::tempdir().unwrap();
    let api = fake_api(Arc::new(Notify::new())).await;
    let server = Server::start_saving(&api, Some(saved.path())).await;
    super::session_tools::register(&server.state).unwrap();
    let folder = tempfile::tempdir().unwrap();
    std::fs::create_dir(folder.path().join("part")).unwrap();
    let main = talked_session(
        &server,
        json!({"workspace": folder.path(), "allow_writes": true, "approval_mode": "ask", "preset": "quick"}),
        "main talk",
    )
    .await;

    let started = session_tool(
        &server,
        &main,
        "session_start",
        json!({"task": "look into it", "title": "調べもの"}),
    )
    .await
    .unwrap();
    let id = started["session"].as_str().unwrap().to_string();
    assert_eq!(started["title"], "調べもの");
    let status = serde_json::to_value(server.state.session(&id).unwrap().status()).unwrap();
    assert_eq!(status["allow_writes"], true);
    assert_eq!(status["allow_exec"], false);
    assert_eq!(status["approval_mode"], "ask");
    assert_eq!(status["preset"], "quick");
    assert_eq!(
        status["workspace"],
        json!(std::fs::canonicalize(folder.path()).unwrap())
    );

    let read = session_tool(
        &server,
        &main,
        "session_read",
        json!({"session": id, "wait_secs": 5}),
    )
    .await
    .unwrap();
    assert_eq!(read["state"], "idle");
    assert_eq!(
        read["messages"],
        json!([
            {"role": "other_session", "text": "look into it"},
            {"role": "assistant", "text": "**done**"},
        ])
    );
    assert_eq!(read["last_turn"]["outcome"], "completed");
    let events = server.wait_for(&id, "user_message", 1).await;
    assert_eq!(events[0]["from"], "main talk");

    // The title says where the approved message goes, so it has to match.
    let to = |title: &str| json!({"session": id, "title": title, "message": "go on"});
    let error = session_tool(&server, &main, "session_send", to("別のもの"))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("調べもの"), "{error:#}");
    session_tool(&server, &main, "session_send", to("調べもの"))
        .await
        .unwrap();
    server.wait_for(&id, "turn_finished", 2).await;

    // The turn of the other session cannot keep the chain going, until the
    // user talks there.
    let changing = ["session_start", "session_send", "session_stop"];
    for name in changing {
        assert!(can_run(&server, &main, name), "{name}");
        assert!(!can_run(&server, &id, name), "{name}");
    }
    assert!(can_run(&server, &id, "session_list"));
    let path = format!("/api/sessions/{id}/messages");
    server.post(&path, json!({"text": "hello"})).await;
    server.wait_for(&id, "turn_finished", 3).await;
    for name in changing {
        assert!(can_run(&server, &id, name), "{name}");
    }

    // Narrower on request, in a folder below this one.
    let part = session_tool(
        &server,
        &main,
        "session_start",
        json!({"task": "read", "title": "", "workspace": "part", "model": "default", "read_only": true}),
    )
    .await
    .unwrap();
    assert_eq!(part["title"], "read");
    assert_eq!(part["allow_writes"], false);
    assert_eq!(
        part["workspace"],
        json!(std::fs::canonicalize(folder.path().join("part")).unwrap())
    );
    let listed = session_tool(&server, &main, "session_list", json!({}))
        .await
        .unwrap();
    let listed = listed["sessions"].as_array().unwrap().clone();
    assert_eq!(listed.len(), 3);
    for session in &listed {
        assert_eq!(session["current"], session["id"] == main.as_str());
    }

    for (name, arguments) in [
        (
            "session_start",
            json!({"task": "x", "title": "x", "workspace": "missing"}),
        ),
        ("session_start", json!({"task": " ", "title": "x"})),
        ("session_read", json!({"session": main})),
        ("session_read", json!({"session": "unknown"})),
    ] {
        assert!(session_tool(&server, &main, name, arguments).await.is_err());
    }
    assert_eq!(server.state.sessions().len(), 3);
    // Outside a session there is nothing to manage.
    assert!(!can_run(&server, "", "session_list"));

    // Who sent what is kept over a restart.
    let part = part["session"].as_str().unwrap();
    server.wait_for(part, "turn_finished", 1).await;
    close_sessions(&server.state).await;
    let again = Server::start_saving(&api, Some(saved.path())).await;
    let events = again.wait_for(&id, "user_message", 3).await;
    let from: Vec<&Value> = events
        .iter()
        .filter(|event| event["type"] == "user_message")
        .map(|event| &event["from"])
        .collect();
    assert_eq!(
        from,
        [&json!("main talk"), &json!("main talk"), &Value::Null]
    );
}

/// A session gets no more done through others than it may do itself.
#[tokio::test]
async fn a_session_reaches_no_further_through_another() {
    let server = Server::start(&fake_api(Arc::new(Notify::new())).await).await;
    super::session_tools::register(&server.state).unwrap();
    let folder = tempfile::tempdir().unwrap();
    let (inside, outside) = (folder.path().join("in"), folder.path().join("out"));
    std::fs::create_dir(&inside).unwrap();
    std::fs::create_dir(&outside).unwrap();
    let base = json!({"workspace": inside, "allow_writes": true, "allow_exec": false, "approval_mode": "ask"});
    let with = |key: &str, value: Value| {
        let mut request = base.clone();
        request[key] = value;
        request
    };
    let main = talked_session(&server, base.clone(), "main").await;
    let builder = talked_session(&server, with("allow_exec", json!(true)), "builder").await;

    for (from, workspace, starts) in [
        (&main, "../out", false),
        (&main, outside.to_str().unwrap(), false),
        // Its commands reach the folder anyway.
        (&builder, "../out", true),
    ] {
        let started = session_tool(
            &server,
            from,
            "session_start",
            json!({"task": "x", "title": "x", "workspace": workspace}),
        )
        .await;
        assert_eq!(started.is_ok(), starts, "{workspace}: {started:?}");
    }

    for (name, request, takes) in [
        ("same", base.clone(), true),
        ("less", with("allow_writes", json!(false)), true),
        ("commands", with("allow_exec", json!(true)), false),
        ("unasked", with("approval_mode", json!("allow")), false),
        ("elsewhere", with("workspace", json!(outside)), false),
    ] {
        let id = talked_session(&server, request, name).await;
        let sent = session_tool(
            &server,
            &main,
            "session_send",
            json!({"session": id, "title": name, "message": "go on"}),
        )
        .await;
        assert_eq!(sent.is_ok(), takes, "{name}: {sent:?}");
    }
}

/// Waiting on a session ends as soon as it needs the user, whose approval
/// no tool gives.
#[tokio::test]
async fn a_session_that_waits_for_the_user_is_reported_and_can_be_stopped() {
    let server = Server::start(&fake_api(Arc::new(Notify::new())).await).await;
    super::session_tools::register(&server.state).unwrap();
    let main = talked_session(&server, json!({"approval_mode": "ask"}), "main").await;
    let started = session_tool(
        &server,
        &main,
        "session_start",
        json!({"task": "approve", "title": "guarded"}),
    )
    .await
    .unwrap();
    let id = started["session"].as_str().unwrap();
    let read = tokio::time::timeout(
        Duration::from_secs(5),
        session_tool(
            &server,
            &main,
            "session_read",
            json!({"session": id, "wait_secs": 600}),
        ),
    )
    .await
    .expect("the wait ends when the session needs the user")
    .unwrap();
    assert_eq!(read["state"], "waiting_for_approval");
    assert_eq!(read["waiting_for_approval"], json!(["guarded_tool"]));
    assert_eq!(read["last_turn"], Value::Null);
    let status = serde_json::to_value(server.state.session(id).unwrap().status()).unwrap();
    assert_eq!(status["waiting_approval"], true);

    let target = json!({"session": id, "title": "guarded"});
    let mut message = target.clone();
    message["message"] = json!("hurry");
    let error = session_tool(&server, &main, "session_send", message)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("approval"), "{error:#}");

    let stopped = session_tool(&server, &main, "session_stop", target)
        .await
        .unwrap();
    assert_eq!(stopped["stopped"], true);
    assert_eq!(stopped["state"], "idle");
    let read = session_tool(&server, &main, "session_read", json!({"session": id}))
        .await
        .unwrap();
    assert_eq!(read["last_turn"]["cancelled"], true);
}

/// Asked by the user, the agent finds the tool with `tool_search` and starts
/// the session, whose agent is told who wrote its task.
#[tokio::test]
async fn the_agent_starts_a_session_when_asked() {
    let payloads: Arc<Mutex<Vec<Value>>> = Arc::default();
    let seen = Arc::clone(&payloads);
    let app = Router::new().route(
        "/v1/responses",
        post(move |Json(payload): Json<Value>| {
            let seen = Arc::clone(&seen);
            async move {
                seen.lock().unwrap().push(payload.clone());
                let last = payload["input"].as_array().unwrap().last().unwrap();
                let text = last["content"][0]["text"].as_str().unwrap_or_default();
                let call = |id: &str, name: &str, arguments: Value| json!([{"type": "function_call", "call_id": id, "name": name, "arguments": arguments.to_string()}]);
                let output = if text == "start one" {
                    call("search", "tool_search", json!({"query": "session_start"}))
                } else if last["call_id"] == "search" {
                    call(
                        "start",
                        "session_start",
                        json!({"task": "the task", "title": "one"}),
                    )
                } else {
                    json!([{"type": "message", "content": [{"type": "output_text", "text": "ok"}]}])
                };
                Json(json!({"id": "response", "status": "completed", "output": output}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let server = Server::start(&url).await;
    super::session_tools::register(&server.state).unwrap();
    let main = talked_session(&server, json!({"approval_mode": "allow"}), "start one").await;
    let other = server
        .state
        .sessions()
        .into_iter()
        .find(|session| session.id() != main)
        .expect("a second session");
    server.wait_for(other.id(), "turn_finished", 1).await;
    assert_eq!(other.title(), "one");

    let payloads = payloads.lock().unwrap();
    let instructions = |text: &str| {
        payloads
            .iter()
            .find(|payload| {
                let last = payload["input"].as_array().unwrap().last().unwrap();
                last["content"][0]["text"] == text
            })
            .unwrap()["instructions"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let told = "written by the agent of another of the user's sessions";
    let main = instructions("start one");
    assert!(main.contains("# Sessions\n") && !main.contains(told));
    assert!(instructions("the task").contains(told));
}
