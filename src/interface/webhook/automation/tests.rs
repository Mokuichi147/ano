use super::{Automation, AutomationSettings};
use crate::{
    application::{
        agent::ModelTarget,
        automation::{
            AutomationRegistry, EventSource, Notification, Notifier, PostAuthentication,
            PostedRequest, Rejection,
        },
        ports::ResponsesApi,
        registry::ToolRegistry,
    },
    config::AppConfig,
    domain::automation::{AutomationEvent, Trust},
    harness::{
        notify::{AUTOMATION_INSTRUCTIONS, NOTIFY_INSTRUCTIONS},
        triage::Triage,
        Harness,
    },
    infrastructure::{
        automation::register_builtin_automation, automation_store::AutomationStore, mcp::McpPool,
        user_memory::MemoryBook,
    },
    interface::webhook::{
        jobs::JobState, post_event, signature::HmacSha256, unix_now, WebhookState,
    },
};
use anyhow::{bail, Result};
use async_trait::async_trait;
use axum::{
    body::{to_bytes, Bytes},
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    routing::post,
    Router,
};
use hmac::Mac;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{watch, RwLock, Semaphore},
    task::JoinSet,
};

/// Answers triage with `triage`, and the agent with a call of
/// `notify_user` followed by a final answer.
struct FakeApi {
    triage: String,
    agent_calls: Mutex<Vec<Value>>,
    /// The tool the agent calls first (with no arguments, unless it is
    /// `notify_user`).
    first_tool: &'static str,
}

#[async_trait]
impl ResponsesApi for FakeApi {
    fn base_url(&self) -> &str {
        "http://model.test/v1"
    }

    async fn create_response(&self, payload: &Value) -> Result<Value> {
        let instructions = payload["instructions"].as_str().unwrap_or("");
        if instructions.starts_with("You triage events") {
            return Ok(json!({"output_text": self.triage}));
        }
        let mut calls = self.agent_calls.lock().unwrap();
        calls.push(payload.clone());
        Ok(if calls.len() == 1 && self.first_tool != "notify_user" {
            json!({"id": "r1", "status": "completed", "output": [{
                "type": "function_call", "call_id": "t1", "name": self.first_tool, "arguments": "{}"
            }]})
        } else if calls.len() == 1 {
            json!({"id": "r1", "status": "completed", "output": [{
                "type": "function_call", "call_id": "n1", "name": "notify_user",
                "arguments": json!({"title": "DAU drop", "message": "DAU fell 30%.", "priority": "high"}).to_string()
            }]})
        } else {
            json!({"id": "r2", "status": "completed", "output": [{
                "type": "message", "content": [{"type": "output_text", "text": "Reported the drop."}]
            }]})
        })
    }

    async fn compact_response(&self, _payload: &Value) -> Result<Value> {
        bail!("unused")
    }
}

type Received = Arc<Mutex<Vec<Value>>>;

async fn notifier_server() -> (String, Received) {
    let received: Received = Arc::default();
    let app = Router::new()
        .route(
            "/notify",
            post(|State(received): State<Received>, body: Bytes| async move {
                received
                    .lock()
                    .unwrap()
                    .push(serde_json::from_slice(&body).unwrap());
                "ok"
            }),
        )
        .with_state(Arc::clone(&received));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{address}/notify"), received)
}

struct Setup {
    state: Arc<WebhookState>,
    api: Arc<FakeApi>,
    received: Received,
    _dir: tempfile::TempDir,
}

fn builtin() -> AutomationRegistry {
    let mut registry = AutomationRegistry::new();
    register_builtin_automation(&mut registry);
    registry
}

async fn setup(rules: &str, triage: &str) -> Setup {
    setup_with(&builtin(), "", rules, triage).await
}

