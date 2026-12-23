//! What a session can work on, for choosing it from another machine: the
//! folders of this one, and the branches of their repositories.

use super::{
    error_response,
    session::{resolve_folder, MissingWorkspace, NewSession, WebSession, Workbench},
    WebState,
};
use crate::infrastructure::tools::{
    worktree::{self, Opened, Removal},
    CAN_START_PROCESSES,
};
use anyhow::{bail, Result};
use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{path::Path, sync::Arc};

/// Folders listed at most.
const MAX_FOLDERS: usize = 1000;

/// What this machine is called, for telling it from others.
pub(super) fn machine_name() -> String {
    #[cfg(unix)]
    let name = {
        let mut buffer = [0_u8; 256];
        // SAFETY: it writes at most the length given, which leaves a NUL at
        // the end of the buffer.
        let result = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len() - 1) };
        let end = buffer.iter().position(|byte| *byte == 0).unwrap_or(0);
        (result == 0).then(|| String::from_utf8_lossy(&buffer[..end]).into_owned())
    };
    #[cfg(not(unix))]
    let name = std::env::var("COMPUTERNAME").ok();
    let name = name.unwrap_or_default();
    name.trim().trim_end_matches(".local").to_string()
}

#[derive(Deserialize)]
pub(super) struct FolderQuery {
    /// As a session's `workspace`: absolute, from `~`, or relative to the
    /// server's folder, which it is without one.
    #[serde(default)]
    path: String,
}

/// The folders in a folder that sessions may work in.
pub(super) async fn list_folders(
    State(state): State<Arc<WebState>>,
    Query(query): Query<FolderQuery>,
) -> Response {
    let listed = tokio::task::spawn_blocking(move || {
        let folder = resolve_folder(&state.workbench(), Some(&query.path), false)?;
        folders_in(&folder, state.workspace_root.as_deref())
    });
    answer(listed.await.map_err(anyhow::Error::from).flatten())
}

pub(super) fn folders_in(folder: &Path, root: Option<&Path>) -> Result<Value> {
    let mut names: Vec<String> = std::fs::read_dir(folder)?
        .flatten()
        // Links to folders too, unless they lead where no session may work.
        .filter(|entry| match entry.file_type() {
            Ok(kind) if kind.is_symlink() => std::fs::canonicalize(entry.path())
                .is_ok_and(|to| to.is_dir() && root.is_none_or(|root| to.starts_with(root))),
            Ok(kind) => kind.is_dir(),
            Err(_) => false,
        })
        // A name that is not text could not be sent back.
        .filter_map(|entry| entry.file_name().into_string().ok())
        // Hidden ones can still be typed.
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort_by_cached_key(|name| (name.to_lowercase(), name.clone()));
    let truncated = names.len() > MAX_FOLDERS;
    names.truncate(MAX_FOLDERS);
    let parent = folder
        .parent()
        .filter(|parent| root.is_none_or(|root| parent.starts_with(root)));
    let folders: Vec<Value> = names
        .into_iter()
        .map(|name| {
            let path = folder.join(&name);
            json!({
                "name": name,
                "repository": path.join(".git").exists(),
                "path": path,
            })
        })
        .collect();
    Ok(json!({
        "path": folder,
        "parent": parent,
        "repository": worktree::in_repository(folder),
        "folders": folders,
        "truncated": truncated,
    }))
}

/// The branches a session in a folder can work on. `branches` is `null`
/// where there are none to choose: outside a repository, and on a device
/// that cannot run git.
pub(super) async fn list_branches(
    State(state): State<Arc<WebState>>,
    Query(query): Query<FolderQuery>,
) -> Response {
    let listed = async {
        let folder = resolve_folder(&state.workbench(), Some(&query.path), false)?;
        let listed = if CAN_START_PROCESSES {
            worktree::branches(&folder).await?
        } else {
            None
        };
        Ok(match listed {
            Some(listed) => json!(listed),
            None => json!({"current": null, "branches": null}),
        })
    };
    answer(listed.await)
}

fn answer(result: Result<Value>) -> Response {
    match result {
        Ok(value) => Json(value).into_response(),
        Err(error) if error.is::<MissingWorkspace>() => {
            error_response(StatusCode::NOT_FOUND, &format!("{error:#}"))
        }
        Err(error) => error_response(StatusCode::BAD_REQUEST, &format!("{error:#}")),
    }
}

/// Have a new session work on the branch `request` names, if any, by
/// pointing its workspace to where that is checked out. What this made is to
/// be undone when the session does not open.
pub(super) async fn open_branch(
    bench: &Workbench<'_>,
    request: &mut NewSession,
) -> Result<Option<Opened>> {
    let create = std::mem::take(&mut request.create_branch);
    let Some(branch) = request.branch.take() else {
        return Ok(None);
    };
    let branch = branch.trim();
    if branch.is_empty() {
        return Ok(None);
    }
    if !CAN_START_PROCESSES {
        bail!("このデバイスでは git を動かせないので、ブランチを選べません");
    }
    let folder = resolve_folder(bench, request.workspace.as_deref(), false)?;
    let opened = worktree::open_branch(&folder, bench.workspace_root, branch, create).await?;
    request.workspace = Some(opened.workspace.display().to_string());
    request.worktree.clone_from(&opened.worktree);
    Ok(Some(opened))
}

/// Remove the worktree that `session`, which ended and is no longer listed,
/// worked in, unless another session does, saved ones included, or something would be lost. Returns
/// what the page is told when it stays for the latter.
pub(super) async fn release_worktree(state: &WebState, session: &WebSession) -> Option<Value> {
    let worktree = session.info.worktree.as_ref()?;
    let used = state.sessions().iter().any(|other| {
        let workspace = other.info.workspace.as_deref();
        workspace.is_some_and(|workspace| workspace.starts_with(&worktree.path))
    });
    // Those that could not be restored need it when they can be.
    let kept = state.saved.as_ref().is_some_and(|saved| {
        saved.list().iter().any(|other| {
            let workspace = other.request.workspace.as_deref();
            workspace.is_some_and(|workspace| Path::new(workspace).starts_with(&worktree.path))
        })
    });
    if used || kept {
        return None;
    }
    match worktree::remove(worktree).await {
        Removal::Removed => None,
        Removal::Kept(reason) => Some(json!({"path": worktree.path, "reason": reason})),
    }
}
