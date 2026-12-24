//! Tools with which the agent of a session manages the user's other
//! sessions: it lists them, starts a task in a new one, watches what it
//! does, and answers it, as the user would in the page.
//!
//! - A new session may do no more than the one that starts it, and one that
//!   may do more takes no message from it.
//! - Starting, messaging, and stopping need approval. A message names the
//!   session by its title as well as its id, so whoever approves it can tell
//!   which one it goes to.
//! - A turn that another session's agent started cannot do any of them, so
//!   sessions never keep each other going without the user.
//! - Approval requests of the other session are the user's to answer in the
//!   page; no tool does.

use super::{
    session::{expand_home, NewSession, SessionInfo, TurnRefused, WebSession},
    WebState, MAX_MESSAGE_BYTES,
};
use crate::{
    domain::{
        approval::ApprovalMode,
        session_tools::{
            SESSION_LIST_NAME, SESSION_READ_NAME, SESSION_SEND_NAME, SESSION_START_NAME,
            SESSION_STOP_NAME,
        },
        text::cut_within,
        tool::{ToolContext, ToolDefinition},
    },
    infrastructure::automation::schedule::local_time,
};
use anyhow::{bail, Context, Result};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};
use std::{
    path::Path,
    sync::{Arc, Weak},
    time::Duration,
};

/// Messages `session_read` returns by default, and at most.
const DEFAULT_MESSAGES: usize = 4;
const MAX_MESSAGES: usize = 30;
/// Longest text of the newest message, which is the report of a finished
/// turn, and of those before it.
const MAX_NEWEST_CHARS: usize = 16_000;
const MAX_EARLIER_CHARS: usize = 2_000;
/// Longest wait of one `session_read`.
const MAX_WAIT_SECS: u64 = 600;
/// Longest wait for a stopped turn to end.
const STOP_WAIT: Duration = Duration::from_secs(5);

/// Register the tools into the registry of `state`, which they reach
/// without keeping it alive.
pub(super) fn register(state: &Arc<WebState>) -> Result<()> {
    add(
        state,
        definition(
            SESSION_LIST_NAME,
            "List the user's sessions in ano web and the app, most recently used first: the id, the title, the state (idle, running, or waiting_for_approval), the workspace, and what each may do. The one marked current is this conversation.",
            json!({}),
            &[],
        )
        .available_when(in_session(state)),
        list,
    )?;
    add(
        state,
        definition(
            SESSION_READ_NAME,
            "Read how a session is doing: its state, its plan, its last messages, how its last turn ended, and the tools whose calls wait for the user's approval. With wait_secs it first waits until the running turn ends or needs approval; prefer one long wait over repeated calls.",
            json!({
                "session": {"type": "string", "description": "The id from session_list or session_start."},
                "messages": {"type": "integer", "minimum": 1, "maximum": MAX_MESSAGES, "description": "How many of the last messages to return; defaults to 4."},
                "wait_secs": {"type": "integer", "minimum": 0, "maximum": MAX_WAIT_SECS, "description": "Wait at most this long for the running turn; defaults to 0."}
            }),
            &["session"],
        )
        .targeted()
        .available_when(in_session(state))
        // Past its own wait, a few seconds to report.
        .with_deadline(|arguments, _| {
            let wait = arguments["wait_secs"].as_u64().unwrap_or(0);
            Some(wait.min(MAX_WAIT_SECS) + 10)
        }),
        read,
    )?;
    add(
        state,
        definition(
            SESSION_START_NAME,
            "Start a separate task in a new session, which the user sees in the list of sessions and can open and continue. It runs in the background: this returns at once, and session_read tells how it goes. The new session sees nothing of this conversation, and has the workspace, permissions, approval mode, character, and model of this session unless told otherwise; it never may do more. Sessions that change the same files at the same time overwrite each other.",
            json!({
                "task": {"type": "string", "description": "The whole request, with the background, paths, and what done looks like."},
                "title": {"type": "string", "description": "A short name for the list of sessions, in the user's language."},
                "workspace": {"type": "string", "description": "An existing folder to work in, absolute or relative to this session's; defaults to this session's. Outside it only when this session may run commands."},
                "model": {"type": "string", "description": "The name of a model registered in the settings; defaults to this session's."},
                "read_only": {"type": "boolean", "description": "Do not let it change files or run commands."}
            }),
            &["task", "title"],
        )
        .with_approval()
        .targeted()
        .available_when(in_users_turn(state)),
        start,
    )?;
    add(
        state,
        definition(
            SESSION_SEND_NAME,
            "Send a message to another session, which starts its next turn: an answer to what it asked, a correction, or more work. The session acts on it with its own permissions. Refused while a turn runs there, and when that session may do more than this one.",
            json!({
                "session": {"type": "string", "description": "The id from session_list."},
                "title": {"type": "string", "description": "The title of that session exactly as session_list shows it."},
                "message": {"type": "string"}
            }),
            &["session", "title", "message"],
        )
        .with_approval()
        .targeted()
        .available_when(in_users_turn(state)),
        send,
    )?;
    add(
        state,
        definition(
            SESSION_STOP_NAME,
            "Stop the running turn of another session. What it already did is not undone, and the session stays and can go on with session_send.",
            json!({
                "session": {"type": "string", "description": "The id from session_list."},
                "title": {"type": "string", "description": "The title of that session exactly as session_list shows it."}
            }),
            &["session", "title"],
        )
        .with_approval()
        .targeted()
        .available_when(in_users_turn(state)),
        stop,
    )
}

