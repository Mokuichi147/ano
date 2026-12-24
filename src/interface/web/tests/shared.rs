//! Settings that two devices have in common: two servers, each with its own
//! config file, one of which registered the other.

use super::{
    devices::{get, read, register},
    *,
};
use crate::infrastructure::character::CharacterStore;

const LAN: &str =
    "[agent]\nmodel = 'qwen'\n[providers.lan]\nbase_url = 'http://192.168.1.10:1234/v1'\napi_key_env = 'ANO_TEST_NOT_SET'\n[models.qwen]\nprovider = 'lan'\n";

/// A server with `config` in its file, and a character named `character`.
async fn start(config: &str, character: &str) -> Server {
    let folder = tempfile::tempdir().unwrap().keep();
    let store = Arc::new(CharacterStore::new(&folder));
    let character = crate::domain::character::Character::new(character, "", "").unwrap();
    store.save("default", &character).unwrap();
    let server = Server::start_with("http://127.0.0.1:9/v1", None, |harness| {
        harness.character = Some(store);
    })
    .await;
    let path = &server.state.config_path;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, config).unwrap();
    server
}

fn file(server: &Server) -> String {
    std::fs::read_to_string(&server.state.config_path).unwrap()
}

fn character(server: &Server) -> String {
    let store = server.state.harness.character.as_ref().unwrap();
    store.read("default").unwrap().unwrap().name
}

async fn share(server: &Server, id: &str, body: Value) -> (StatusCode, Value) {
    read(server.post(&format!("/api/devices/{id}/share"), body).await).await
}

fn restarting(server: &Server) -> bool {
    server
        .state
        .restarting
        .load(std::sync::atomic::Ordering::SeqCst)
}

async fn restarted(server: &Server) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !restarting(server) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("it restarts");
}

#[tokio::test]
async fn a_key_in_a_url_is_not_sent_and_the_page_is_told() {
    let mac = start(LAN, "Mira").await;
    let phone = start(
        "[[mcp_servers]]\nlabel = 'web'\nurl = 'https://example.com/mcp?apiKey=abc'\n",
        "Mira",
    )
    .await;
    let (_, device) = register(&phone, &mac.url).await;
    let id = device["id"].as_str().unwrap();
    let (_, done) = share(&phone, id, json!({})).await;
    assert_eq!(done["status"], "shared", "{done}");
    assert_eq!(done["keys_in_urls"], json!(["MCP サーバー「web」"]));
    assert!(!file(&mac).contains("mcp_servers"), "{}", file(&mac));
    let (_, read) = get(&phone, "/api/shared-settings").await;
    assert!(!read.to_string().contains("apiKey"), "{read}");
}

#[tokio::test]
async fn both_devices_get_what_either_has() {
    let mac = start(LAN, "Mira").await;
    let phone = start("[agent]\nmax_tool_rounds = 9\n", "Mira").await;
    let (_, device) = register(&phone, &mac.url).await;
    assert_eq!(device["share"], true);
    let id = device["id"].as_str().unwrap();

    let (status, done) = share(&phone, id, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["status"], "shared");
    assert_eq!(done["changed_here"], true);
    assert_eq!(done["restarts_there"], true);
    // A key is not sent along: whoever is missing one is told.
    assert_eq!(done["unset_there"], json!(["ANO_TEST_NOT_SET"]));
    assert!(file(&phone).contains("192.168.1.10"), "{}", file(&phone));
    assert!(file(&mac).contains("max_tool_rounds = 9"), "{}", file(&mac));
    // Only the other one starts again by itself; the page here asks first.
    restarted(&mac).await;
    assert!(!restarting(&phone));

    let (_, again) = share(&phone, id, json!({})).await;
    assert_eq!(again["changed_here"], false);
    assert_eq!(again["restarts_there"], false);

    // A character changed there comes over, without a restart.
    let renamed = json!({"name": "Rin"});
    let request = mac.request(reqwest::Method::PUT, "/api/characters/main");
    request.json(&renamed).send().await.unwrap();
    let (_, done) = share(&phone, id, json!({})).await;
    assert_eq!(done["changed_here"], false);
    assert_eq!(character(&phone), "Rin");
}

#[tokio::test]
async fn nothing_changes_until_the_user_says_which_counts() {
    let mac = start(LAN, "Mira").await;
    let phone = start(&LAN.replace(".10:", ".20:"), "Rin").await;
    let (_, device) = register(&phone, &mac.url).await;
    let id = device["id"].as_str().unwrap();
    let before = (file(&phone), file(&mac));
    let (_, asked) = share(&phone, id, json!({})).await;
    assert_eq!(asked["status"], "differ");
    assert_eq!(
        asked["differ"],
        json!(["キャラクター「Rin」", "接続先「lan」"])
    );
    assert_eq!((file(&phone), file(&mac)), before);

    let (_, done) = share(&phone, id, json!({"prefer": "there"})).await;
    assert_eq!(done["status"], "shared", "{done}");
    assert_eq!(done["restarts_there"], false);
    assert!(file(&phone).contains(".10:"), "{}", file(&phone));
    assert_eq!(file(&mac), before.1);
    assert_eq!(character(&phone), "Mira");
    // What it was is kept beside it.
    let folder = phone.state.config_path.parent().unwrap();
    let kept = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().contains("before-sharing"))
        .expect("a backup");
    assert_eq!(std::fs::read_to_string(kept).unwrap(), before.0);
}