/// A server with the source `reports` (kind `webhook`, trusted, as a report
/// of the user's own service), the notifier
/// `phone` (kind `webhook`, recording into `received`), the settings in
/// `extra`, and `rules`, built with the kinds of `registry`.
async fn setup_with(
    registry: &AutomationRegistry,
    extra: &str,
    rules: &str,
    triage: &str,
) -> Setup {
    setup_with_harness(
        registry,
        extra,
        rules,
        triage,
        Harness::bare(ToolRegistry::new()),
        "notify_user",
    )
    .await
}

/// `setup_with`, with the agents built by `harness`.
async fn setup_with_harness(
    registry: &AutomationRegistry,
    extra: &str,
    rules: &str,
    triage: &str,
    harness: Harness,
    first_tool: &'static str,
) -> Setup {
    let (url, received) = notifier_server().await;
    let settings: AutomationSettings = toml::from_str(&format!(
        "[sources.reports]\nkind = 'webhook'\ntrust = 'trusted'\n\n[notifiers.phone]\nkind = 'webhook'\nurl = '{url}'\n\n{extra}\n\n{rules}"
    ))
    .unwrap();
    let mut config = AppConfig::without_features();
    config.automation = settings.clone();
    config.validate().unwrap();

    let api = Arc::new(FakeApi {
        triage: triage.into(),
        agent_calls: Mutex::new(Vec::new()),
        first_tool,
    });
    let dir = tempfile::tempdir().unwrap();
    let store = AutomationStore::open(&dir.path().join("state.json")).unwrap();
    let parts = settings.build(registry).unwrap();
    let triage = Triage::new(ModelTarget {
        client: api.clone(),
        model: "judge".into(),
        reasoning_effort: None,
        context_window: None,
    });
    let state = Arc::new(WebhookState {
        harness,
        config,
        client: api.clone(),
        connections: Default::default(),
        mcp: Arc::new(McpPool::new(Vec::new())),
        jobs: RwLock::new(HashMap::new()),
        job_slots: Arc::new(Semaphore::new(1)),
        shutdown: watch::channel(false).0,
        tasks: std::sync::Mutex::new(JoinSet::new()),
        secret: Some(b"secret".to_vec()),
        seen_signatures: std::sync::Mutex::new(HashMap::new()),
        approvals: settings
            .approvals
            .clone()
            .map(|approvals| Arc::new(super::super::RemoteApprovals::new(approvals))),
        automation: Some(Automation::new(settings, store, parts, triage)),
    });
    Setup {
        state,
        api,
        received,
        _dir: dir,
    }
}

fn signed(payload: &[u8]) -> HeaderMap {
    let timestamp = unix_now();
    let mut mac = HmacSha256::new_from_slice(b"secret").unwrap();
    mac.update(format!("{timestamp}.").as_bytes());
    mac.update(payload);
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-ano-signature",
        HeaderValue::from_str(&format!(
            "sha256={}",
            hex::encode(mac.finalize().into_bytes())
        ))
        .unwrap(),
    );
    headers.insert(
        "x-ano-timestamp",
        HeaderValue::from_str(&timestamp.to_string()).unwrap(),
    );
    headers
}

async fn post_signed(state: &Arc<WebhookState>, source: &str, event: Value) -> (StatusCode, Value) {
    let body = Bytes::from(serde_json::to_vec(&event).unwrap());
    let mut payload = format!("event:{source}:").into_bytes();
    payload.extend_from_slice(&body);
    let response = post_event(
        State(Arc::clone(state)),
        signed(&payload),
        Path(source.to_string()),
        body,
    )
    .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

async fn wait_for(received: &Received, count: usize) -> Vec<Value> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let received = received.lock().unwrap().clone();
            if received.len() >= count {
                return received;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("notifications did not arrive")
}

const REPORT: &str = r#"{"kind": "weekly_report", "key": "2026-w42", "title": "Weekly active users", "body": "DAU: 700 (last week 1000)"}"#;

#[tokio::test]
async fn posted_reports_are_triaged_and_notified_once() {
    let setup = setup(
        "[[rules]]\nname = 'reports'\nnotify = ['phone']\nguidance = 'Tell me when users drop.'",
        r#"{"action": "notify", "priority": "high", "summary": "DAU fell from 1000 to 700.", "reason": "a sharp drop"}"#,
    )
    .await;
    let report: Value = serde_json::from_str(REPORT).unwrap();
    let (status, body) = post_signed(&setup.state, "reports", report.clone()).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["key"], "2026-w42");

    let received = wait_for(&setup.received, 1).await;
    assert_eq!(received[0]["title"], "Weekly active users");
    assert_eq!(received[0]["message"], "DAU fell from 1000 to 700.");
    assert_eq!(received[0]["priority"], "high");
    assert_eq!(received[0]["rule"], "reports");

    // The same key is handled once, even when the post is sent again.
    let mut again = report;
    again["title"] = json!("Weekly active users (resent)");
    let (status, body) = post_signed(&setup.state, "reports", again).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["duplicate"], true);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(setup.received.lock().unwrap().len(), 1);
    assert!(setup.state.jobs.read().await.is_empty());
}

