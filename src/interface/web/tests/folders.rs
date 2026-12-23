//! Choosing where a session works: folders, branches, and their worktrees.

use super::*;
use std::path::{Path, PathBuf};

fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "init.defaultBranch=main"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

/// A repository on `main` with the branch `side`, in the folder `repo` of
/// the server's workspace.
fn repository(server: &Server) -> PathBuf {
    let root = std::fs::canonicalize(server._workspace.path()).unwrap();
    let repo = root.join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    git(&repo, &["init", "--quiet"]);
    std::fs::write(repo.join("a.txt"), "a").unwrap();
    git(&repo, &["add", "a.txt"]);
    git(&repo, &["commit", "--quiet", "-m", "first"]);
    git(&repo, &["branch", "side"]);
    repo
}

async fn get(server: &Server, path: &str, query: &str) -> (StatusCode, Value) {
    let response = server
        .request(reqwest::Method::GET, &format!("{path}?path={query}"))
        .send()
        .await
        .unwrap();
    (response.status(), response.json().await.unwrap())
}

async fn create(server: &Server, body: Value) -> (StatusCode, Value) {
    let response = server.post("/api/sessions", body).await;
    (response.status(), response.json().await.unwrap())
}

async fn delete(server: &Server, session: &Value) -> (StatusCode, Value) {
    let id = session["id"].as_str().unwrap();
    let response = server
        .request(reqwest::Method::DELETE, &format!("/api/sessions/{id}"))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

#[tokio::test]
async fn a_folder_is_made_where_sessions_may_work() {
    let server = Server::start("http://127.0.0.1:9/v1").await;
    let repo = repository(&server);
    let make = async |path: &str, name: &str| {
        let body = json!({"path": path, "name": name});
        let response = server.post("/api/folders", body).await;
        let status = response.status();
        (status, response.json::<Value>().await.unwrap())
    };

    let (status, made) = make("repo", " 新しい フォルダ ").await;
    assert_eq!(status, StatusCode::CREATED);
    let created = PathBuf::from(made["created"].as_str().unwrap());
    assert!(created.is_dir());
    assert_eq!(created.parent().unwrap(), repo);
    assert_eq!(made["path"], json!(repo));
    let listed = made["folders"].as_array().unwrap();
    assert!(listed
        .iter()
        .any(|folder| folder["path"] == made["created"]));
    // One can work in it.
    let (status, _) = create(&server, json!({"workspace": created})).await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, again) = make("repo", "src").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(again["error"], "「src」は既にあります");
    for name in [
        "", " ", ".", "..", ".git2", "a/b", "../out", r"a\b", "/tmp/a",
    ] {
        let (status, _) = make("repo", name).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}");
    }
    assert_eq!(make("missing", "a").await.0, StatusCode::NOT_FOUND);
    let root = repo.parent().unwrap();
    assert!(!root.join("missing").exists() && !root.join("out").exists());
}