/// Optional arguments cannot be expressed in a strict schema; the handlers
/// check the arguments.
fn definition(
    name: &str,
    description: &str,
    properties: Value,
    required: &[&str],
) -> ToolDefinition {
    let mut definition = ToolDefinition::new(
        name,
        description,
        json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false
        }),
    );
    definition.strict = false;
    definition
}

fn add<A, F, Fut>(state: &Arc<WebState>, definition: ToolDefinition, handler: F) -> Result<()>
where
    A: DeserializeOwned + Send + 'static,
    F: Fn(Arc<WebState>, Arc<WebSession>, A) -> Fut + Copy + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<Value>> + Send + 'static,
{
    let weak = Arc::downgrade(state);
    state
        .harness
        .registry
        .register_contextual(definition, move |arguments, context| {
            let weak = Weak::clone(&weak);
            async move {
                let (state, caller) =
                    caller(&weak, &context).context("sessions are not available here")?;
                let arguments = serde_json::from_value(arguments).context("invalid arguments")?;
                handler(state, caller, arguments).await
            }
        })
}

/// The session a run belongs to, with the server it is in.
fn caller(
    state: &Weak<WebState>,
    context: &ToolContext,
) -> Option<(Arc<WebState>, Arc<WebSession>)> {
    let state = state.upgrade()?;
    let session = state.session(&context.session)?;
    Some((state, session))
}

fn in_session(state: &Arc<WebState>) -> impl Fn(&ToolContext) -> bool + Send + Sync + 'static {
    let state = Arc::downgrade(state);
    move |context| caller(&state, context).is_some()
}

/// Only in turns the user started: see the module.
fn in_users_turn(state: &Arc<WebState>) -> impl Fn(&ToolContext) -> bool + Send + Sync + 'static {
    let state = Arc::downgrade(state);
    move |context| caller(&state, context).is_some_and(|(_, session)| !session.agent_turn())
}

#[derive(Deserialize)]
struct ListArguments {}

async fn list(
    state: Arc<WebState>,
    caller: Arc<WebSession>,
    _arguments: ListArguments,
) -> Result<Value> {
    let mut sessions = state.sessions();
    sessions.sort_by_key(|session| std::cmp::Reverse(session.status().info.updated_at_unix));
    let sessions: Vec<Value> = sessions
        .iter()
        .map(|session| {
            let info = session.status().info;
            json!({
                "id": info.id,
                "title": info.title,
                "state": state_of(session),
                "current": info.id == caller.id(),
                "workspace": info.workspace,
                "allow_writes": info.allow_writes,
                "allow_exec": info.allow_exec,
                "last_used": local_time(info.updated_at_unix),
            })
        })
        .collect();
    Ok(json!({ "sessions": sessions }))
}

#[derive(Deserialize)]
struct StartArguments {
    task: String,
    title: String,
    workspace: Option<String>,
    model: Option<String>,
    #[serde(default)]
    read_only: bool,
}