#[tokio::test]
async fn runs_tell_the_user_through_notify_user_and_on_completion() {
    let setup = setup(
        "[[rules]]\nname = 'weekly'\naction = 'run'\ntask = 'Read the report and notify me if the numbers dropped.'\nnotify = ['phone']\nnotify_on = ['completed']",
        "unused",
    )
    .await;
    let (status, _) = post_signed(
        &setup.state,
        "reports",
        serde_json::from_str(REPORT).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let received = wait_for(&setup.received, 2).await;
    assert_eq!(received[0]["title"], "DAU drop");
    assert_eq!(received[0]["priority"], "high");
    assert_eq!(
        received[1]["title"],
        "weekly: completed — Weekly active users"
    );
    assert_eq!(received[1]["message"], "Reported the drop.");

    let jobs = setup.state.jobs.read().await;
    let job = jobs.values().next().unwrap();
    assert_eq!(job.snapshot.status, JobState::Completed);
    let trigger = job.snapshot.trigger.as_ref().unwrap();
    assert_eq!(
        (trigger.rule.as_str(), trigger.key.as_str()),
        ("weekly", "2026-w42")
    );

    let calls = setup.api.agent_calls.lock().unwrap();
    let first = &calls[0];
    let instructions = first["instructions"].as_str().unwrap();
    assert!(instructions.contains(&format!("{AUTOMATION_INSTRUCTIONS} {NOTIFY_INSTRUCTIONS}")));
    assert!(first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["name"] == "notify_user"));
    let input = first["input"].to_string();
    assert!(input.contains("Read the report and notify me"), "{input}");
    assert!(input.contains("DAU: 700"), "{input}");
}