#[tokio::test]
async fn a_restart_waits_for_the_turn_that_runs() {
    let hanging = Arc::new(Notify::new());
    let mac = start("", "Mira").await;
    let api = fake_api(Arc::clone(&hanging)).await;
    // Its own provider, as `localhost` is, so that turns run there.
    let busy = Server::start(&api).await;
    let phone = start(LAN, "Mira").await;
    let created = busy.post("/api/sessions", json!({})).await;
    let (_, session) = read(created).await;
    let messages = format!("/api/sessions/{}/messages", session["id"].as_str().unwrap());
    busy.post(&messages, json!({"text": "hang"})).await;
    let (_, device) = register(&phone, &busy.url).await;
    let (status, done) = share(&phone, device["id"].as_str().unwrap(), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["restarts_there"], true);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(!restarting(&busy));
    let id = session["id"].as_str().unwrap();
    busy.post(&format!("/api/sessions/{id}/cancel"), json!({}))
        .await;
    restarted(&busy).await;

    // One that runs nothing does not wait.
    let (_, device) = register(&phone, &mac.url).await;
    share(&phone, device["id"].as_str().unwrap(), json!({})).await;
    restarted(&mac).await;
}

#[tokio::test]
async fn a_device_kept_apart_or_too_old_is_left_alone() {
    let mac = start(LAN, "Mira").await;
    let phone = start("", "Mira").await;
    let (_, device) = register(&phone, &mac.url).await;
    let id = device["id"].as_str().unwrap();
    let change = phone.request(reqwest::Method::PUT, &format!("/api/devices/{id}"));
    let change = change.json(&json!({"share": false}));
    let (_, changed) = read(change.send().await.unwrap()).await;
    assert_eq!(changed["share"], false);
    assert_eq!(share(&phone, id, json!({})).await.1["status"], "off");
    assert_eq!(file(&phone), "");

    let old = devices::stub("t").await;
    let (_, device) = register(&phone, &format!("{old}/?token=t")).await;
    let id = device["id"].as_str().unwrap();
    assert_eq!(share(&phone, id, json!({})).await.1["status"], "old");

    // The page does not reach it through the way for sessions.
    let (status, _) = get(&phone, &format!("/api/devices/{id}/api/shared-settings")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn settings_that_would_not_work_there_are_refused_as_a_whole() {
    let mac = start("[agenda]\nenabled = true\n", "Mira").await;
    let phone = start("[feed]\nenabled = false\n", "Mira").await;
    let (_, device) = register(&phone, &mac.url).await;
    let id = device["id"].as_str().unwrap();
    let (status, refused) = share(&phone, id, json!({})).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(refused["error"].as_str().unwrap().contains("agenda"));
    assert_eq!(file(&mac), "[agenda]\nenabled = true\n");
    assert_eq!(file(&phone), "[feed]\nenabled = false\n");
}

#[tokio::test]
async fn devices_that_registered_each_other_do_not_wait_for_each_other() {
    let mac = start(LAN, "Mira").await;
    let phone = start("[agent]\nmax_tool_rounds = 9\n", "Mira").await;
    let (_, there) = register(&phone, &mac.url).await;
    let (_, here) = register(&mac, &phone.url).await;
    let both = async {
        tokio::join!(
            share(&phone, there["id"].as_str().unwrap(), json!({})),
            share(&mac, here["id"].as_str().unwrap(), json!({})),
        )
    };
    let (one, other) = tokio::time::timeout(Duration::from_secs(10), both)
        .await
        .expect("neither waits for the other");
    assert_eq!(one.1["status"], "shared", "{one:?}");
    assert_eq!(other.1["status"], "shared", "{other:?}");
    for server in [&mac, &phone] {
        assert!(file(server).contains("192.168.1.10"));
        assert!(file(server).contains("max_tool_rounds = 9"));
    }
}

#[tokio::test]
async fn a_restart_is_due_even_when_a_character_cannot_be_written() {
    let mac = start(LAN, "Mira").await;
    let (_, shared) = get(&mac, "/api/shared-settings").await;
    let change = json!({
        "revision": shared["revision"],
        "changes": {"/agent/max_tool_rounds": 9, "/characters/..": {}, "/characters/../name": "x"},
    });
    let request = mac.request(reqwest::Method::PUT, "/api/shared-settings");
    let (status, _) = read(request.json(&change).send().await.unwrap()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(file(&mac).contains("max_tool_rounds = 9"));
    restarted(&mac).await;
}