async fn start(
    state: Arc<WebState>,
    caller: Arc<WebSession>,
    arguments: StartArguments,
) -> Result<Value> {
    let task = message(arguments.task, "task")?;
    let info = caller.status().info;
    let given = |value: Option<String>| value.filter(|value| !value.trim().is_empty());
    let workspace = match (given(arguments.workspace), &info.workspace) {
        // `~` is the home directory, which opening the session expands.
        (Some(path), Some(base)) if !path.trim().starts_with('~') => {
            Some(base.join(Path::new(path.trim())).display().to_string())
        }
        (Some(path), _) => Some(path),
        (None, base) => base.as_ref().map(|base| base.display().to_string()),
    };
    if let (Some(base), Some(path)) = (&info.workspace, &workspace) {
        let folder = std::fs::canonicalize(expand_home(path)?)
            .with_context(|| format!("cannot open the workspace {path}"))?;
        if !reaches(&info, base, &folder) {
            bail!(
                "{} is outside {}, the workspace of this session, which may not run commands and so cannot reach it; the user can start a session there",
                folder.display(),
                base.display()
            );
        }
    }
    // In the same worktree, which then stays while either session does.
    let worktree = info.worktree.filter(|worktree| {
        workspace
            .as_ref()
            .is_some_and(|workspace| Path::new(workspace).starts_with(&worktree.path))
    });
    let session = state
        .create_session(NewSession {
            workspace,
            worktree,
            preset: Some(given(arguments.model).unwrap_or(info.preset)),
            character: Some(info.character),
            allow_writes: info.allow_writes && !arguments.read_only,
            allow_exec: info.allow_exec && !arguments.read_only,
            approval_mode: Some(info.approval_mode),
            ..NewSession::default()
        })
        .await?;
    // From here on nothing waits, so a cancelled call leaves no session
    // without its task.
    session.set_title(&arguments.title);
    let turn = session.start_agent_turn(task, caller.title())?;
    state.spawn_turn(turn);
    let info = session.status().info;
    Ok(json!({
        "session": info.id,
        "title": info.title,
        "state": state_of(&session),
        "workspace": info.workspace,
        "allow_writes": info.allow_writes,
        "allow_exec": info.allow_exec,
        "next": "It runs in the background. Tell the user it started; read it with session_read and wait_secs only when its result is needed in this turn.",
    }))
}

#[derive(Deserialize)]
struct ReadArguments {
    session: String,
    messages: Option<usize>,
    wait_secs: Option<u64>,
}

async fn read(
    state: Arc<WebState>,
    caller: Arc<WebSession>,
    arguments: ReadArguments,
) -> Result<Value> {
    let id = arguments.session.trim();
    let session = other_session(&state, &caller, id)?;
    let wait = arguments.wait_secs.unwrap_or(0).min(MAX_WAIT_SECS);
    // Until no turn runs, or the turn waits for the user.
    wait_until(&session, Duration::from_secs(wait), || {
        !session.log.progress().running || !session.approvals.targets().is_empty()
    })
    .await;
    if state.session(id).is_none() {
        bail!("the session was deleted while it was read");
    }
    let limit = arguments
        .messages
        .unwrap_or(DEFAULT_MESSAGES)
        .clamp(1, MAX_MESSAGES);
    let (mut said, last_turn) = session.log.recent(limit);
    for (age, said) in said.iter_mut().rev().enumerate() {
        let limit = if age == 0 {
            MAX_NEWEST_CHARS
        } else {
            MAX_EARLIER_CHARS
        };
        said.text = cut_within(&said.text, limit);
    }
    let status = session.status();
    let mut read = json!({
        "session": status.info.id,
        "title": status.info.title,
        "state": state_of(&session),
        "plan": status.progress.plan,
        "messages": said,
        "last_turn": last_turn,
    });
    let waiting = session.approvals.targets();
    if !waiting.is_empty() {
        read["waiting_for_approval"] = json!(waiting);
        read["next"] = json!(
            "The user has to answer the approval request in that session; tell them, since no tool can."
        );
    }
    Ok(read)
}

/// Wait, at most `limit`, until `settled` holds, looking again whenever
/// something happens in `session`.
async fn wait_until(session: &WebSession, limit: Duration, settled: impl Fn() -> bool) {
    // Before the first look, so no change is missed in between.
    let mut changes = session.log.watch();
    let waiting = async {
        while !settled() {
            // Falling behind loses only what the next look shows anyway.
            if let Err(tokio::sync::broadcast::error::RecvError::Closed) = changes.recv().await {
                break;
            }
        }
    };
    tokio::time::timeout(limit, waiting).await.ok();
}

#[derive(Deserialize)]
struct SendArguments {
    session: String,
    title: String,
    message: String,
}