/// Runs started by the user's own reports see what is remembered about the
/// user; runs started by text a third party wrote see neither the memory
/// nor the tools that change it.
#[tokio::test]
async fn only_runs_of_trusted_events_see_the_memory() {
    let memory = tempfile::tempdir().unwrap();
    let book = Arc::new(MemoryBook::new(memory.path()));
    book.save("default", "Reads reports on Monday mornings.")
        .unwrap();
    let registry = ToolRegistry::new();
    book.register_tools(&registry).unwrap();
    let mut harness = Harness::bare(registry);
    harness.memory = Some(book);
    let setup = setup_with_harness(
        &builtin(),
        "[sources.posted]\nkind = 'webhook'",
        "[[rules]]\nname = 'weekly'\naction = 'run'\ntask = 'Summarize it.'\nnotify = ['phone']\nnotify_on = ['completed']",
        "unused",
        harness,
        "notify_user",
    )
    .await;
    for (source, title) in [("reports", "Own report"), ("posted", "Posted report")] {
        let (status, _) = post_signed(
            &setup.state,
            source,
            json!({"kind": "report", "key": title, "title": title, "body": "DAU: 700"}),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let jobs = setup.state.jobs.read().await;
            if jobs.len() == 2 && jobs.values().all(|job| job.snapshot.status.is_finished()) {
                return;
            }
            drop(jobs);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the jobs did not finish");

    let calls = setup.api.agent_calls.lock().unwrap();
    let job = |title: &str| {
        calls
            .iter()
            .find(|call| call["input"].to_string().contains(title))
            .unwrap()
            .clone()
    };
    let offers = |call: &Value, name: &str| {
        call["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == name)
    };
    let own = job("Own report");
    let instructions = own["instructions"].as_str().unwrap();
    assert!(
        instructions.contains("- Reads reports on Monday mornings."),
        "{instructions}"
    );
    assert!(offers(&own, "memory_forget"));
    let third_party = job("Posted report");
    let instructions = third_party["instructions"].as_str().unwrap();
    assert!(!instructions.contains("# Memory"), "{instructions}");
    assert!(!offers(&third_party, "memory_save") && !offers(&third_party, "memory_forget"));
}

#[tokio::test]
async fn events_need_their_own_signature_and_a_webhook_source() {
    let setup = setup("[[rules]]\nname = 'reports'\nnotify = ['phone']", "unused").await;
    // A signature over the body alone, as for a task, is not accepted.
    let body = Bytes::from_static(REPORT.as_bytes());
    let response = post_event(
        State(Arc::clone(&setup.state)),
        signed(&body),
        Path("reports".into()),
        body,
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let (status, _) = post_signed(
        &setup.state,
        "unknown",
        serde_json::from_str(REPORT).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = post_signed(&setup.state, "reports", json!({"title": " "})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = post_signed(
        &setup.state,
        "reports",
        json!({"title": "t", "workspace": "/"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    for oversized in [
        json!({"title": "t", "key": "k".repeat(201)}),
        json!({"title": "t", "author": "a".repeat(201)}),
        json!({"title": "t", "url": format!("https://example.com/{}", "u".repeat(2000))}),
    ] {
        let (status, _) = post_signed(&setup.state, "reports", oversized).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn a_full_queue_refuses_events_without_using_their_signature() {
    let setup = setup("[[rules]]\nname = 'reports'\nnotify = ['phone']", "unused").await;
    let automation = setup.state.automation.as_ref().unwrap();
    let held = Arc::clone(&automation.queued_events)
        .try_acquire_many_owned(super::MAX_QUEUED_EVENTS as u32)
        .unwrap();
    let (status, body) = post_signed(&setup.state, "reports", json!({"title": "t"})).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(setup.state.seen_signatures.lock().unwrap().is_empty());
    drop(held);
    let (status, _) = post_signed(&setup.state, "reports", json!({"title": "t"})).await;
    assert_eq!(status, StatusCode::ACCEPTED);
}

/// The first problem of the automation settings `text`, when they are
/// checked and built with the built-in kinds.
fn problem(text: &str) -> String {
    let mut config = AppConfig::without_features();
    config.automation = toml::from_str(text).unwrap();
    let result = config
        .validate()
        .and_then(|()| config.automation.build(&builtin()).map(|_| ()));
    format!("{:#}", result.unwrap_err())
}

#[test]
fn settings_refuse_rules_that_cannot_work_or_are_unsafe() {
    // A webhook source is untrusted unless set otherwise.
    let posted = "[sources.posted]\nkind = 'webhook'\n";
    assert!(problem(&format!(
        "{posted}[[rules]]\nname = 'fix'\ntask = 'Fix it'\nrun = {{ approval_mode = 'allow' }}"
    ))
    .contains("run.approval_mode = \"allow\""));
    assert!(problem(&format!(
        "{posted}[[rules]]\nname = 'a'\nnotify = ['nobody']"
    ))
    .contains("unknown notifier"));
    assert!(problem(&format!(
        "{posted}[[rules]]\nname = 'a'\nsources = ['other']"
    ))
    .contains("unknown source"));
    assert!(problem(&format!(
        "{posted}[[rules]]\nname = 'a'\ntask = 'x'\nrun = {{ provider = 'missing' }}"
    ))
    .contains("unknown provider"));
    assert!(problem("[sources.s]\nkind = 'rss'").contains("unknown source kind 'rss'"));
    assert!(problem("[sources.s]\nkind = 'github'").contains("unknown source kind 'github'"));
    assert!(
        problem("[notifiers.n]\nkind = 'mail'\n[sources.s]\nkind = 'webhook'")
            .contains("unknown notifier kind 'mail'")
    );
    // Each kind checks its own settings.
    assert!(problem("[sources.w]\nkind = 'webhook'\nignore_bots = true").contains("unknown field"));
    assert!(
        problem("[sources.w]\nkind = 'webhook'\nsignature_tolerance_secs = 5")
            .contains("needs secret_env")
    );
    assert!(problem("[sources.'a b']\nkind = 'webhook'").contains("source names"));

    // Trusted sources may run with every call approved.
    let mut config = AppConfig::without_features();
    config.automation = toml::from_str(
        "[sources.s]\nkind = 'webhook'\ntrust = 'trusted'\n[[rules]]\nname = 'weekly'\naction = 'run'\ntask = 'Check'\nrun = { approval_mode = 'allow' }",
    )
    .unwrap();
    config.validate().unwrap();
    config.automation.build(&builtin()).unwrap();
}

/// A source that takes posts in its own format, plain text, and checks them
/// itself, by a token in a header of its own, as services that sign their
/// requests their own way do.
struct PlainText;

#[async_trait]
impl EventSource for PlainText {
    fn trust(&self) -> Trust {
        Trust::Untrusted
    }

    fn describe(&self) -> String {
        "plain text".into()
    }

    fn authentication(&self) -> PostAuthentication {
        PostAuthentication::Source
    }

    fn receive(&self, request: &PostedRequest<'_>) -> Result<AutomationEvent, Rejection> {
        if request.header("X-Plain-Token") != Some("let-me-in") {
            return Err(Rejection::Unauthorized("wrong token".into()));
        }
        match std::str::from_utf8(request.body) {
            Ok(text) if !text.trim().is_empty() => Ok(AutomationEvent {
                source: request.source.into(),
                kind: "line".into(),
                key: text.trim().into(),
                title: text.trim().into(),
                body: String::new(),
                url: None,
                author: None,
                trust: Trust::Untrusted,
            }),
            _ => Err(Rejection::invalid("the body must be a line of text")),
        }
    }
}

/// A notifier of another kind: it keeps what it is sent.
struct Memory(Arc<Mutex<Vec<Notification>>>);

#[async_trait]
impl Notifier for Memory {
    async fn send(&self, notification: &Notification) -> Result<()> {
        self.0.lock().unwrap().push(notification.clone());
        Ok(())
    }
}

#[tokio::test]
async fn kinds_registered_by_the_embedder_work_like_the_built_in_ones() {
    let kept = Arc::new(Mutex::new(Vec::new()));
    let mut registry = builtin();
    registry.register_source("plain", |spec| {
        if !spec
            .options
            .as_object()
            .is_some_and(|options| options.is_empty())
        {
            anyhow::bail!("plain takes no settings");
        }
        Ok(Arc::new(PlainText))
    });
    let memory = Arc::clone(&kept);
    registry.register_notifier("memory", move |_| Ok(Arc::new(Memory(Arc::clone(&memory)))));
    let setup = setup_with(
        &registry,
        "[sources.lines]\nkind = 'plain'\n[notifiers.kept]\nkind = 'memory'",
        "[[rules]]\nname = 'lines'\nsources = ['lines']\naction = 'notify'\nnotify = ['kept', 'phone']",
        "unused",
    )
    .await;

    // The source reads posts in its own format and checks them itself,
    // without ano's signature.
    let post_line = |token: &'static str, body: &'static [u8]| {
        let state = Arc::clone(&setup.state);
        async move {
            let mut headers = HeaderMap::new();
            headers.insert("x-plain-token", HeaderValue::from_static(token));
            post_event(
                State(state),
                headers,
                Path("lines".into()),
                Bytes::from_static(body),
            )
            .await
            .status()
        }
    };
    assert_eq!(
        post_line("guess", b"disk almost full").await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(post_line("let-me-in", b" ").await, StatusCode::BAD_REQUEST);
    assert_eq!(
        post_line("let-me-in", b"disk almost full\n").await,
        StatusCode::ACCEPTED
    );
    // The built-in notifier and the embedder's both hear of it.
    let received = wait_for(&setup.received, 1).await;
    assert_eq!(received[0]["title"], "disk almost full");
    let titles: Vec<String> = kept
        .lock()
        .unwrap()
        .iter()
        .map(|notification| notification.title.clone())
        .collect();
    assert_eq!(titles, ["disk almost full"]);
    // The same line again is the same event.
    assert_eq!(
        post_line("let-me-in", b"disk almost full\n").await,
        StatusCode::OK
    );
    // Unknown sources are told apart only for requests with ano's
    // signature.
    let (status, _) = post_signed(&setup.state, "missing", json!({"title": "t"})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let unsigned = post_event(
        State(Arc::clone(&setup.state)),
        HeaderMap::new(),
        Path("missing".into()),
        Bytes::from_static(b"{}"),
    )
    .await;
    assert_eq!(unsigned.status(), StatusCode::UNAUTHORIZED);
}

#[test]
fn an_example_with_every_kind_is_valid() {
    let example = r#"[automation]
state_file = "~/ano-automation.json"   # 省略時は OS 標準のデータディレクトリの automation/state.json

[automation.approvals]                # 作業の承認を、ルールの通知先へ承認ページのリンクで尋ねる
public_url = "https://ano.example.com" # スマホからこのサーバーに届く URL
timeout_secs = 600                     # これを過ぎると拒否

[automation.notifiers.phone]
kind = "ntfy"                          # ntfy・discord・slack・webhook
url = "https://ntfy.sh/my-private-topic"

[automation.notifiers.team]
kind = "discord"                       # Discord・Slack の Incoming Webhook の URL は url_env で渡す
url_env = "DISCORD_WEBHOOK_URL"

[automation.sources.analytics]
kind = "webhook"                       # 署名付きの POST /events/analytics で受け取る
secret_env = "ANALYTICS_SECRET"        # このソース専用の秘密（省略するとサーバーの秘密）
trust = "trusted"                      # 自分のサービスのレポート（既定は untrusted）

[automation.sources.daily]
kind = "schedule"                      # 決まった時刻に ano serve が自分でイベントを作る
cron = "0 9 * * MON-FRI"               # 分 時 日 月 曜日（サーバーのローカル時刻）
title = "毎朝の Issue 確認"

[[automation.rules]]                   # 上から順に照合し、最初に一致したルールを使う
name = "active-users"
sources = ["analytics"]
notify = ["phone"]
guidance = "アクティブユーザー数が前週から 10% 以上減ったときだけ知らせて"

[[automation.rules]]
name = "daily-issues"
sources = ["daily"]
action = "run"
task = "GitHub MCP で owner/name の過去1日の新しい Issue を読み、対応が要るものだけ notify_user で知らせる"
run = { approval_mode = "auto", allowed_tools = ["mcp:github:*", "notify_user"] }  # 書かないものは許さない。第三者の文面を読む作業は "auto" か "deny" で
notify = ["phone"]
notify_on = ["failed", "timed_out"]
"#;
    let config = AppConfig::parse(example).unwrap();
    // Building reads the variables the notifiers and sources name.
    std::env::set_var(
        "DISCORD_WEBHOOK_URL",
        "https://discord.com/api/webhooks/1/x",
    );
    std::env::set_var("ANALYTICS_SECRET", "secret");
    std::env::set_var("CRON_SECRET", "secret");
    config.automation.build(&builtin()).unwrap();
    assert_eq!(config.automation.sources.len(), 2);
    assert_eq!(config.automation.rules.len(), 2);
    assert_eq!(config.automation.notifiers.len(), 2);
}

/// A source that fires every second, keyed by the second.
struct EverySecond;

#[async_trait]
impl EventSource for EverySecond {
    fn trust(&self) -> Trust {
        Trust::Trusted
    }

    fn describe(&self) -> String {
        "every second".into()
    }

    fn receive(&self, _request: &PostedRequest<'_>) -> Result<AutomationEvent, Rejection> {
        Err(Rejection::invalid("timer only"))
    }

    fn timed(&self) -> bool {
        true
    }

    fn next_fire(&self, after: u64) -> Option<u64> {
        Some(after + 1)
    }

    fn fired(&self, source: &str, at: u64) -> Vec<AutomationEvent> {
        vec![AutomationEvent {
            source: source.into(),
            kind: "tick".into(),
            key: format!("{source}@{at}"),
            title: "Tick".into(),
            body: String::new(),
            url: None,
            author: None,
            trust: Trust::Trusted,
        }]
    }
}

/// Timers hand their events to the rules like posted ones, each time once,
/// and stop when the server shuts down.
#[tokio::test]
async fn timed_sources_fire_through_the_rules_until_shutdown() {
    let mut registry = builtin();
    registry.register_source("every-second", |_| Ok(Arc::new(EverySecond)));
    let setup = setup_with(
        &registry,
        "[sources.ticks]\nkind = 'every-second'",
        "[[rules]]\nname = 'ticks'\nsources = ['ticks']\naction = 'notify'\nnotify = ['phone']",
        "unused",
    )
    .await;
    // Posting to it is refused by the source.
    let (status, _) = post_signed(&setup.state, "ticks", json!({"title": "x"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    super::start_timers(&setup.state);
    let received = wait_for(&setup.received, 2).await;
    assert!(received
        .iter()
        .all(|notification| notification["title"] == "Tick"));
    let seen = setup
        .state
        .automation
        .as_ref()
        .unwrap()
        .store
        .path()
        .to_path_buf();
    assert!(seen.exists());

    crate::interface::webhook::shutdown_jobs(&setup.state).await;
    let count = setup.received.lock().unwrap().len();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(setup.received.lock().unwrap().len(), count);
}

/// Built from the config, a schedule names its pattern in the listing and
/// cannot be set up with a broken one.
#[test]
fn schedules_are_built_from_the_config() {
    let config = AppConfig {
        automation: toml::from_str(
            "[sources.morning]\nkind = 'schedule'\ncron = '0 7 * * *'\nbody = 'Plan the day.'\n[[rules]]\nname = 'morning'\nsources = ['morning']\nnotify = []",
        )
        .unwrap(),
        ..Default::default()
    };
    config.validate().unwrap();
    let parts = config.automation.build(&builtin()).unwrap();
    let morning = &parts.sources["morning"];
    assert_eq!(morning.trust(), Trust::Trusted);
    assert!(morning.describe().contains("\"0 7 * * *\""));
    assert!(morning.next_fire(unix_now()).is_some());
    assert!(
        problem("[sources.morning]\nkind = 'schedule'\ncron = 'every morning'")
            .contains("invalid cron pattern")
    );
}

/// A reminder set up for a moment from now fires through the `routines`
/// source and its rule.
#[tokio::test]
async fn routines_fire_at_their_time() {
    let routines = tempfile::tempdir().unwrap();
    let book = crate::infrastructure::routines::RoutineBook::new(routines.path());
    let root = routines.path().to_path_buf();
    let mut registry = builtin();
    registry.register_source("routines", move |spec| {
        Ok(Arc::new(
            crate::infrastructure::routines::RoutineSource::new(root.clone(), spec.options)?,
        ))
    });
    let setup = setup_with(
        &registry,
        "[sources.routines]\nkind = 'routines'",
        "[[rules]]\nname = 'reminders'\nsources = ['routines']\nkinds = ['reminder']\naction = 'notify'\nnotify = ['phone']",
        r#"{"action": "notify", "priority": "normal", "summary": "Time to water the plants.", "reason": "a reminder"}"#,
    )
    .await;
    super::start_timers(&setup.state);
    // Set up after the server started: the timer looks again on its own.
    book.create(
        "default",
        crate::domain::routine::RoutineKind::Reminder,
        "Water the plants",
        "Water the plants.",
        None,
        Some(unix_now() + 2),
    )
    .unwrap();
    let received = tokio::time::timeout(Duration::from_secs(70), async {
        loop {
            if let Some(first) = setup.received.lock().unwrap().first().cloned() {
                return first;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the reminder did not fire");
    assert_eq!(received["title"], "Water the plants");
    crate::interface::webhook::shutdown_jobs(&setup.state).await;
}

/// A job whose call needs the user's approval asks through the rule's
/// notifier with a link; the page shows the call, and the answer from it
/// lets the job go on. The link works only with its token, and once.
#[tokio::test]
async fn jobs_ask_for_approval_with_a_link_the_user_answers() {
    let registry = ToolRegistry::new();
    registry
        .register(
            crate::domain::tool::ToolDefinition::new(
                "guarded_tool",
                "A test tool that needs approval",
                json!({"type": "object", "properties": {}, "additionalProperties": false}),
            )
            .with_approval()
            .always_offered(),
            |_| async { Ok(json!("ran")) },
        )
        .unwrap();
    let setup = setup_with_harness(
        &builtin(),
        "[approvals]\npublic_url = 'https://ano.example.com/'\ntimeout_secs = 60",
        "[[rules]]\nname = 'weekly'\naction = 'run'\ntask = 'Check.'\nnotify = ['phone']\nnotify_on = ['completed']\nrun = { approval_mode = 'ask' }",
        "unused",
        Harness::bare(registry),
        "guarded_tool",
    )
    .await;
    let (status, _) = post_signed(
        &setup.state,
        "reports",
        serde_json::from_str(REPORT).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let asked = wait_for(&setup.received, 1).await;
    assert_eq!(asked[0]["title"], "承認が必要です — weekly");
    assert_eq!(asked[0]["priority"], "high");
    let link = asked[0]["url"].as_str().unwrap();
    let path = link.strip_prefix("https://ano.example.com").unwrap();
    let (page_path, query) = path.split_once("?t=").unwrap();
    assert!(page_path.starts_with("/approvals/"));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = super::super::router(Arc::clone(&setup.state));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = reqwest::Client::new();

    let wrong = http
        .get(format!("{base}{page_path}?t=wrong"))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), reqwest::StatusCode::NOT_FOUND);
    let page = http.get(format!("{base}{path}")).send().await.unwrap();
    assert_eq!(page.status(), reqwest::StatusCode::OK);
    assert!(page
        .headers()
        .get("content-security-policy")
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("default-src 'none'"));
    let html = page.text().await.unwrap();
    assert!(
        html.contains("guarded_tool") && html.contains("weekly"),
        "{html}"
    );

    let answer = |token: &str| {
        http.post(format!("{base}{page_path}"))
            .form(&[("t", token), ("decision", "allow")])
            .send()
    };
    assert_eq!(
        answer("wrong").await.unwrap().status(),
        reqwest::StatusCode::NOT_FOUND
    );
    assert_eq!(
        answer(query).await.unwrap().status(),
        reqwest::StatusCode::OK
    );
    assert_eq!(
        answer(query).await.unwrap().status(),
        reqwest::StatusCode::NOT_FOUND
    );

    let received = wait_for(&setup.received, 2).await;
    assert_eq!(
        received[1]["title"],
        "weekly: completed — Weekly active users"
    );
    let calls = setup.api.agent_calls.lock().unwrap();
    let output = calls[1]["input"].to_string();
    assert!(output.contains("ran"), "{output}");
}
