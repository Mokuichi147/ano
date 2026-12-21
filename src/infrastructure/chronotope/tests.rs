use super::*;
use crate::{
    domain::{compaction::CompactionRecord, plan::TaskPlan},
    Session,
};
use axum::{http::StatusCode, response::IntoResponse, routing::post, Json, Router};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};

fn binding(user: &str) -> SessionBinding {
    SessionBinding {
        user_id: user.into(),
        environment: "test".into(),
        workspace: None,
        endpoint: "http://model.invalid/v1".into(),
        character: String::new(),
    }
}

fn history(root: &Path, endpoint: &str) -> Chronotope {
    Chronotope::new(HistorySettings {
        enabled: true,
        data_dir: Some(root.join("history")),
        mode: Some(HistoryMode::Server),
        base_url: Some(endpoint.into()),
        ..Default::default()
    })
    .unwrap()
}

fn events(history: &Chronotope, user: &str) -> Vec<Value> {
    pending_events(&history.owner_dir(user).unwrap())
        .unwrap()
        .iter()
        .map(|p| serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap())
        .collect()
}

#[test]
fn raw_text_and_full_tool_results_survive_compaction_and_reopening() {
    let root = tempfile::tempdir().unwrap();
    let h = history(root.path(), "http://127.0.0.1:9");
    let path = root.path().join("session.json");
    let original = "  前回の依頼は取り消し🙏\r\n\t次の条件で。 \n";
    let source = json!([{"role":"user","content":[{"type":"input_text","text":original}]}]);
    let runtime = json!([{"role":"user","content":"内部の継続指示"}]);
    let large = "原文を保存😀\r\n".repeat(30_000);
    let full = json!({"type":"function_call_output","call_id":"call-1","output":large});
    let id;
    {
        let mut session = Session::open(&path, binding("alice"), false).unwrap();
        id = session.data().conversation_id.clone();
        let mut store = h.wrap(&mut session).unwrap();
        store
            .begin_turn_with_source(&source, &source, &runtime, "human")
            .unwrap();
        store.record_response("r1", &[json!({"type":"function_call","call_id":"call-1","name":"echo","arguments":"{\"value\":1}"})]).unwrap();
        store
            .checkpoint_tool_result_with_raw(
                &json!({"type":"function_call_output","call_id":"call-1","output":"短縮"}),
                &full,
                &TaskPlan::default(),
            )
            .unwrap();
        store.record_runtime_input(&runtime).unwrap();
        store
            .replace_history(
                vec![json!({"role":"user","content":"要約"})],
                CompactionRecord {
                    id: "compact-1".into(),
                    before_bytes: 100,
                    after_bytes: 10,
                    before_items: 3,
                    after_items: 1,
                    archive_file: None,
                },
            )
            .unwrap();
        store.complete().unwrap();
    }
    {
        let mut session = Session::open(&path, binding("alice"), false).unwrap();
        assert_eq!(session.data().conversation_id, id);
        assert_eq!(session.data().history[0]["content"], "要約");
        let mut store = h.wrap(&mut session).unwrap();
        store
            .begin_turn_with_source(&source, &source, &json!([]), "human")
            .unwrap();
        store.complete().unwrap();
    }
    let events = events(&h, "alice");
    let humans: Vec<_> = events.iter().filter(|e| e["origin"] == "human").collect();
    assert_eq!(humans.len(), 2);
    assert!(humans.iter().all(|e| e["content"] == original));
    let tools: Vec<_> = events
        .iter()
        .filter(|e| e["kind"] == "tool_result")
        .collect();
    assert!(tools.len() > 1);
    let joined: String = tools
        .iter()
        .map(|e| e["content"].as_str().unwrap())
        .collect();
    assert_eq!(joined, large);
    assert!(tools
        .iter()
        .all(|e| e["call_id"] == "call-1" && e["status"] == "ok"));
    assert_eq!(
        tools[0]["metadata"]["content_range"]["sha256"],
        hex::encode(Sha256::digest(large.as_bytes()))
    );
    assert!(events
        .iter()
        .any(|e| e["kind"] == "summary" && e["origin"] == "model"));
    assert!(events
        .iter()
        .enumerate()
        .all(|(i, e)| e["sequence"] == i + 1));
}

#[test]
fn dropped_turn_records_unknown_outcomes_as_runtime_and_never_replays() {
    let root = tempfile::tempdir().unwrap();
    let h = history(root.path(), "http://127.0.0.1:9");
    let mut store = h.transcript_store(binding("alice"));
    {
        let mut recorded = h.wrap(store.as_mut()).unwrap();
        recorded
            .begin_turn_with_source(&json!([]), &json!([]), &json!([]), "human")
            .unwrap();
        recorded.record_response("r", &[json!({"type":"function_call","name":"side_effect","call_id":"pending","arguments":"{}"})]).unwrap();
    }
    assert_eq!(store.data().status, crate::SessionStatus::Failed);
    assert!(store.data().pending_calls().is_empty());
    let events = events(&h, "alice");
    assert!(events.iter().any(|e| e["call_id"] == "pending"
        && e["kind"] == "tool_result"
        && e["status"] == "unknown"
        && e["origin"] == "runtime"));
    assert!(!events.iter().any(|e| e["origin"] == "human"));
}