async fn send(
    state: Arc<WebState>,
    caller: Arc<WebSession>,
    arguments: SendArguments,
) -> Result<Value> {
    let text = message(arguments.message, "message")?;
    let session = titled_session(&state, &caller, &arguments.session, &arguments.title)?;
    if let Some(more) = more_than(&caller.status().info, &session.status().info) {
        bail!("that session {more}, so this one cannot give it work; ask the user to write there");
    }
    let turn = session
        .start_agent_turn(text, caller.title())
        .map_err(|refused| match refused {
            TurnRefused::Busy if !session.approvals.targets().is_empty() => anyhow::anyhow!(
                "the session waits for the user to answer an approval request; tell them"
            ),
            TurnRefused::Busy => anyhow::anyhow!(
                "a turn is running in the session; wait for it with session_read and wait_secs, then send again"
            ),
            TurnRefused::Closed => refused.into(),
        })?;
    state.spawn_turn(turn);
    Ok(json!({
        "session": session.id(),
        "title": session.title(),
        "state": state_of(&session),
    }))
}

#[derive(Deserialize)]
struct StopArguments {
    session: String,
    title: String,
}

async fn stop(
    state: Arc<WebState>,
    caller: Arc<WebSession>,
    arguments: StopArguments,
) -> Result<Value> {
    let session = titled_session(&state, &caller, &arguments.session, &arguments.title)?;
    let stopped = session.cancel();
    if stopped {
        // The turn stops shortly after; report it as it is then.
        wait_until(&session, STOP_WAIT, || !session.log.progress().running).await;
    }
    Ok(json!({
        "session": session.id(),
        "title": session.title(),
        "stopped": stopped,
        "state": state_of(&session),
    }))
}

/// The session `id`, which is not the caller's own.
fn other_session(state: &WebState, caller: &WebSession, id: &str) -> Result<Arc<WebSession>> {
    if id == caller.id() {
        bail!("that is this session");
    }
    state
        .session(id)
        .with_context(|| format!("there is no session {id:?}; session_list shows the ids"))
}

/// `other_session`, when it has the `title` the call was approved with.
fn titled_session(
    state: &WebState,
    caller: &WebSession,
    id: &str,
    title: &str,
) -> Result<Arc<WebSession>> {
    let session = other_session(state, caller, id.trim())?;
    let actual = session.title();
    if actual.trim() != title.trim() {
        bail!("the title of that session is {actual:?}, not {title:?}; nothing was done");
    }
    Ok(session)
}

/// What `other` may do that `caller` may not, which `caller` would get done
/// by sending it a message.
fn more_than(caller: &SessionInfo, other: &SessionInfo) -> Option<&'static str> {
    // How far calls go without the user.
    let freedom = |mode: ApprovalMode| match mode {
        ApprovalMode::Deny => 0,
        ApprovalMode::Ask => 1,
        ApprovalMode::Auto => 2,
        ApprovalMode::Allow => 3,
    };
    if other.allow_writes && !caller.allow_writes {
        Some("may change files, which this one may not")
    } else if other.allow_exec && !caller.allow_exec {
        Some("may run commands, which this one may not")
    } else if freedom(other.approval_mode) > freedom(caller.approval_mode) {
        Some("asks the user for approval less than this one")
    } else {
        match (&caller.workspace, &other.workspace) {
            (Some(base), Some(folder)) if reaches(caller, base, folder) => None,
            (_, None) => None,
            _ => Some("works in a folder this one cannot reach"),
        }
    }
}

/// Whether `caller`, which works in `base`, can work in `folder` itself:
/// commands go anywhere, the other tools stay inside `base`.
fn reaches(caller: &SessionInfo, base: &Path, folder: &Path) -> bool {
    caller.allow_exec || folder.starts_with(base)
}

fn state_of(session: &WebSession) -> &'static str {
    if !session.approvals.targets().is_empty() {
        "waiting_for_approval"
    } else if session.log.progress().running {
        "running"
    } else {
        "idle"
    }
}

/// `text` as a message to a session, within the limit of the page's.
fn message(text: String, name: &str) -> Result<String> {
    if text.trim().is_empty() {
        bail!("{name} is empty");
    }
    if text.len() > MAX_MESSAGE_BYTES {
        bail!("{name} is longer than {MAX_MESSAGE_BYTES} bytes");
    }
    Ok(text)
}