#[tokio::test]
async fn the_folders_and_branches_to_work_on_are_listed() {
    let server = Server::start("http://127.0.0.1:9/v1").await;
    let repo = repository(&server);
    let root = repo.parent().unwrap().to_path_buf();
    std::fs::create_dir(root.join(".hidden")).unwrap();
    std::fs::create_dir(root.join("Docs")).unwrap();
    std::fs::write(root.join("file"), "").unwrap();

    let (status, listed) = get(&server, "/api/folders", "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["path"], json!(root));
    assert_eq!(listed["repository"], false);
    assert_eq!(
        listed["folders"],
        json!([
            {"name": "Docs", "path": root.join("Docs"), "repository": false},
            {"name": "repo", "path": repo, "repository": true},
        ])
    );
    let (_, inside) = get(&server, "/api/folders", "repo/src").await;
    assert_eq!(inside["repository"], true);
    assert_eq!(inside["parent"], json!(repo));
    let (status, _) = get(&server, "/api/folders", "missing").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (_, branches) = get(&server, "/api/branches", "repo").await;
    assert_eq!(branches["current"], "main");
    let names: Vec<_> = branches["branches"].as_array().unwrap().iter().collect();
    assert!(names.contains(&&json!({"name": "side"})), "{names:?}");
    let (status, none) = get(&server, "/api/branches", "Docs").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(none["branches"], Value::Null);

    let options: Value = server
        .request(reqwest::Method::GET, "/api/options")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(options["can_choose_folders"], true);
    assert_eq!(options["can_choose_branches"], true);

    // Under the folder sessions are limited to, nothing leads out of it.
    let outside = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.path(), root.join("out")).unwrap();
    let listed = super::super::folders::folders_in(&root, Some(&root)).unwrap();
    assert_eq!(listed["parent"], Value::Null);
    let names: Vec<_> = listed["folders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|folder| folder["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Docs", "repo"]);
    drop(outside);
}

#[tokio::test]
async fn a_session_on_another_branch_works_beside_the_checkout() {
    let saved = tempfile::tempdir().unwrap();
    let server = Server::start_saving("http://127.0.0.1:9/v1", Some(saved.path())).await;
    let repo = repository(&server);

    // Without a branch, or with the one checked out, the folder itself.
    for body in [
        json!({"workspace": "repo"}),
        json!({"workspace": "repo", "branch": "main"}),
    ] {
        let (status, session) = create(&server, body).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(session["workspace"], json!(repo));
        assert_eq!(session["branch"], "main");
        assert_eq!(session["worktree"], Value::Null);
    }

    let (_, first) = create(&server, json!({"workspace": "repo", "branch": "side"})).await;
    let tree = repo.join(".ano/worktrees/side");
    assert_eq!(first["workspace"], json!(tree));
    assert_eq!(first["branch"], "side");
    assert_eq!(first["worktree"]["folder"], json!(repo));
    assert_eq!(git(&repo, &["branch", "--show-current"]), "main");
    let (_, second) = create(&server, json!({"workspace": "repo", "branch": "side"})).await;
    assert_eq!(second["workspace"], json!(tree));

    // It stays while a session works in it, and while it holds changes.
    assert_eq!(delete(&server, &first).await.0, StatusCode::NO_CONTENT);
    assert!(tree.exists());
    std::fs::write(tree.join("new.txt"), "x").unwrap();
    let (status, kept) = delete(&server, &second).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(kept["kept_worktree"]["path"], json!(tree));
    assert_eq!(kept["warning"], Value::Null);
    assert!(tree.join("new.txt").exists());
    std::fs::remove_file(tree.join("new.txt")).unwrap();
    let (_, third) = create(&server, json!({"workspace": "repo", "branch": "side"})).await;
    assert_eq!(delete(&server, &third).await.0, StatusCode::NO_CONTENT);
    assert!(!tree.exists());
}

#[tokio::test]
async fn a_session_that_does_not_open_leaves_no_branch() {
    let server = Server::start("http://127.0.0.1:9/v1").await;
    let repo = repository(&server);
    // The page asks before it is made.
    let (status, missing) = create(&server, json!({"workspace": "repo", "branch": "new"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(missing["missing_branch"], "new");

    let (status, refused) = create(
        &server,
        json!({"workspace": "repo", "branch": "new", "create_branch": true, "preset": "missing"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(git(&repo, &["branch", "--list", "new"]), "");
    assert!(!repo.join(".ano/worktrees/new").exists());

    // The page cannot name a worktree for ano to remove.
    let mine = repo.with_file_name("mine");
    git(&repo, &["worktree", "add", "--quiet", "../mine", "side"]);
    let (status, session) = create(
        &server,
        json!({"workspace": "mine", "worktree": {"folder": repo, "repository": repo, "path": mine}}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    delete(&server, &session).await;
    assert!(mine.exists());
}

/// The worktree is still the session's after a restart.
#[tokio::test]
async fn a_restored_session_keeps_its_worktree() {
    let saved = tempfile::tempdir().unwrap();
    let first = Server::start_saving("http://127.0.0.1:9/v1", Some(saved.path())).await;
    let repo = repository(&first);
    let (_, session) = create(
        &first,
        json!({"workspace": "repo", "branch": "new", "create_branch": true}),
    )
    .await;
    close_sessions(&first.state).await;
    let again = Server::start_saving("http://127.0.0.1:9/v1", Some(saved.path())).await;
    let restored = again
        .state
        .session(session["id"].as_str().unwrap())
        .unwrap();
    assert_eq!(json!(restored.status().info.worktree), session["worktree"]);
    // Nor does it go with another session while this one, which is saved,
    // is not open.
    let (_, other) = create(&again, json!({"workspace": repo, "branch": "new"})).await;
    assert_eq!(other["workspace"], session["workspace"], "{other}");
    let sessions = || again.state.sessions.write().unwrap();
    let closed = sessions().remove(restored.id()).unwrap();
    delete(&again, &other).await;
    assert!(repo.join(".ano/worktrees/new").exists());
    sessions().insert(closed.id().to_string(), closed);
    assert_eq!(delete(&again, &session).await.0, StatusCode::NO_CONTENT);
    assert!(!repo.join(".ano/worktrees/new").exists());
    // The branch stays, with whatever was committed on it.
    assert_ne!(git(&repo, &["branch", "--list", "new"]), "");
}