#[tokio::test]
async fn lost_ack_retries_identical_events_and_validates_every_ack() {
    let root = tempfile::tempdir().unwrap();
    let fail = Arc::new(AtomicBool::new(true));
    let writes = Arc::new(Mutex::new(Vec::<Value>::new()));
    let app = Router::new().route("/v1/write", post({
        let fail=fail.clone(); let writes=writes.clone();
        move |Json(body):Json<Value>| {
            let fail=fail.clone(); let writes=writes.clone();
            async move {
                writes.lock().unwrap().push(body.clone());
                if fail.load(Ordering::SeqCst) { return StatusCode::SERVICE_UNAVAILABLE.into_response(); }
                Json(json!({"owner":"alice","events":body["events"].as_array().unwrap().iter().map(|e|json!({"event_id":e["event_id"],"sequence":e["sequence"],"acquisition":"acq-test"})).collect::<Vec<_>>()})).into_response()
            }
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let h = history(
        root.path(),
        &format!("http://{}", listener.local_addr().unwrap()),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut store = h.transcript_store(binding("alice"));
    {
        let mut store = h.wrap(store.as_mut()).unwrap();
        let input = json!([{"role":"user","content":"  再送でも原文を保持\n"}]);
        store
            .begin_turn_with_source(&input, &input, &json!([]), "human")
            .unwrap();
        store.complete().unwrap();
    }
    assert!(h.sync("alice").await.is_err());
    assert_eq!(h.status("alice").unwrap()["pending_events"], 2);
    assert_eq!(h.status("bob").unwrap()["pending_events"], 0);
    fail.store(false, Ordering::SeqCst);
    assert_eq!(h.sync("alice").await.unwrap()["sent_events"], 2);
    assert_eq!(h.status("alice").unwrap()["pending_events"], 0);
    assert_eq!(h.sync("alice").await.unwrap()["sent_events"], 0);
    let writes = writes.lock().unwrap();
    assert_eq!(writes.len(), 2);
    assert_eq!(writes[0], writes[1]);
    server.abort();
}

#[test]
fn query_arguments_cannot_change_owner_operation_or_unbound_output_size() {
    for args in [
        json!({"owner":"bob"}),
        json!({"op":"record_event"}),
        json!({"budget_ms":999999}),
        json!({"event":"e","length":1000000}),
        json!({"event":"e","offset":-1}),
    ] {
        assert!(tools::validate_query("history_get", args).is_err());
    }
    assert!(tools::validate_query("record_event", json!({})).is_err());
    assert_eq!(
        tools::validate_query("history_get", json!({"event":"e"})).unwrap()["length"],
        4096
    );
}

#[test]
fn search_period_is_given_as_time_or_from_to_and_the_calendar_is_not_the_models() {
    let args = tools::validate_query("history_search", json!({"time":"昨日","origins":["human"]}))
        .unwrap();
    assert_eq!(args["time"], "昨日");
    for args in [
        json!({"time":"昨日","from":"2026-11-01"}),
        json!({"time":"昨日","to":"2026-11-01"}),
        json!({"time":"  "}),
        json!({"calendar":"gregorian+01:00"}),
    ] {
        assert!(tools::validate_query("history_search", args).is_err());
    }
    assert!(
        tools::validate_query("history_get", json!({"event":"e","calendar":"gregorian"})).is_err()
    );
    assert_eq!(calendar_for_offset(9 * 3600), "gregorian+09:00");
    assert_eq!(
        calendar_for_offset(-(5 * 3600 + 30 * 60)),
        "gregorian-05:30"
    );
    assert_eq!(calendar_for_offset(0), "gregorian+00:00");
}

#[tokio::test]
async fn queries_use_the_local_calendar_and_refuse_a_period_the_server_ignored() {
    let root = tempfile::tempdir().unwrap();
    let queries = Arc::new(Mutex::new(Vec::<Value>::new()));
    // 1 回目は期間を適用した応答、2 回目は time を知らない古いサーバーの応答。
    let app = Router::new().route("/v1/query", post({
        let queries = queries.clone();
        move |Json(body): Json<Value>| {
            let queries = queries.clone();
            async move {
                let first = {
                    let mut queries = queries.lock().unwrap();
                    queries.push(body.clone());
                    queries.len() == 1
                };
                let period = if first { json!({"time": body["time"], "from": "2026-11-20T00:00:00+09:00", "to": "2026-11-21T00:00:00+09:00"}) } else { Value::Null };
                Json(json!({"results": {"events": [], "period": period}, "truncated": false, "warnings": []}))
            }
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let h = history(
        root.path(),
        &format!("http://{}", listener.local_addr().unwrap()),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let found = h
        .query("alice", "history_search", json!({"time":"昨日"}))
        .await
        .unwrap();
    assert_eq!(found["results"]["period"]["time"], "昨日");
    let error = h
        .query("alice", "history_search", json!({"time":"昨日"}))
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("time による期間の指定に対応していません"),
        "{error:#}"
    );
    // 期間を指定しない検索は、古いサーバーでもそのまま使える。
    h.query("alice", "history_search", json!({"text":"歯医者"}))
        .await
        .unwrap();

    let queries = queries.lock().unwrap();
    for query in queries.iter() {
        assert_eq!(query["calendar"], local_calendar());
    }
    assert_eq!(queries[0]["time"], "昨日");
    server.abort();
}

#[tokio::test]
async fn rejected_event_is_isolated_and_the_sent_position_survives_pruning() {
    let root = tempfile::tempdir().unwrap();
    let writes = Arc::new(Mutex::new(Vec::<Value>::new()));
    // 本物と同様に、1 件でも不正なイベントを含むバッチ全体を拒否する。
    let app = Router::new().route("/v1/write", post({
        let writes = writes.clone();
        move |Json(body): Json<Value>| {
            let writes = writes.clone();
            async move {
                let events = body["events"].as_array().unwrap().clone();
                writes.lock().unwrap().push(body);
                if events.iter().any(|e| e["content"] == "bad") {
                    return StatusCode::BAD_REQUEST.into_response();
                }
                Json(json!({"owner":"alice","events":events.iter().map(|e| json!({"event_id":e["event_id"],"sequence":e["sequence"],"acquisition":"acq"})).collect::<Vec<_>>()})).into_response()
            }
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let h = history(
        root.path(),
        &format!("http://{}", listener.local_addr().unwrap()),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let turn = |store: &mut dyn ConversationStore, texts: &[&str]| {
        let mut store = h.wrap(store).unwrap();
        let input = Value::Array(
            texts
                .iter()
                .map(|t| json!({"role":"user","content":t}))
                .collect(),
        );
        store
            .begin_turn_with_source(&input, &input, &json!([]), "human")
            .unwrap();
        store.complete().unwrap();
    };
    let mut broken = h.transcript_store(binding("alice"));
    turn(broken.as_mut(), &["ok", "bad", "after"]);
    let mut healthy = h.transcript_store(binding("alice"));
    turn(healthy.as_mut(), &["fine"]);

    let error = format!("{:#}", h.sync("alice").await.unwrap_err());
    assert!(error.contains("記録順 2 "), "{error}");
    assert!(error.contains("HTTP 400"), "{error}");
    // 拒否されたイベントより前と、別の会話は送信済みになる。
    let pending = events(&h, "alice");
    assert_eq!(pending.len(), 3);
    assert!(pending
        .iter()
        .all(|e| e["conversation"] == broken.data().conversation_id));
    assert_eq!(pending[0]["content"], "bad");

    // 送信済みの原文を消しても、同じ記録順を再利用しない。
    let dir = h
        .owner_dir("alice")
        .unwrap()
        .join(&healthy.data().conversation_id);
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "json") && path.file_name().unwrap().len() == 25 {
            std::fs::remove_file(path).unwrap();
        }
    }
    turn(healthy.as_mut(), &["again"]);
    let resumed = events(&h, "alice")
        .into_iter()
        .filter(|e| e["conversation"] == healthy.data().conversation_id)
        .map(|e| e["sequence"].as_u64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(resumed, [3, 4]);
    server.abort();
}

#[test]
fn reasoning_is_not_recorded_even_through_compaction() {
    let root = tempfile::tempdir().unwrap();
    let h = history(root.path(), "http://127.0.0.1:9");
    let path = root.path().join("session.json");
    let reasoning = json!({"type":"reasoning","id":"rs_1","summary":[],"content":[{"type":"reasoning_text","text":"内部の思考"}],"encrypted_content":"opaque"});
    let mut session = Session::open(&path, binding("alice"), false).unwrap();
    let mut store = h.wrap(&mut session).unwrap();
    let input = json!([{"role":"user","content":"質問"}]);
    store
        .begin_turn_with_source(&input, &input, &json!([]), "human")
        .unwrap();
    store
        .record_response(
            "r1",
            &[
                reasoning.clone(),
                json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"回答"}]}),
            ],
        )
        .unwrap();
    store.complete().unwrap();
    store
        .replace_history(
            vec![
                reasoning,
                json!({"type":"compaction","encrypted_content":"opaque"}),
                json!({"role":"user","content":"要約"}),
            ],
            CompactionRecord {
                id: "compact-1".into(),
                before_bytes: 100,
                after_bytes: 10,
                before_items: 3,
                after_items: 1,
                archive_file: None,
            },
        )
        .unwrap();
    drop(store);

    let events = events(&h, "alice");
    assert!(events.iter().any(|e| e["content"] == "回答"));
    for event in &events {
        let text = event.to_string();
        assert!(
            !text.contains("内部の思考") && !text.contains("opaque"),
            "{text}"
        );
    }
    assert!(events
        .iter()
        .any(|e| e["kind"] == "summary" && e["content"].as_str().unwrap().contains("要約")));
    // 思考過程を除いた履歴はモデル用の履歴とは別で、実行用の履歴はそのまま残す。
    assert_eq!(session.data().history.len(), 3);
}

#[test]
fn switching_the_model_endpoint_keeps_the_raw_history_of_the_conversation() {
    let root = tempfile::tempdir().unwrap();
    let h = history(root.path(), "http://127.0.0.1:9");
    let mut session =
        Session::open(root.path().join("session.json"), binding("alice"), false).unwrap();
    drop(h.wrap(&mut session).unwrap());
    let choice = crate::domain::session::ModelChoice {
        provider: "local".into(),
        model: "qwen".into(),
        reasoning_effort: None,
    };
    h.wrap(&mut session)
        .unwrap()
        .switch_model(&choice, "http://192.168.1.10:1234/v1")
        .unwrap();
    assert_eq!(
        session.data().binding.endpoint,
        "http://192.168.1.10:1234/v1"
    );
    // The same raw history continues on the new endpoint.
    drop(h.wrap(&mut session).unwrap());
    let recorded = events(&h, "alice");
    assert!(recorded.iter().any(|event| event["content"]
        .as_str()
        .is_some_and(|text| text.contains("qwen"))));

    // Another environment is still refused for the same conversation.
    let mut copied = session.data().clone();
    copied.binding.environment = "other".into();
    let other = SessionBinding {
        environment: "other".into(),
        ..session.data().binding.clone()
    };
    drop(session);
    let path = root.path().join("other.json");
    std::fs::write(&path, serde_json::to_vec(&copied).unwrap()).unwrap();
    let mut other = Session::open(&path, other, false).unwrap();
    let error = h.wrap(&mut other).err().unwrap().to_string();
    assert!(error.contains("別のユーザー・環境"), "{error}");
}

#[test]
fn a_conversation_in_use_by_another_run_is_still_refused_after_the_retry() {
    let root = tempfile::tempdir().unwrap();
    let h = history(root.path(), "http://127.0.0.1:9");
    let mut session =
        Session::open(root.path().join("session.json"), binding("alice"), false).unwrap();
    let copied = serde_json::to_vec(session.data()).unwrap();
    let held = h.wrap(&mut session).unwrap();

    // 同じ会話を別のセッションファイルから開く、実際に同時に動いている別の実行。
    let path = root.path().join("other.json");
    std::fs::write(&path, copied).unwrap();
    let mut other = Session::open(&path, binding("alice"), false).unwrap();
    let error = format!("{:#}", h.wrap(&mut other).err().unwrap());
    assert!(error.contains("別の実行が使用中"), "{error}");

    drop(held);
    drop(h.wrap(&mut other).unwrap());
}

#[test]
fn a_lock_released_during_the_retry_is_taken_over() {
    let root = tempfile::tempdir().unwrap();
    let h = history(root.path(), "http://127.0.0.1:9");
    let mut session =
        Session::open(root.path().join("session.json"), binding("alice"), false).unwrap();
    drop(h.wrap(&mut session).unwrap());

    // 起動中の子プロセスが、解放済みのロックの記述子を exec まで持ち続けている状態の代わり。
    let lock = lock_file(
        &h.owner_dir("alice")
            .unwrap()
            .join(&session.data().conversation_id)
            .join("journal.lock"),
    )
    .unwrap();
    lock.try_lock().unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        drop(lock);
    });
    drop(h.wrap(&mut session).unwrap());
    release.join().unwrap();
}

/// Embedded, ano opens chronotope itself: what one conversation records
/// is found by a search, with no server and no port, and a second client
/// of the same directory (as ano starts again in the apps) finds it too.
#[tokio::test(flavor = "multi_thread")]
async fn the_embedded_chronotope_keeps_and_finds_the_history() {
    let root = tempfile::tempdir().unwrap();
    let client = || {
        Chronotope::new(HistorySettings {
            enabled: true,
            // Embedded, as by default.
            store_dir: Some(root.path().join("chronotope")),
            data_dir: Some(root.path().join("queue")),
            // Left from a server: not sent, so it need not be set.
            token_env: Some("ANO_TEST_UNSET_CHRONOTOPE_TOKEN".into()),
            ..Default::default()
        })
        .unwrap()
    };
    let history = client();
    let mut session =
        Session::open(root.path().join("session.json"), binding("alice"), false).unwrap();
    {
        let mut store = history.wrap(&mut session).unwrap();
        let source =
            json!([{"role":"user","content":[{"type":"input_text","text":"お茶を淹れる手順"}]}]);
        store
            .begin_turn_with_source(&source, &source, &json!([]), "human")
            .unwrap();
        store.complete().unwrap();
    }
    let found = history
        .query("alice", "history_search", json!({"text": "お茶"}))
        .await
        .unwrap();
    assert_eq!(found["local_sync"]["synchronized"], true, "{found}");
    let events = found["results"]["events"].as_array().unwrap();
    assert_eq!(events.len(), 1, "{found}");
    let again = client()
        .query("alice", "history_search", json!({"text": "お茶"}))
        .await
        .unwrap();
    assert_eq!(again["results"]["events"], found["results"]["events"]);
    // Another owner sees none of it.
    let other = client()
        .query("bob", "history_search", json!({"text": "お茶"}))
        .await
        .unwrap();
    assert!(
        other["results"]["events"].as_array().unwrap().is_empty(),
        "{other}"
    );
    assert!(root.path().join("chronotope/revisions.jsonl").exists());
}

/// Each of a user's characters recalls only what was said to it: the
/// first one keeps the user's own history, and another keeps its own.
#[tokio::test(flavor = "multi_thread")]
async fn each_character_recalls_only_its_own_conversations() {
    let root = tempfile::tempdir().unwrap();
    let history = Chronotope::new(HistorySettings {
        enabled: true,
        mode: Some(HistoryMode::Embedded),
        store_dir: Some(root.path().join("chronotope")),
        data_dir: Some(root.path().join("queue")),
        ..Default::default()
    })
    .unwrap();
    let said = [("", "お茶を淹れる手順"), ("c1", "お茶の産地の話")];
    for (character, text) in said {
        let binding = SessionBinding {
            character: character.into(),
            ..binding("alice")
        };
        let mut session = Session::open(
            root.path().join(format!("session{character}.json")),
            binding,
            false,
        )
        .unwrap();
        let mut store = history.wrap(&mut session).unwrap();
        let source = json!([{"role":"user","content":[{"type":"input_text","text":text}]}]);
        store
            .begin_turn_with_source(&source, &source, &json!([]), "human")
            .unwrap();
        store.complete().unwrap();
    }
    for (character, text) in said {
        let owner = crate::domain::session::history_owner("alice", character);
        let found = history
            .query(&owner, "history_search", json!({"text": "お茶"}))
            .await
            .unwrap();
        let events = found["results"]["events"].as_array().unwrap();
        assert_eq!(events.len(), 1, "{owner}: {found}");
        assert!(events[0].to_string().contains(text), "{owner}: {found}");
    }
    assert_eq!(
        crate::domain::session::history_owner("alice", "main"),
        "alice"
    );
}

/// A chronotope server listening at `address`, over an empty store.
async fn serve_chronotope(address: &str) -> tokio::task::JoinHandle<()> {
    let kb = chronotope_engine::KnowledgeBase::in_memory(Default::default());
    let shared: chronotope_server::http::Shared = Arc::new(parking_lot::RwLock::new(kb));
    let app = chronotope_server::http::router(shared, 1024 * 1024);
    let listener = tokio::net::TcpListener::bind(address).await.unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() })
}

/// An address nothing listens at yet.
async fn unused_address() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap().to_string()
}

/// The history of a device that keeps it in `root`, in step with `server`.
fn device(root: &Path, server: Option<&str>) -> Chronotope {
    Chronotope::new(HistorySettings {
        enabled: true,
        base_url: server.map(|address| format!("http://{address}")),
        store_dir: Some(root.join("chronotope")),
        data_dir: Some(root.join("queue")),
        ..Default::default()
    })
    .unwrap()
}

fn say(history: &Chronotope, session: &mut Session, text: &str) {
    let mut store = history.wrap(session).unwrap();
    let input = json!([{"role":"user","content":text}]);
    store
        .begin_turn_with_source(&input, &input, &json!([]), "human")
        .unwrap();
    store.complete().unwrap();
}

async fn recalled(history: &Chronotope, text: &str) -> (usize, Value) {
    let found = history
        .query("alice", "history_search", json!({"text": text}))
        .await
        .unwrap();
    let events = found["results"]["events"].as_array().unwrap().len();
    (events, found["local_sync"].clone())
}

/// Offline, a device goes on with its own history; once the server is
/// there, what each device recorded reaches the others.
#[tokio::test(flavor = "multi_thread")]
async fn devices_keep_their_history_offline_and_exchange_it_through_the_server() {
    let root = tempfile::tempdir().unwrap();
    let address = unused_address().await;
    let phone = device(&root.path().join("phone"), Some(&address));
    let mut session =
        Session::open(root.path().join("phone.json"), binding("alice"), false).unwrap();
    say(&phone, &mut session, "お茶を淹れる手順");
    phone.sync_recorded("alice").await;
    let (events, status) = recalled(&phone, "お茶").await;
    assert_eq!(events, 1);
    assert_eq!(status["synchronized"], true, "{status}");
    assert_eq!(status["server"]["synced_at"], Value::Null);
    assert!(status["server"]["error"].is_string() && status["server"]["warning"].is_string());
    // Asked to synchronize, it says why it cannot.
    assert!(phone.sync("alice").await.is_err());

    let server = serve_chronotope(&address).await;
    let sent = phone.sync("alice").await.unwrap();
    assert_eq!(sent["server"]["sent_events"], 2, "{sent}");
    assert_eq!(sent["server"]["error"], Value::Null, "{sent}");

    // Another device finds it without having been told of the conversation.
    let pad = device(&root.path().join("pad"), Some(&address));
    let (events, status) = recalled(&pad, "お茶").await;
    assert_eq!(events, 1, "{status}");
    assert!(status["server"]["synced_at"].is_string(), "{status}");
    assert!(status["server"].get("warning").is_none(), "{status}");
    let mut other = Session::open(root.path().join("pad.json"), binding("alice"), false).unwrap();
    say(&pad, &mut other, "お茶の産地の話");
    pad.sync_recorded("alice").await;
    assert_eq!(
        phone.sync("alice").await.unwrap()["server"]["received_events"],
        2
    );

    // The server gone again, both keep all of it.
    server.abort();
    for history in [&phone, &pad] {
        assert_eq!(recalled(history, "お茶").await.0, 2);
    }
    // Another user's history stays out of it.
    let bob = phone
        .query("bob", "history_search", json!({"text": "お茶"}))
        .await
        .unwrap();
    assert!(bob["results"]["events"].as_array().unwrap().is_empty());
}

/// While it is used, the history is kept in step by itself: at the start,
/// that of the users and of every owner recorded before.
#[tokio::test(flavor = "multi_thread")]
async fn the_history_is_synchronized_without_a_run_or_a_search() {
    let root = tempfile::tempdir().unwrap();
    let address = unused_address().await;
    let _server = serve_chronotope(&address).await;
    let mut session =
        Session::open(root.path().join("session.json"), binding("alice"), false).unwrap();
    let before = device(root.path(), Some(&address));
    say(&before, &mut session, "お茶を淹れる手順");
    before.sync_queue("alice").await.unwrap();
    drop(before);

    let settings = device(root.path(), Some(&address)).settings.clone();
    let history =
        Chronotope::from_settings(&settings, vec!["default".into()], &ToolRegistry::new())
            .unwrap()
            .unwrap();
    for user in ["alice", "default"] {
        let started = std::time::Instant::now();
        while history.status(user).unwrap()["server"]["synced_at"].is_null() {
            assert!(started.elapsed() < Duration::from_secs(10), "{user}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    let pad = device(&root.path().join("pad"), Some(&address));
    assert_eq!(recalled(&pad, "お茶").await.0, 1);
}

/// A conversation that goes on after the server's address changed, or after
/// the history was kept only on a server, continues its sequence: the store
/// takes no two events at one place of a conversation.
#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_goes_on_when_the_server_changes() {
    let root = tempfile::tempdir().unwrap();
    let mut session =
        Session::open(root.path().join("session.json"), binding("alice"), false).unwrap();
    let (first, second) = (unused_address().await, unused_address().await);
    for (turn, server) in [None, Some(&first), Some(&second), Some(&first), None]
        .into_iter()
        .enumerate()
    {
        let history = device(root.path(), server.map(String::as_str));
        say(&history, &mut session, &format!("お茶の話 {turn}"));
        let sent = history.sync_queue("alice").await.unwrap();
        assert_eq!(sent["sent_events"], 2, "{turn}");
        let (events, status) = recalled(&history, "お茶").await;
        assert_eq!((events, &status["synchronized"]), (turn + 1, &json!(true)));
    }
    let history = device(root.path(), None);
    let kept = history
        .query("alice", "history_conversations", json!({}))
        .await
        .unwrap();
    let conversation = &kept["results"]["conversations"][0];
    assert_eq!(conversation["events"], 10, "{kept}");
    assert_eq!(conversation["missing_sequences"], 0, "{kept}");
}

/// chronotope ignores a delegation it cannot read and answers for ano
/// itself, where the histories of such users would mix.
#[tokio::test(flavor = "multi_thread")]
async fn a_user_chronotope_cannot_read_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let address = unused_address().await;
    let _server = serve_chronotope(&address).await;
    let history = device(root.path(), Some(&address));
    let mut session =
        Session::open(root.path().join("session.json"), binding("太郎"), false).unwrap();
    say(&history, &mut session, "お茶を淹れる手順");
    assert!(history.sync("太郎").await.is_err());
    for user in ["花子", "太郎"] {
        let found = history.query(user, "history_search", json!({"text": "お茶"}));
        assert!(found.await.is_err());
    }
    let ano = history.query("ano", "history_search", json!({"text": "お茶"}));
    let ano = ano.await.unwrap();
    assert!(ano["results"]["events"].as_array().unwrap().is_empty());
    assert_eq!(history.status("太郎").unwrap()["pending_events"], 2);
}

/// A server too slow for a search to wait for is told of in the result.
#[tokio::test(flavor = "multi_thread")]
async fn a_search_says_that_the_server_did_not_answer_in_time() {
    let root = tempfile::tempdir().unwrap();
    // Takes the connection, and says nothing.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut settings = device(
        root.path(),
        Some(&listener.local_addr().unwrap().to_string()),
    )
    .settings
    .clone();
    settings.timeout_secs = 1;
    let history = Chronotope::new(settings).unwrap();
    let (_, status) = recalled(&history, "お茶").await;
    assert_eq!(status["server"]["error"], Value::Null, "{status}");
    assert!(status["server"]["warning"].is_string(), "{status}");
}

/// An event the server refuses is counted even when the synchronization
/// fails after it, since it is not sent again.
#[tokio::test(flavor = "multi_thread")]
async fn a_skipped_event_is_counted_when_the_rest_fails() {
    let root = tempfile::tempdir().unwrap();
    let address = unused_address().await;
    let app = Router::new().route(
        "/v1/{path}",
        post(|Json(body): Json<Value>| async move {
            let results = match body["op"].as_str().unwrap() {
                "history_changes" if body["cursor"].is_null() => {
                    json!({"owner":"alice","events":["e1"],"cursor":"0:a","has_more":true})
                }
                "history_export" => {
                    json!({"owner":"alice","events":[],"withheld":[{"event_id":"e1","reason":"content is encrypted"}],"next":null})
                }
                _ => return Err(StatusCode::INTERNAL_SERVER_ERROR),
            };
            Ok(Json(json!({"results": results})))
        }),
    );
    let listener = tokio::net::TcpListener::bind(&address).await.unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let history = device(root.path(), Some(&address));
    for _ in 0..2 {
        assert!(history.sync("alice").await.is_err());
        let status = history.status("alice").unwrap();
        assert_eq!(status["server"]["skipped_events"], 1, "{status}");
    }
}

/// Without the token the server asks for, the history is still kept here.
#[tokio::test(flavor = "multi_thread")]
async fn a_missing_token_only_stops_the_synchronization() {
    let root = tempfile::tempdir().unwrap();
    let mut settings = device(root.path(), Some("127.0.0.1:9")).settings.clone();
    settings.token_env = Some("ANO_TEST_UNSET_CHRONOTOPE_TOKEN".into());
    let history = Chronotope::new(settings.clone()).unwrap();
    let mut session =
        Session::open(root.path().join("session.json"), binding("alice"), false).unwrap();
    say(&history, &mut session, "お茶を淹れる手順");
    let (events, status) = recalled(&history, "お茶").await;
    assert_eq!(events, 1);
    let error = status["server"]["error"].as_str().unwrap();
    assert!(error.contains("ANO_TEST_UNSET_CHRONOTOPE_TOKEN"), "{error}");
    // Kept only on the server, there is no history without it.
    settings.mode = Some(HistoryMode::Server);
    assert!(Chronotope::new(settings).is_err());
}

#[test]
fn the_history_is_kept_here_by_default_and_on_the_server_when_chosen() {
    let settings = |text: &str| toml::from_str::<HistorySettings>(text).unwrap();
    assert!(settings("").embedded());
    assert!(settings("base_url = 'http://192.0.2.1:7878/'").embedded());
    let server = settings("mode = 'server'");
    assert!(!server.embedded());
    assert_eq!(server.server_url(), "http://127.0.0.1:7878");
    assert!(settings("base_url = 'ftp://192.0.2.1'").validate().is_err());
}

/// Record a turn of `binding` that says `text`, as the run a sub-agent was
/// started from when `parent` names one, and return the conversation's id.
fn say_new(h: &Chronotope, binding: SessionBinding, parent: Option<&str>, text: &str) -> String {
    let mut store = h.transcript_store(binding);
    say_in(h, store.as_mut(), parent, text);
    store.data().conversation_id.clone()
}

fn say_in(h: &Chronotope, store: &mut dyn ConversationStore, parent: Option<&str>, text: &str) {
    let mut recorded = h.wrap(store).unwrap();
    recorded.set_history_parent(parent, Some("call-1"));
    let input = json!([{"role":"user","content":text}]);
    recorded
        .begin_turn_with_source(&input, &input, &json!([]), "human")
        .unwrap();
    recorded.complete().unwrap();
}

/// The texts under `dir`, wherever they are.
fn files_containing(dir: &Path, text: &str) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .map(|path| match path.is_dir() {
            true => files_containing(&path, text),
            false => String::from_utf8_lossy(&std::fs::read(&path).unwrap())
                .contains(text)
                .into(),
        })
        .sum()
}

fn embedded_history(root: &Path) -> Chronotope {
    Chronotope::new(HistorySettings {
        enabled: true,
        store_dir: Some(root.join("chronotope")),
        data_dir: Some(root.join("history")),
        ..Default::default()
    })
    .unwrap()
}

/// Deleted, a conversation is gone from the queue and from chronotope with
/// those of its sub-agents and what an earlier character recorded of it,
/// and nothing else is.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_conversation_leaves_nothing_in_the_queue_or_in_chronotope() {
    let root = tempfile::tempdir().unwrap();
    let h = embedded_history(root.path());
    let mira = SessionBinding {
        character: "c1".into(),
        ..binding("alice")
    };
    // The session started with another character, which was deleted since.
    let path = root.path().join("session.json");
    let mut session = Session::open(&path, mira, false).unwrap();
    let id = session.data().conversation_id.clone();
    say_in(&h, &mut session, None, "秘密の相談の始まり");
    drop(session);
    let mut session = Session::open_as_character(&path, &binding("alice"), false).unwrap();
    assert_eq!(session.data().conversation_id, id);
    say_in(&h, &mut session, None, "秘密の相談の続き");
    let child = say_new(&h, binding("alice"), Some(&id), "秘密の下調べ");
    say_new(&h, binding("alice"), Some(&child), "秘密の下調べの下調べ");
    let kept = say_new(&h, binding("alice"), None, "残す相談");
    let foreign = say_new(&h, binding("bob"), None, "別の人の秘密");
    for owner in ["alice", "alice#c1", "bob"] {
        h.sync(owner).await.unwrap();
    }
    assert!(files_containing(&root.path().join("chronotope/objects"), "秘密") >= 5);

    let owners = h.mark_erased("alice", "alice", &id).unwrap();
    assert_eq!(owners, ["alice", "alice#c1"]);
    // The texts kept here are gone at once.
    assert_eq!(files_containing(&root.path().join("history"), "秘密"), 1);
    assert_eq!(h.status("alice").unwrap()["pending_erasures"], 3);
    for owner in &owners {
        h.send_erased(owner).await.unwrap();
        let status = h.status(owner).unwrap();
        assert_eq!(status["pending_erasures"], 0);
        assert_eq!(status["synchronized"], true);
        let found = h
            .query(owner, "history_search", json!({"text": "秘密"}))
            .await
            .unwrap();
        assert_eq!(found["results"]["events"], json!([]), "{found}");
    }
    // Only another user's is left, whose conversation cannot be deleted by naming it.
    let objects = root.path().join("chronotope/objects");
    assert_eq!(files_containing(&objects, "秘密"), 1);
    for owner in h.mark_erased("alice", "alice", &foreign).unwrap() {
        h.send_erased(&owner).await.unwrap();
    }
    assert_eq!(files_containing(&objects, "秘密"), 1);
    let left = h
        .query("alice", "history_conversations", json!({}))
        .await
        .unwrap();
    let left = left["results"]["conversations"].as_array().unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0]["conversation"], json!(kept));
}

