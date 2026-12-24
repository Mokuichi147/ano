//! Sessions on another device: two servers, one asking the other.

use super::*;

/// The path of `path` on the device `id`, as the page asks its own server.
fn on(id: &str, path: &str) -> String {
    format!("/api/devices/{id}/api/{path}")
}

pub(super) async fn read(response: reqwest::Response) -> (StatusCode, Value) {
    let status = response.status();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

pub(super) async fn get(server: &Server, path: &str) -> (StatusCode, Value) {
    read(
        server
            .request(reqwest::Method::GET, path)
            .send()
            .await
            .unwrap(),
    )
    .await
}

pub(super) async fn register(server: &Server, url: &str) -> (StatusCode, Value) {
    read(server.post("/api/devices", json!({ "url": url })).await).await
}

/// A server that answers as a new enough ano does, to those with `token`.
pub(super) async fn stub(token: &'static str) -> String {
    let app = Router::new().route(
        "/api/options",
        axum::routing::get(move |headers: axum::http::HeaderMap| async move {
            let sent = headers.get("authorization");
            if sent.is_none_or(|sent| sent != format!("Bearer {token}").as_str()) {
                return (StatusCode::UNAUTHORIZED, Json(Value::Null));
            }
            let options = json!({"instance": "stub", "name": "Stub", "can_choose_folders": true});
            (StatusCode::OK, Json(options))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

/// The next event of `stream` of one of `kinds`.
async fn next_event(
    stream: &mut (impl futures::Stream<Item = reqwest::Result<axum::body::Bytes>> + Unpin),
    seen: &mut String,
    kind: &str,
) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !seen.contains(&format!("\"type\":\"{kind}\"")) {
            let bytes = stream.next().await.expect("the stream goes on").unwrap();
            seen.push_str(&String::from_utf8_lossy(&bytes));
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {kind} in {seen}"));
}

#[tokio::test]
async fn a_device_is_registered_with_its_token_and_changed() {
    let server = Server::start("http://127.0.0.1:9/v1").await;
    let stub = stub("t0ken").await;

    // A wrong token, nobody there, this server itself, and not an ano.
    let (status, refused) = register(&server, &format!("{stub}/?token=wrong")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(refused["error"].as_str().unwrap().contains("トークン"));
    let (status, refused) = register(&server, "http://127.0.0.1:9").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(refused["error"]
        .as_str()
        .unwrap()
        .contains("接続できません"));
    let (_, refused) = register(&server, &server.url).await;
    assert!(refused["error"].as_str().unwrap().contains("このデバイス"));
    let (_, refused) = register(&server, &fake_api(Arc::new(Notify::new())).await).await;
    assert!(refused["error"]
        .as_str()
        .unwrap()
        .contains("ではありません"));
    assert_eq!(get(&server, "/api/devices").await.1, json!([]));

    let (status, added) = register(&server, &format!("{stub}/?token=t0ken")).await;
    assert_eq!(status, StatusCode::CREATED);
    let id = added["id"].as_str().unwrap().to_string();
    // Without the token, which the page need not know.
    let shown = json!({"id": id, "name": "Stub", "url": stub, "share": true});
    assert_eq!(added, shown);
    assert_eq!(get(&server, "/api/devices").await.1, json!([shown]));
    let (status, options) = get(&server, &on(&id, "options")).await;
    assert_eq!(
        (status, &options["instance"]),
        (StatusCode::OK, &json!("stub"))
    );

    let change = async |body: Value| {
        let path = format!("/api/devices/{id}");
        let request = server.request(reqwest::Method::PUT, &path).json(&body);
        read(request.send().await.unwrap()).await
    };
    assert_eq!(change(json!({"name": "Mac"})).await.1["name"], "Mac");
    assert_eq!(
        change(json!({"name": " "})).await.0,
        StatusCode::BAD_REQUEST
    );
    // The same address keeps its token; another one is not sent it.
    assert_eq!(change(json!({"url": stub})).await.0, StatusCode::OK);
    let other = super::devices::stub("t0ken").await;
    assert_eq!(
        change(json!({"url": other})).await.0,
        StatusCode::BAD_REQUEST
    );

    let path = format!("/api/devices/{id}");
    for expected in [StatusCode::NO_CONTENT, StatusCode::NOT_FOUND] {
        let removed = server.request(reqwest::Method::DELETE, &path);
        assert_eq!(removed.send().await.unwrap().status(), expected);
    }
    let (status, _) = get(&server, &on(&id, "options")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_session_on_another_device_runs_there() {
    let hanging = Arc::new(Notify::new());
    let remote = Server::start(&fake_api(Arc::clone(&hanging)).await).await;
    let server = Server::start("http://127.0.0.1:9/v1").await;
    let (_, device) = register(&server, &remote.url).await;
    let id = device["id"].as_str().unwrap().to_string();

    let made = json!({"path": "", "name": "project"});
    let (status, _) = read(server.post(&on(&id, "folders"), made).await).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(remote._workspace.path().join("project").is_dir());
    let (_, folders) = get(&server, &on(&id, "folders?path=")).await;
    assert_eq!(folders["folders"][0]["name"], "project");
    let created = server
        .post(&on(&id, "sessions"), json!({"workspace": "project"}))
        .await;
    let (status, session) = read(created).await;
    assert_eq!(status, StatusCode::CREATED);
    let session = session["id"].as_str().unwrap().to_string();
    assert!(remote.state.session(&session).is_some());
    assert!(server.state.sessions().is_empty());
    assert_eq!(get(&server, "/api/sessions").await.1, json!([]));
    let (_, listed) = get(&server, &on(&id, "sessions")).await;
    assert_eq!(listed[0]["id"], json!(session));

    // Its events come as they happen.
    let events = server
        .request(
            reqwest::Method::GET,
            &on(&id, &format!("sessions/{session}/events")),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(events.headers()["content-type"], "text/event-stream");
    let mut stream = Box::pin(events.bytes_stream());
    let mut seen = String::new();
    next_event(&mut stream, &mut seen, "device_reachable").await;
    let sent = server
        .post(
            &on(&id, &format!("sessions/{session}/messages")),
            json!({"text": "hello"}),
        )
        .await;
    assert_eq!(sent.status(), StatusCode::ACCEPTED);
    next_event(&mut stream, &mut seen, "turn_finished").await;
    assert!(seen.contains("**done**"), "{seen}");

    // Following again goes on after the last event.
    let again = server
        .request(
            reqwest::Method::GET,
            &on(&id, &format!("sessions/{session}/events")),
        )
        .header("last-event-id", format!("{}-2", remote.state.instance))
        .send()
        .await
        .unwrap();
    let mut again = Box::pin(again.bytes_stream());
    let mut rest = String::new();
    next_event(&mut again, &mut rest, "turn_finished").await;
    assert!(!rest.contains("user_message"), "{rest}");

    // What goes wrong there is told as it is.
    let (status, _) = get(&server, &on(&id, "sessions/none/events")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Its settings are not to be reached from here, nor other paths by an id.
    for path in ["settings", "sessions/..%2F..%2Fsettings", "sessions/%2E%2E"] {
        let (status, _) = get(&server, &on(&id, path)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }

    // This server stopping ends the streams it hands on, so it can stop.
    close_sessions(&server.state).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while stream.next().await.is_some() {}
    })
    .await
    .expect("the stream ended");
    assert!(remote.state.session(&session).is_some());
}

#[tokio::test]
async fn a_device_out_of_reach_is_not_a_session_that_is_gone() {
    let server = Server::start("http://127.0.0.1:9/v1").await;
    let store = DeviceStore::new(server._workspace.path().join("devices"));
    let address = crate::infrastructure::devices::Address::parse("http://127.0.0.1:9").unwrap();
    let device = store.add("default", "Mac".into(), true, address).unwrap();
    let (status, answer) = get(&server, &on(&device.id, "sessions")).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(answer["unreachable"], true);
    assert!(answer["error"]
        .as_str()
        .unwrap()
        .starts_with("Mac に接続できません"));

    // The page keeps following, and goes on where it was.
    let events = server
        .request(reqwest::Method::GET, &on(&device.id, "sessions/a/events"))
        .send()
        .await
        .unwrap();
    assert_eq!(events.status(), StatusCode::OK);
    let text = events.text().await.unwrap();
    assert!(text.starts_with("retry: "), "{text}");
    assert!(text.contains("device_unreachable"), "{text}");

    // A token that is no longer taken does not have the page sign in here.
    let stub = stub("new").await;
    let address = crate::infrastructure::devices::Address::parse(&format!("{stub}/?token=old"));
    let device = store
        .add("default", "Old".into(), true, address.unwrap())
        .unwrap();
    let (status, answer) = get(&server, &on(&device.id, "options")).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(answer["error"].as_str().unwrap().contains("トークン"));
}

/// A page that followed the log of the server before a restart gets the
/// whole of the new one, whose numbers start over, and hears that nothing
/// runs any more.
#[tokio::test]
async fn a_page_starts_over_after_the_server_restarted() {
    let server = Server::start("http://127.0.0.1:9/v1").await;
    let created = server.post("/api/sessions", json!({})).await;
    let (_, session) = read(created).await;
    let id = session["id"].as_str().unwrap();
    let session = server.state.session(id).unwrap();
    for text in ["one", "two"] {
        session
            .log
            .push(super::super::events::UiEvent::message(text.into()));
    }
    for last in ["before-1", "1"] {
        let events = server
            .request(reqwest::Method::GET, &format!("/api/sessions/{id}/events"))
            .header("last-event-id", last)
            .send()
            .await
            .unwrap();
        let mut stream = Box::pin(events.bytes_stream());
        let mut seen = String::new();
        next_event(&mut stream, &mut seen, "message").await;
        assert!(seen.contains(r#""type":"reset""#), "{seen}");
        assert!(seen.contains(r#""running":false"#), "{seen}");
        assert!(seen.contains("one"), "{seen}");
    }
}

/// What stands before an ano that is not running answers in its place.
#[tokio::test]
async fn a_proxy_without_its_ano_is_not_a_session_that_is_gone() {
    let server = Server::start("http://127.0.0.1:9/v1").await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let proxy = axum::Router::new().fallback(|| async { StatusCode::BAD_GATEWAY });
    tokio::spawn(async move { axum::serve(listener, proxy).await });
    let store = DeviceStore::new(server._workspace.path().join("devices"));
    let address = crate::infrastructure::devices::Address::parse(&url).unwrap();
    let device = store.add("default", "Mac".into(), true, address).unwrap();
    let events = server
        .request(reqwest::Method::GET, &on(&device.id, "sessions/a/events"))
        .send()
        .await
        .unwrap();
    assert_eq!(events.status(), StatusCode::OK);
    let text = events.text().await.unwrap();
    assert!(text.contains("device_unreachable"), "{text}");
}
