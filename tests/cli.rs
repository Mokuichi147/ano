mod common;

use axum::{routing::post, Json, Router};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::process::Command;

#[tokio::test]
async fn cli_run_reads_its_workspace_and_emits_json() {
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured = Arc::clone(&requests);
    let app = Router::new().route(
        "/v1/responses",
        post(move |Json(payload): Json<Value>| {
            let captured = Arc::clone(&captured);
            async move {
                let mut requests = captured.lock().unwrap();
                requests.push(payload);
                let output = match requests.len() {
                    1 => json!([{
                        "type": "function_call", "call_id": "search",
                        "name": "tool_search", "arguments": "{\"query\":\"workspace_read\"}"
                    }]),
                    2 => json!([{
                        "type": "function_call", "call_id": "read",
                        "name": "workspace_read", "arguments": "{\"path\":\"note.txt\"}"
                    }]),
                    _ => json!([{
                        "type": "message", "content": [{"type": "output_text", "text": "確認完了"}]
                    }]),
                };
                Json(json!({"id": format!("resp_{}", requests.len()), "status": "completed", "output": output}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let config_directory = tempfile::tempdir().unwrap();
    let working_directory = tempfile::tempdir().unwrap();
    std::fs::create_dir(config_directory.path().join("workspace")).unwrap();
    std::fs::write(
        config_directory.path().join("workspace/note.txt"),
        "日本語のメモ",
    )
    .unwrap();
    let config_path = config_directory.path().join("agent.toml");
    std::fs::write(&config_path, "[agent]\nmax_tool_rounds = 3\nmodel = 'mock-profile'\n[users.default]\nallowed_tools = ['workspace_read']\n").unwrap();

    let output = tokio::time::timeout(
        Duration::from_secs(20),
        Command::new(env!("CARGO_BIN_EXE_ano"))
            .envs(common::isolated_env())
            .current_dir(working_directory.path())
            .env("OPENAI_BASE_URL", endpoint)
            .env("OPENAI_API_KEY", "test-fixture-key")
            .arg("--config")
            .arg(&config_path)
            .args([
                "run",
                "--workspace",
                config_directory.path().join("workspace").to_str().unwrap(),
                "--quiet",
                "--json",
                "Read note.txt",
            ])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    server.abort();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["text"], "確認完了");
    assert_eq!(result["response_id"], "resp_3");
    assert_eq!(result["events"][2]["output"]["content"], "日本語のメモ");
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0]["model"], "mock-profile");
    assert_eq!(requests[0]["tools"].as_array().unwrap().len(), 3);
    assert!(requests[1]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["name"] == "workspace_read"));
    assert_eq!(requests[2]["tool_choice"], "none");
    assert_eq!(requests[2]["tools"], json!([]));
    let tool_output: Value =
        serde_json::from_str(requests[2]["input"][0]["output"].as_str().unwrap()).unwrap();
    assert_eq!(tool_output["content"], "日本語のメモ");
}

#[tokio::test]
async fn cli_explicit_config_overrides_discovery_and_remains_strict() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir(directory.path().join(".ano")).unwrap();
    std::fs::write(directory.path().join(".ano/config.toml"), "").unwrap();
    std::fs::write(
        directory.path().join("config.toml"),
        "[presets.explicit]\nmodel = 'explicit-model'\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ano"))
        .envs(common::isolated_env())
        .current_dir(directory.path())
        .args(["--config", "config.toml", "preset", "list"])
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("explicit") && stdout.contains("explicit-model"),
        "{stdout}"
    );

    for (path, expected) in [
        ("missing.toml", "failed to read config file"),
        ("config.toml", "invalid config file"),
    ] {
        std::fs::write(
            directory.path().join("config.toml"),
            "[other_application]\nunknown = true\n",
        )
        .unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_ano"))
            .envs(common::isolated_env())
            .current_dir(directory.path())
            .args(["--config", path, "preset", "list"])
            .output()
            .await
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains(expected));
    }
}

#[tokio::test]
async fn cli_config_edits_target_namespaced_project_config() {
    let directory = tempfile::tempdir().unwrap();
    let unrelated = directory.path().join("config.toml");
    let unrelated_text = "[other_application]\nunknown = true\n";
    std::fs::write(&unrelated, unrelated_text).unwrap();
    let project = directory.path().join(".ano/config.toml");
    std::fs::create_dir(project.parent().unwrap()).unwrap();
    std::fs::write(&project, "# project settings\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ano"))
        .envs(common::isolated_env())
        .current_dir(directory.path())
        .args(["preset", "add", "project", "--model", "project-model"])
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read_to_string(unrelated).unwrap(), unrelated_text);
    assert_eq!(
        ano::config::AppConfig::load(project).unwrap().presets["project"]
            .model
            .as_deref(),
        Some("project-model")
    );
}

#[tokio::test]
async fn cli_rejects_unknown_user_before_connecting() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("config.toml");
    std::fs::write(&config, "").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ano"))
        .envs(common::isolated_env())
        .current_dir(directory.path())
        .arg("--config")
        .arg(config)
        .args(["--user", "typo", "run", "hello"])
        .output()
        .await
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown user 'typo'"));
}

#[tokio::test]
async fn runs_continue_without_mcp_servers_that_fail_to_connect() {
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured = Arc::clone(&requests);
    let app = Router::new().route(
        "/v1/responses",
        post(move |Json(payload): Json<Value>| {
            let captured = Arc::clone(&captured);
            async move {
                captured.lock().unwrap().push(payload);
                Json(json!({"id": "resp_1", "status": "completed", "output": [{
                    "type": "message", "content": [{"type": "output_text", "text": "done"}]
                }]}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("agent.toml"),
        "[agent]\nmodel = \"test-model\"\n\n[api]\nmax_retries = 0\n\n[[mcp_servers]]\nlabel = \"web\"\ntransport = \"streamable_http\"\nurl = \"https://mcp.example.invalid/mcp\"\nauthorization_env = \"ANO_TEST_MISSING_TOKEN\"\n",
    )
    .unwrap();

    let output = tokio::time::timeout(
        Duration::from_secs(15),
        Command::new(env!("CARGO_BIN_EXE_ano"))
            .envs(common::isolated_env())
            .current_dir(directory.path())
            .env("OPENAI_BASE_URL", &endpoint)
            .env("OPENAI_API_KEY", "mock-key")
            .env_remove("ANO_TEST_MISSING_TOKEN")
            .args(["--config", "agent.toml", "run", "--json", "hello"])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("[mcp unavailable] web"), "{stderr}");
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["text"], "done");
    assert!(result["events"].as_array().unwrap().iter().any(|event| {
        event["type"] == "mcp_server_unavailable" && event["server_label"] == "web"
    }));
    let instructions = requests.lock().unwrap()[0]["instructions"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        instructions.contains("unavailable in this run: web.")
            && !instructions.contains("ANO_TEST_MISSING_TOKEN"),
        "{instructions}"
    );
    assert!(stderr.contains("ANO_TEST_MISSING_TOKEN"), "{stderr}");
}