/// While the server cannot be reached, a deleted conversation is gone from
/// this device and is not continued, and the next sync that reaches the
/// server deletes it there, for every other device.
#[tokio::test(flavor = "multi_thread")]
async fn a_deletion_reaches_the_server_once_it_is_there() {
    let root = tempfile::tempdir().unwrap();
    let address = unused_address().await;
    let phone = device(&root.path().join("phone"), Some(&address));
    let path = root.path().join("session.json");
    let mut session = Session::open(&path, binding("alice"), false).unwrap();
    let id = session.data().conversation_id.clone();
    let server = serve_chronotope(&address).await;
    say(&phone, &mut session, "お茶の秘密");
    let kept = say_new(&phone, binding("alice"), None, "お茶の産地");
    phone.sync("alice").await.unwrap();
    say(&phone, &mut session, "まだ送っていないお茶の秘密");
    server.abort();
    let _ = server.await;

    phone.mark_erased("alice", "alice", &id).unwrap();
    let error = format!("{:#}", phone.send_erased("alice").await.unwrap_err());
    assert!(error.contains("サーバーの会話"), "{error}");
    assert_eq!(recalled(&phone, "秘密").await.0, 0);
    assert_eq!(files_containing(&root.path().join("phone"), "秘密"), 0);
    let status = phone.status("alice").unwrap();
    assert_eq!(status["pending_events"], 0);
    assert_eq!(status["pending_erasures"], 1);
    assert_eq!(status["synchronized"], false);
    assert!(phone.wrap(&mut session).is_err());

    // Another device still has it, and a server that lost its data gets it back from there.
    let pad = device(&root.path().join("pad"), Some(&address));
    let copied = root.path().join("pad.json");
    std::fs::copy(&path, &copied).unwrap();
    let mut copy = Session::open(&copied, binding("alice"), false).unwrap();
    say(&pad, &mut copy, "お茶の秘密");
    let _server = serve_chronotope(&address).await;
    pad.sync("alice").await.unwrap();
    assert_eq!(on_server(&pad, "秘密").await, 1);
    phone.sync("alice").await.unwrap();
    assert_eq!(phone.status("alice").unwrap()["synchronized"], true);
    assert_eq!(on_server(&pad, "秘密").await, 0);
    assert_eq!(recalled(&phone, "秘密").await.0, 0);
    // chronotope takes no more of it, so it is not recorded here either, and
    // nothing is left that could never be sent.
    assert!(phone.wrap(&mut session).is_err());
    say(&pad, &mut copy, "お茶の秘密の続き");
    pad.sync("alice").await.unwrap();
    assert_eq!(on_server(&pad, "秘密").await, 0);
    let left = phone
        .query("alice", "history_conversations", json!({}))
        .await
        .unwrap();
    let left = left["results"]["conversations"].as_array().unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0]["conversation"], json!(kept));
}

/// How many of alice's events on the server say `text`.
async fn on_server(h: &Chronotope, text: &str) -> usize {
    let found = h
        .post_server(
            "alice",
            "query",
            &json!({"op":"history_search","text":text,"budget_ms":1000}),
            None,
        )
        .await
        .unwrap();
    found["results"]["events"].as_array().unwrap().len()
}

/// Kept only on the server, a conversation deleted while it is not there is
/// deleted by the next sync too.
#[tokio::test(flavor = "multi_thread")]
async fn a_history_only_on_the_server_is_deleted_by_the_next_sync() {
    let root = tempfile::tempdir().unwrap();
    let address = unused_address().await;
    let h = history(root.path(), &format!("http://{address}"));
    let id = say_new(&h, binding("alice"), None, "秘密");
    h.mark_erased("alice", "alice", &id).unwrap();
    assert!(h.send_erased("alice").await.is_err());
    assert!(h.sync("alice").await.is_err());
    assert_eq!(files_containing(root.path(), "秘密"), 0);
    let _server = serve_chronotope(&address).await;
    assert_eq!(h.sync("alice").await.unwrap()["sent_events"], 0);
    assert_eq!(h.status("alice").unwrap()["synchronized"], true);
}

/// The text kept where the queue was before the server changed is deleted
/// too, and the conversation is not continued under either server.
#[tokio::test(flavor = "multi_thread")]
async fn a_deletion_covers_what_was_recorded_before_the_server_changed() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("session.json");
    let mut session = Session::open(&path, binding("alice"), false).unwrap();
    let id = session.data().conversation_id.clone();
    let before = device(root.path(), None);
    say(&before, &mut session, "秘密の始まり");
    say_new(&before, binding("alice"), Some(&id), "秘密の下調べ");
    before.sync("alice").await.unwrap();
    let now = device(root.path(), Some("127.0.0.1:9"));
    say(&now, &mut session, "秘密の続き");
    now.sync_queue("alice").await.unwrap();

    assert_eq!(now.mark_erased("alice", "alice", &id).unwrap(), ["alice"]);
    assert!(now.send_erased("alice").await.is_err());
    assert_eq!(files_containing(&root.path().join("queue"), "秘密"), 0);
    let objects = root.path().join("chronotope/objects");
    assert_eq!(files_containing(&objects, "秘密"), 0);
    for history in [&now, &before, &device(root.path(), Some("127.0.0.1:10"))] {
        assert!(history.wrap(&mut session).is_err());
    }
    before.sync("alice").await.unwrap();
    assert_eq!(before.status("alice").unwrap()["synchronized"], true);
}

/// A chronotope that does not know the deletion is said to be old, and the
/// other conversations are still sent to it.
#[tokio::test]
async fn an_old_chronotope_is_named_and_still_receives_the_other_conversations() {
    let root = tempfile::tempdir().unwrap();
    let app = Router::new().route(
        "/v1/write",
        post(|Json(body): Json<Value>| async move {
            if body["op"] != "record_events" {
                return StatusCode::BAD_REQUEST.into_response();
            }
            let events: Vec<Value> = body["events"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| json!({"event_id":e["event_id"],"sequence":e["sequence"],"acquisition":"acq"}))
                .collect();
            Json(json!({"owner":"alice","events":events})).into_response()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let h = history(
        root.path(),
        &format!("http://{}", listener.local_addr().unwrap()),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let id = say_new(&h, binding("alice"), None, "消す");
    say_new(&h, binding("alice"), None, "残す");
    h.mark_erased("alice", "alice", &id).unwrap();
    let error = format!("{:#}", h.send_erased("alice").await.unwrap_err());
    assert!(error.contains("会話の削除に対応していません"), "{error}");
    let error = format!("{:#}", h.sync("alice").await.unwrap_err());
    assert!(error.contains("2 件を送信しました"), "{error}");
    let status = h.status("alice").unwrap();
    assert_eq!(status["pending_events"], 0);
    assert_eq!(status["pending_erasures"], 1);
    server.abort();
}
