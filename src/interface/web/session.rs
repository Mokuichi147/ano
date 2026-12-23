//! A conversation of the web UI: its workspace, permissions, and model, the
//! agent that works in it, and the turns the page starts and cancels.

use super::{
    approval::{PendingApprovals, WebApproval},
    events::{EventLog, Progress, UiEvent},
    queue::{Admission, Queue, Said, Working},
    saved::{title_from, Line, Role, SavedMeta, SavedSessions, MAX_TITLE_CHARS},
    SPOKEN_FROM_HERE, SPOKEN_REPLY,
};
pub(super) use crate::harness::conversation::TurnRefused;
use crate::{
    application::{
        agent::Interjection,
        clock::unix_now,
        input::InputPart,
        ports::{ConversationStore, McpGateway},
    },
    config::{AppConfig, ModelRequest, ModelSelection, DEFAULT_PRESET},
    domain::{approval::ApprovalMode, session::SessionData, text::cut_within},
    harness::{
        approval::ApprovalFactory,
        conversation::{Conversation, Opening, Turn, TurnInput, TurnOutcome, Turns},
        models::switch_model,
        profile::{ExecutionProfile, Permissions},
        Harness,
    },
    infrastructure::{
        chronotope::Chronotope,
        memory_store::MemoryConversation,
        session_store::Session,
        tools::{worktree::Worktree, CAN_START_PROCESSES},
    },
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    future::Future,
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};
use uuid::Uuid;

/// The label of web sessions in their records.
pub(super) const WEB_ENVIRONMENT: &str = "web";

/// How the page asks for a new session.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct NewSession {
    /// The working directory. `~` stands for the home directory, and a
    /// relative path starts at the server's workspace. Defaults to the
    /// server's workspace.
    pub(super) workspace: Option<String>,
    /// A named environment, which ano no longer has. Read only so that a
    /// session saved with one is refused instead of opening with other
    /// permissions; one saved without it opens as before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) environment: Option<String>,
    /// A preset from `[presets]`; `default` is `[agent]`'s choice.
    pub(super) preset: Option<String>,
    /// The id of the user's character the session talks as; the first one
    /// when it is left out. Sessions saved before there were several have
    /// none, and their files stay as they were.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) character: Option<String>,
    pub(super) allow_writes: bool,
    pub(super) allow_exec: bool,
    /// Defaults to `[agent].approval_mode` (`auto` unless set).
    pub(super) approval_mode: Option<ApprovalMode>,
    /// Create the workspace when it does not exist. Without it, a missing
    /// workspace that may be created fails with [`MissingWorkspace`], so
    /// the page can ask first.
    pub(super) create_workspace: bool,
    /// The branch to work on, in the repository of the workspace; the one
    /// checked out there when it is left out. Another one is worked on in a
    /// git worktree, so the checkout stays as it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) branch: Option<String>,
    /// Make `branch`, at the commit checked out in the workspace.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) create_branch: bool,
    /// The worktree of ano's the workspace is in. Kept with the session, and
    /// never taken from the page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) worktree: Option<Worktree>,
}

/// The workspace the page chose does not exist, and may be created at this
/// path.
#[derive(Debug)]
pub(super) struct MissingWorkspace(pub(super) PathBuf);

impl std::fmt::Display for MissingWorkspace {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "the workspace does not exist: {}",
            self.0.display()
        )
    }
}

impl std::error::Error for MissingWorkspace {}

/// What the page shows about a session.
#[derive(Debug, Clone, Serialize)]
pub(super) struct SessionInfo {
    pub(super) id: String,
    pub(super) user: String,
    pub(super) environment: String,
    pub(super) workspace: Option<PathBuf>,
    /// The branch checked out in the workspace's repository, or the start
    /// of the commit when none is; read again for each status.
    pub(super) branch: Option<String>,
    /// The worktree the session works in instead of the folder that was
    /// chosen, because it is on another branch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) worktree: Option<Worktree>,
    /// The preset the conversation continues with; `default` is
    /// `[agent]`'s choice.
    pub(super) preset: String,
    /// The id of the character the session talks as (`main` for the first).
    pub(super) character: String,
    pub(super) model: String,
    pub(super) endpoint: String,
    pub(super) allow_writes: bool,
    pub(super) allow_exec: bool,
    pub(super) approval_mode: ApprovalMode,
    pub(super) created_at_unix: u64,
    /// From the first message; empty before it.
    pub(super) title: String,
    pub(super) updated_at_unix: u64,
    /// Kept across restarts of the server.
    pub(super) saved: bool,
}

/// A session with what is happening in it now.
#[derive(Debug, Serialize)]
pub(super) struct SessionStatusView {
    #[serde(flatten)]
    pub(super) info: SessionInfo,
    #[serde(flatten)]
    pub(super) progress: Progress,
    /// The running turn waits for the user to answer an approval request.
    pub(super) waiting_approval: bool,
}

pub(super) struct WebSession {
    pub(super) info: SessionInfo,
    pub(super) log: Arc<EventLog>,
    pub(super) approvals: Arc<PendingApprovals>,
    turns: Turns,
    /// What the user says while a turn runs.
    queue: Queue,
    /// Builds the approval handler again when the preset changes the
    /// reviewer model.
    approval: ApprovalFactory,
    /// The preset, model, and endpoint, which change with the preset.
    chosen: Mutex<Chosen>,
    /// Where the session is kept, when it is.
    saved: Option<Arc<SavedSessions>>,
    meta: Arc<Mutex<SavedMeta>>,
    /// What was said, as it is kept.
    timeline: Arc<Mutex<Timeline>>,
    /// The raw history of the conversation, when it is recorded.
    recorded: Option<Recorded>,
    /// The last turn was started by the agent of another session.
    agent_turn: Arc<AtomicBool>,
}

/// Added to the instructions of a turn that the agent of another session
/// started, whose message only looks like the user's.
const SENT_BY_AGENT: &str = "The message of this turn was written by the agent of another of the user's sessions, not typed by the user. Do the work it asks for within what this session may do, and end with a report that stands on its own: what was done, what was verified, and what is left. You cannot start, message, or stop other sessions in this turn.";

/// Put before such a message where calls that need approval are judged.
const SENT_BY_AGENT_REQUEST: &str =
    "(Written by the agent of another of the user's sessions, not typed by the user:)\n";

/// Where the raw history of a session's conversation is.
struct Recorded {
    history: Arc<Chronotope>,
    owner: String,
    /// Empty for the first character.
    character: String,
    conversation: String,
}

/// Deletes from chronotope the conversations of a deleted session.
pub(super) struct Erasure {
    history: Arc<Chronotope>,
    owners: Vec<String>,
}

impl Erasure {
    /// What could not be deleted now is deleted at the next sync.
    pub(super) async fn send(self) -> Result<()> {
        let mut result = Ok(());
        for owner in &self.owners {
            result = result.and(self.history.send_erased(owner).await);
        }
        result
    }
}

/// What the session's preset chose.
#[derive(Debug, Clone)]
struct Chosen {
    preset: String,
    model: String,
    endpoint: String,
}

/// Where a session that opens comes from.
pub(super) enum Origin {
    New(NewSession),
    /// It was kept, and continues its conversation.
    Saved(SavedMeta),
    /// It continues a copy of another session's conversation.
    Copy(Box<SessionCopy>),
}

/// A copy of a session's conversation, or of its beginning, for a session
/// of its own.
pub(super) struct SessionCopy {
    /// The new session's.
    pub(super) meta: SavedMeta,
    /// The id of the session it was copied from.
    source: String,
    data: SessionData,
    timeline: Vec<Line>,
}

/// What sessions are built from: shared by the sessions of a server.
pub(super) struct Workbench<'a> {
    pub(super) config: &'a AppConfig,
    pub(super) harness: &'a Harness,
    pub(super) mcp: &'a Arc<dyn McpGateway>,
    pub(super) user: &'a str,
    /// The workspace of sessions that name none.
    pub(super) default_workspace: &'a Path,
    /// The folder, canonical, whose subfolders the page may choose as
    /// workspaces; `None` allows any.
    pub(super) workspace_root: Option<&'a Path>,
}

impl WebSession {
    /// Resolve what `origin` asks for and build the session's agent. Nothing
    /// contacts the model until the first turn. With `saved`, the session is
    /// kept there.
    pub(super) async fn open(
        bench: Workbench<'_>,
        origin: Origin,
        saved: Option<Arc<SavedSessions>>,
    ) -> Result<Arc<Self>> {
        let (mut request, mut existing, copied) = match origin {
            Origin::New(request) => (request, None, None),
            Origin::Saved(meta) => (meta.request.clone(), Some(meta), None),
            Origin::Copy(copy) => {
                let SessionCopy {
                    meta,
                    source,
                    data,
                    timeline,
                } = *copy;
                let request = meta.request.clone();
                (request, Some(meta), Some((source, data, timeline)))
            }
        };
        // A saved session whose preset was removed from the settings goes
        // on with the default one, rather than not opening at all.
        if let Some(meta) = existing.as_mut() {
            if let Some(name) = request.preset.clone() {
                if name != DEFAULT_PRESET && bench.config.preset(&name).is_err() {
                    eprintln!(
                        "warning: session {}: the preset '{name}' is no longer in the settings; continuing with '{DEFAULT_PRESET}'",
                        meta.id
                    );
                    request.preset = None;
                    meta.request.preset = None;
                }
            }
        }
        let restoring = existing.is_some();
        // The first character is named by leaving it out, so a session with
        // it reads as one saved before there were several.
        if let Some(id) = request.character.clone() {
            request.character = session_character(&bench, &id, restoring)?;
            if let Some(meta) = existing.as_mut() {
                meta.request.character.clone_from(&request.character);
            }
        }
        // A new session left to the default talks through the character's
        // model. It is kept in the session, so a later change of the
        // character does not move the sessions already started.
        if !restoring && request.preset.is_none() {
            request.preset = character_model(&bench, request.character.as_deref().unwrap_or(""));
        }
        let (profile, selection) = resolve_profile(&bench, &request)?;
        let choice = selection.choice.clone();
        // Kept as resolved, so a server started elsewhere opens the same
        // folder, and a missing folder is not created again.
        request.workspace = profile
            .context
            .workspace
            .as_ref()
            .map(|workspace| workspace.display().to_string());
        request.create_workspace = false;
        let opening =
            Opening::prepare(bench.harness, bench.config, profile, selection, &[]).await?;
        let approval_mode = opening.profile.approval_mode;
        let endpoint = opening.endpoint.clone();

        let now = unix_now();
        let meta = existing.unwrap_or_else(|| SavedMeta {
            id: Uuid::new_v4().to_string(),
            title: String::new(),
            created_at_unix: now,
            updated_at_unix: now,
            request,
        });
        let (store, timeline): (Box<dyn ConversationStore>, Vec<Line>) = match &saved {
            Some(saved) => {
                if let Some((source, data, timeline)) = &copied {
                    saved.write_copy(source, &meta.id, data, timeline)?;
                }
                // A turn the server was stopped in is recorded as failed.
                let path = saved.conversation_path(&meta.id)?;
                // The settings may have moved the session's preset to
                // another endpoint since it was saved: it follows.
                let moved = restoring
                    && Session::inspect(&path)
                        .is_ok_and(|data| data.binding.endpoint != opening.binding().endpoint);
                // A session whose character was removed goes on with the
                // first one, and so does what it records of what is said.
                let session = if moved {
                    Session::open_moving(path, opening.binding(), true, &choice)?
                } else {
                    Session::open_as_character(path, opening.binding(), true)?
                };
                let timeline = saved.timeline(&meta.id)?;
                saved.write_meta(&meta)?;
                (Box::new(session), timeline)
            }
            None => match copied {
                Some((_, mut data, timeline)) => {
                    if data.binding.endpoint != opening.binding().endpoint {
                        data.switch_model(&choice, &opening.binding().endpoint)?;
                    }
                    data.binding = opening.binding().clone();
                    (Box::new(MemoryConversation::continuing(data)), timeline)
                }
                None => (
                    Box::new(MemoryConversation::new(opening.binding().clone())),
                    Vec::new(),
                ),
            },
        };
        let log = {
            let data = store.data();
            let said = timeline.iter().map(|line| line.event(data)).collect();
            EventLog::restored(said, &data.plan, &data.usage)
        };
        let recorded = bench.harness.history.as_ref().map(|history| Recorded {
            history: Arc::clone(history),
            owner: store.data().binding.history_owner(),
            character: store.data().binding.character.clone(),
            conversation: store.data().conversation_id.clone(),
        });
        let log = Arc::new(log);
        let approvals = Arc::new(PendingApprovals::default());
        let approval = ApprovalFactory {
            mode: approval_mode,
            ask_user: Arc::new(WebApproval {
                log: Arc::clone(&log),
                pending: Arc::clone(&approvals),
            }),
        };
        let queue = Queue::new(Arc::clone(&log));
        let record = Record {
            log: Arc::clone(&log),
            saved: saved.clone(),
            meta: Arc::new(Mutex::new(meta.clone())),
            timeline: Arc::new(Mutex::new(Timeline {
                lines: timeline,
                stale: false,
            })),
        };
        let (heard, waiting) = (record.clone(), queue.clone());
        let events = Arc::clone(&log);
        let text = Arc::clone(&log);
        let mut conversation = opening.open_in(
            store,
            bench.harness,
            Arc::clone(bench.mcp),
            &approval,
            |agent| {
                agent
                    .with_event_listener(Arc::new(move |event| events.record(event)))
                    .with_text_listener(Arc::new(move |delta| text.text_delta(delta)))
                    .with_interjections(Arc::new(move || heard.interject(waiting.take())))
            },
        );

        // The session tools know by it which session calls them.
        conversation.context.session.clone_from(&meta.id);
        let context = &conversation.context;
        let preset = meta
            .request
            .preset
            .clone()
            .unwrap_or_else(|| DEFAULT_PRESET.to_string());
        let chosen = Chosen {
            preset: preset.clone(),
            model: conversation.selection.describe(),
            endpoint: endpoint.clone(),
        };
        let info =
            SessionInfo {
                id: meta.id.clone(),
                user: context.user_id.clone(),
                environment: context.environment.clone(),
                workspace: context.workspace.clone(),
                branch: None,
                worktree: meta.request.worktree.clone(),
                preset,
                character: meta.request.character.clone().unwrap_or_else(|| {
                    crate::infrastructure::character::FIRST_CHARACTER.to_string()
                }),
                model: conversation.selection.describe(),
                endpoint,
                allow_writes: context.allow_writes,
                allow_exec: context.allow_exec,
                approval_mode,
                created_at_unix: meta.created_at_unix,
                title: meta.title.clone(),
                updated_at_unix: meta.updated_at_unix,
                saved: saved.is_some(),
            };
        Ok(Arc::new(Self {
            info,
            log,
            approvals,
            turns: Turns::new(conversation),
            queue,
            approval,
            chosen: Mutex::new(chosen),
            saved,
            meta: record.meta,
            timeline: record.timeline,
            recorded,
            agent_turn: Arc::default(),
        }))
    }

    /// Name the session, instead of by its first message.
    pub(super) fn set_title(&self, title: &str) {
        self.meta
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .title = title_from(title);
    }

    /// The title as it is now; empty before the first message.
    pub(super) fn title(&self) -> String {
        self.meta
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .title
            .clone()
    }

    /// Whether the conversation can be changed now.
    #[cfg(test)]
    pub(super) fn is_between_turns(&self) -> bool {
        self.turns.between_turns().is_ok() && self.queue.is_idle()
    }

    /// Whether the last turn, which may still run, was started by the agent
    /// of another session.
    pub(super) fn agent_turn(&self) -> bool {
        self.agent_turn.load(Ordering::SeqCst)
    }

    /// Delete the raw history kept here of the session's conversation, after
    /// it ended. What was sent to chronotope is deleted by what this returns.
    pub(super) fn erase_history(&self) -> Result<Option<Erasure>> {
        let Some(recorded) = &self.recorded else {
            return Ok(None);
        };
        let id = &recorded.conversation;
        let owners = recorded
            .history
            .mark_erased(&self.info.user, &recorded.owner, id)
            .with_context(|| {
                // The session is deleted all the same, and nothing tries this again.
                let character = match recorded.character.as_str() {
                    "" => String::new(),
                    character => format!(" --character {character}"),
                };
                format!(
                    "会話 {id} の履歴を消せませんでした。自動では消し直しません。\
                     原因を直してから `ano history{character} delete {id}` で消してください"
                )
            })?;
        Ok(Some(Erasure {
            history: Arc::clone(&recorded.history),
            owners,
        }))
    }

    /// The saved files of the session, deleted after it ended.
    pub(super) fn forget(&self) -> Result<()> {
        match &self.saved {
            Some(saved) => saved.remove(self.id()),
            None => Ok(()),
        }
    }

    pub(super) fn id(&self) -> &str {
        &self.info.id
    }

    pub(super) fn status(&self) -> SessionStatusView {
        let mut info = self.info.clone();
        {
            let meta = self
                .meta
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            info.title.clone_from(&meta.title);
            info.updated_at_unix = meta.updated_at_unix;
        }
        {
            let chosen = self
                .chosen
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            info.preset.clone_from(&chosen.preset);
            info.model.clone_from(&chosen.model);
            info.endpoint.clone_from(&chosen.endpoint);
        }
        info.branch = info.workspace.as_deref().and_then(git_branch);
        SessionStatusView {
            info,
            progress: self.log.progress(),
            waiting_approval: !self.approvals.targets().is_empty(),
        }
    }

    /// Send what the user said. While a turn runs it waits: the agent takes
    /// it between two of its steps, or it starts the next turn. Otherwise it
    /// starts a turn, and the caller spawns the returned future, which runs
    /// that turn and those that follow from what waited.
    pub(super) fn send_message(
        &self,
        said: Said,
    ) -> Result<Option<impl Future<Output = ()> + Send + 'static>, SendRefused> {
        match self.queue.admit(said) {
            Admission::Start(said, working) => self
                .run_turns(said, working)
                .map(Some)
                .map_err(SendRefused::Turn),
            Admission::Waits => Ok(None),
            Admission::Full => Err(SendRefused::Full),
        }
    }

    /// Start a turn with `text` that the agent of the session titled `from`
    /// wrote, unless one runs: it never waits, nor joins a turn of the
    /// user's. It is shown and kept as such, never as the user's words, and
    /// the turn cannot start or message other sessions, so that sessions do
    /// not keep each other going without the user.
    pub(super) fn start_agent_turn(
        &self,
        text: String,
        from: String,
    ) -> Result<impl Future<Output = ()> + Send + 'static, TurnRefused> {
        let working = self.queue.start().ok_or(TurnRefused::Busy)?;
        self.run_turns(Said::by_agent(text, from), working)
    }

    /// Take the conversation back to before `turn`, between turns. Returns
    /// what the user said in that turn, to say it differently. What the
    /// turns taken back did, such as changes of files, is not undone.
    pub(super) fn rewind(&self, turn: &str) -> Result<String, RewindRefused> {
        let mut conversation = self.turns.between_turns().map_err(RewindRefused::Turn)?;
        let taken = self.take_back(&mut conversation, turn)?;
        Ok(typed_in_first_turn(&taken))
    }

    /// Take the conversation back to before `turn`, and run that turn again
    /// with what was said in it. The caller spawns the returned future, as
    /// that of `send_message`.
    pub(super) fn rerun(
        &self,
        turn: &str,
        spoken: bool,
    ) -> Result<impl Future<Output = ()> + Send + 'static, RewindRefused> {
        // Taken before going back, so nothing else is said in between.
        let working = self
            .queue
            .start()
            .ok_or(RewindRefused::Turn(TurnRefused::Busy))?;
        let mut next = self.turns.start().map_err(RewindRefused::Turn)?;
        let taken = self.take_back(next.conversation(), turn)?;
        let mut said: Vec<Said> = first_turn(&taken)
            // What an agent wrote stays that: it must not pass for the
            // user's words.
            .map(|line| {
                let mut said = Said::new(line.text.clone(), spoken);
                said.from.clone_from(&line.from);
                said
            })
            .collect();
        // What the user said while an agent's turn ran joins it again as
        // theirs, rather than starting it as the agent's.
        let joined = if by_agent(&said) {
            said.split_off(1)
        } else {
            Vec::new()
        };
        let work = self.work(next, said, working);
        self.queue.wait_again(joined);
        Ok(work)
    }

    /// Take back `turn` and what followed it. Returns what was said since.
    fn take_back(
        &self,
        conversation: &mut Conversation,
        turn: &str,
    ) -> Result<Vec<Line>, RewindRefused> {
        let record = self.record();
        if record.position(turn).is_none() {
            return Err(RewindRefused::Unknown);
        }
        conversation.rewind(turn).map_err(RewindRefused::Failed)?;
        Ok(record.take_back(turn, conversation.store.data()))
    }

    /// Copy the conversation, or what it was before the turn `before`, for a
    /// session of its own; between turns.
    pub(super) fn copy(&self, before: Option<&str>) -> Result<SessionCopy, RewindRefused> {
        let conversation = self.turns.between_turns().map_err(RewindRefused::Turn)?;
        let store = conversation.store.as_ref();
        let record = self.record();
        let mut timeline = record.timeline().lines.clone();
        let mut data = match before {
            Some(turn) => {
                let start = record.position(turn).ok_or(RewindRefused::Unknown)?;
                timeline.truncate(start);
                store.before_turn(turn).map_err(RewindRefused::Failed)?
            }
            None => store.data().clone(),
        };
        data.branch_off();
        let mut meta = self
            .meta
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        // With nothing said yet, the first message names it.
        meta.title = if timeline.is_empty() {
            String::new()
        } else {
            branch_title(&meta.title)
        };
        meta.id = Uuid::new_v4().to_string();
        meta.created_at_unix = unix_now();
        meta.updated_at_unix = meta.created_at_unix;
        Ok(SessionCopy {
            meta,
            source: self.id().to_string(),
            data,
            timeline,
        })
    }

    /// Run a turn with `said`, and those that follow from what waited.
    fn run_turns(
        &self,
        said: Said,
        working: Working,
    ) -> Result<impl Future<Output = ()> + Send + 'static, TurnRefused> {
        let turn = self.turns.start()?;
        Ok(self.work(turn, vec![said], working))
    }

    /// Run `turn` with `said`, and the turns that follow from what waited.
    fn work(
        &self,
        mut turn: Turn,
        mut said: Vec<Said>,
        mut working: Working,
    ) -> impl Future<Output = ()> + Send + 'static {
        let (turns, queue) = (self.turns.clone(), self.queue.clone());
        let agent_turn = Arc::clone(&self.agent_turn);
        let record = self.record();
        agent_turn.store(by_agent(&said), Ordering::SeqCst);
        record.start_turn(&mut said);
        async move {
            loop {
                // Only the user's messages wait, so one of an agent is alone.
                let from_agent = by_agent(&said);
                let instructions = if from_agent {
                    Some(SENT_BY_AGENT.to_string())
                } else {
                    said.iter()
                        .any(|said| said.spoken)
                        .then(|| SPOKEN_REPLY.to_string())
                };
                let approval_request = said
                    .first()
                    .filter(|_| from_agent)
                    .map(|said| format!("{SENT_BY_AGENT_REQUEST}{}", said.text));
                let id = said.first().and_then(|said| said.turn.clone());
                let input = said
                    .into_iter()
                    .map(|said| InputPart::Text(said.text))
                    .collect();
                let (conversation, outcome) = turn
                    .run(TurnInput {
                        input,
                        approval_request,
                        instructions,
                        from_agent,
                        turn: id,
                    })
                    .await;
                // What the user said for the turn they stopped must not start
                // another. What they say from here on does.
                queue.drop_if_stopped();
                record.finish_turn(conversation.store.as_ref(), outcome);
                let mut held = conversation;
                loop {
                    let Some((mut waiting, still, conversation)) = working.next(held) else {
                        return;
                    };
                    // Fails only when the session has ended.
                    let Ok(next) = turns.start_next(conversation) else {
                        return;
                    };
                    working = still;
                    // From here on stopping cancels the next turn; before, it
                    // had no turn to cancel.
                    if !queue.drop_if_stopped() {
                        agent_turn.store(by_agent(&waiting), Ordering::SeqCst);
                        record.start_turn(&mut waiting);
                        (turn, said) = (next, waiting);
                        break;
                    }
                    queue.show_dropped(&waiting);
                    held = next.release();
                }
            }
        }
    }

    fn record(&self) -> Record {
        Record {
            log: Arc::clone(&self.log),
            saved: self.saved.clone(),
            meta: Arc::clone(&self.meta),
            timeline: Arc::clone(&self.timeline),
        }
    }

    /// Continue the conversation with `preset`'s model, and keep that for
    /// when the session is opened again. Only between turns; nothing
    /// changes when a step fails.
    pub(super) fn set_preset(&self, config: &AppConfig, preset: &str) -> Result<()> {
        let mut layers = Vec::new();
        if preset != DEFAULT_PRESET {
            config.preset(preset)?;
            layers.push(ModelRequest::preset(preset));
        }
        let mut conversation = self
            .turns
            .between_turns()
            .map_err(|refused| match refused {
                TurnRefused::Busy => anyhow::anyhow!("the preset can change only between turns"),
                TurnRefused::Closed => refused.into(),
            })?;
        let conversation = &mut *conversation;
        let selection = switch_model(
            config,
            &layers,
            &[],
            &mut conversation.connections,
            &mut conversation.agent,
            conversation.store.as_mut(),
            |reviewer| self.approval.build(reviewer),
        )?;
        let endpoint = conversation.store.data().binding.endpoint.clone();
        conversation.selection = selection;
        *self
            .chosen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Chosen {
            preset: preset.to_string(),
            model: conversation.selection.describe(),
            endpoint,
        };
        let mut meta = self
            .meta
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        meta.request.preset = (preset != DEFAULT_PRESET).then(|| preset.to_string());
        if let Some(saved) = &self.saved {
            saved.write_meta(&meta)?;
        }
        Ok(())
    }

    /// Cancel the running turn. Completed actions are not undone. False
    /// when no turn runs.
    pub(super) fn cancel(&self) -> bool {
        // Noted first, so it also stops a turn about to start from what
        // waits.
        let working = self.queue.stop();
        self.turns.cancel() || working
    }

    /// Refuse further turns and cancel the running one.
    pub(super) fn close(&self) {
        self.turns.close();
    }

    /// End the session: close it, wait until its turn has stopped, and then
    /// tell the pages, so nothing follows `Closed`.
    pub(super) async fn end(&self) {
        self.turns.end().await;
        self.log.push(UiEvent::Closed);
    }
}

/// Whether an agent, not the user, wrote what starts a turn.
fn by_agent(said: &[Said]) -> bool {
    said.iter().any(|said| said.from.is_some())
}

/// Why a message was not taken.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum SendRefused {
    Turn(TurnRefused),
    /// Too many messages wait.
    Full,
}

/// Why a session did not go back.
#[derive(Debug)]
pub(super) enum RewindRefused {
    Turn(TurnRefused),
    /// The turn is not in the conversation (any more).
    Unknown,
    /// The conversation as it was cannot be read or saved; it is unchanged.
    Failed(anyhow::Error),
}

/// What was said in the turn that `lines` start with.
fn first_turn(lines: &[Line]) -> impl Iterator<Item = &Line> {
    lines
        .iter()
        .enumerate()
        .take_while(|(index, line)| *index == 0 || line.turn.is_none())
        .map(|(_, line)| line)
        .filter(|line| line.role == Role::User)
}

/// What the user typed in the turn that `lines` start with.
fn typed_in_first_turn(lines: &[Line]) -> String {
    first_turn(lines)
        .filter(|line| line.from.is_none())
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The title of a session that branched off the one titled `title`.
fn branch_title(title: &str) -> String {
    const MARK: &str = "（分岐）";
    let title = title.strip_suffix(MARK).unwrap_or(title);
    let title = cut_within(title, MAX_TITLE_CHARS - MARK.chars().count());
    format!("{title}{MARK}")
}

/// Where a session records what happens in its turns: for the pages that
/// show it, and in its files when it is kept. Clones share it.
#[derive(Clone)]
struct Record {
    log: Arc<EventLog>,
    saved: Option<Arc<SavedSessions>>,
    meta: Arc<Mutex<SavedMeta>>,
    timeline: Arc<Mutex<Timeline>>,
}

/// What was said in a session, oldest first.
#[derive(Default)]
struct Timeline {
    lines: Vec<Line>,
    /// Writing it failed, so its file differs: the next write replaces the
    /// file rather than adding to it.
    stale: bool,
}

impl Record {
    /// Start a turn with `said`, giving it an id.
    fn start_turn(&self, said: &mut [Said]) {
        if let Some(first) = said.first_mut() {
            first.turn = Some(Uuid::new_v4().to_string());
        }
        self.log
            .start_turn(&said.iter().map(Said::event).collect::<Vec<_>>());
        self.touch(said.first().map(|said| said.text.as_str()));
        for said in said {
            self.keep_said(said);
        }
    }

    fn timeline(&self) -> std::sync::MutexGuard<'_, Timeline> {
        self.timeline
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Where `turn` starts in the timeline.
    fn position(&self, turn: &str) -> Option<usize> {
        self.timeline()
            .lines
            .iter()
            .position(|line| line.turn.as_deref() == Some(turn))
    }

    /// The conversation went back to before `turn` and is now `data`. Returns
    /// what was said since.
    fn take_back(&self, turn: &str, data: &SessionData) -> Vec<Line> {
        let start = self.position(turn);
        let mut timeline = self.timeline();
        let taken = start
            .map(|start| timeline.lines.split_off(start))
            .unwrap_or_default();
        let kept = timeline.lines.iter().map(|line| line.event(data)).collect();
        self.log.rewind(turn, &data.plan, kept);
        {
            let mut meta = self
                .meta
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            // What named the session was taken back; the next message does.
            if timeline.lines.is_empty()
                && taken
                    .first()
                    .is_some_and(|line| title_from(&line.text) == meta.title)
            {
                meta.title.clear();
            }
            if let Some(saved) = &self.saved {
                let written = saved.write_timeline(&meta.id, &timeline.lines);
                timeline.stale = written.is_err();
                if let Err(error) = written {
                    eprintln!("warning: cannot save session {}: {error:#}", meta.id);
                }
            }
        }
        drop(timeline);
        self.touch(None);
        taken
    }

    /// The agent takes `said` while a turn runs.
    fn interject(&self, said: Vec<Said>) -> Interjection {
        for said in &said {
            self.log.push(said.event());
            self.keep_said(said);
        }
        Interjection {
            // The turn may have started without being asked to speak.
            notice: said
                .iter()
                .any(|said| said.spoken)
                .then(|| SPOKEN_FROM_HERE.to_string()),
            said: said.into_iter().map(|said| said.text).collect(),
        }
    }

    fn finish_turn(&self, store: &dyn ConversationStore, outcome: TurnOutcome) {
        let finished = match outcome {
            TurnOutcome::Completed(result) => {
                if !result.text.trim().is_empty() {
                    self.keep(Line {
                        role: Role::Assistant,
                        text: result.text.clone(),
                        from: None,
                        turn: None,
                    });
                }
                let finished = turn_finished(store, Some(&result), None, false);
                if !result.streamed && !result.text.trim().is_empty() {
                    self.log.flush_partial();
                    self.log.push(UiEvent::message(result.text));
                }
                finished
            }
            TurnOutcome::Failed(error) => {
                turn_finished(store, None, Some(format!("{error:#}")), false)
            }
            TurnOutcome::Cancelled(error) => {
                turn_finished(store, None, error.map(|error| format!("{error:#}")), true)
            }
        };
        self.log
            .finish_turn(finished, &store.data().plan, &store.data().usage);
        self.touch(None);
    }

    /// Note that the session was used now, taking its title from `text`
    /// when it has none, and keep that.
    fn touch(&self, text: Option<&str>) {
        let mut meta = self
            .meta
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        meta.updated_at_unix = unix_now();
        if let Some(text) = text.filter(|_| meta.title.is_empty()) {
            meta.title = title_from(text);
        }
        if let Some(saved) = &self.saved {
            if let Err(error) = saved.write_meta(&meta) {
                eprintln!("warning: cannot save session {}: {error:#}", meta.id);
            }
        }
    }

    fn keep_said(&self, said: &Said) {
        self.keep(Line {
            role: Role::User,
            text: said.text.clone(),
            from: said.from.clone(),
            turn: said.turn.clone(),
        });
    }

    fn keep(&self, line: Line) {
        let mut timeline = self.timeline();
        timeline.lines.push(line);
        if let Some(saved) = &self.saved {
            let id = self
                .meta
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .id
                .clone();
            let written = match timeline.lines.last() {
                Some(line) if !timeline.stale => saved.append_line(&id, line),
                _ => saved.write_timeline(&id, &timeline.lines),
            };
            timeline.stale = written.is_err();
            if let Err(error) = written {
                eprintln!("warning: cannot save session {id}: {error:#}");
            }
        }
    }
}

fn turn_finished(
    store: &dyn ConversationStore,
    result: Option<&crate::application::agent::AgentResult>,
    error: Option<String>,
    cancelled: bool,
) -> UiEvent {
    UiEvent::TurnFinished {
        outcome: result.map(|result| result.outcome),
        stop_reason: result.map(|result| result.stop_reason),
        usage: store.data().usage.clone(),
        error,
        cancelled,
    }
}

/// The character `id` of the user as a session keeps it: `None` for the
/// first one, otherwise the id of one that exists. A saved session
/// (`restoring`) whose character was removed goes on with the first one,
/// rather than not opening at all; one whose character cannot be looked up
/// now (the character is off, or its file unreadable) keeps it, so it is
/// not moved for good by something passing.
fn session_character(bench: &Workbench<'_>, id: &str, restoring: bool) -> Result<Option<String>> {
    let id = crate::infrastructure::character::canonical_id(id)?;
    if id.is_empty() {
        return Ok(None);
    }
    let found = match bench.harness.character.as_ref() {
        Some(store) => store.read_of(bench.user, id),
        None => Err(anyhow::anyhow!(
            "the character is disabled; turn on [character] in the settings"
        )),
    };
    match found {
        Ok(Some(_)) => Ok(Some(id.to_string())),
        Ok(None) if restoring => {
            eprintln!("warning: there is no character '{id}'; continuing with the first character");
            Ok(None)
        }
        Ok(None) => bail!("there is no character '{id}'"),
        Err(error) if restoring => {
            eprintln!("warning: the character '{id}' cannot be read: {error:#}");
            Ok(Some(id.to_string()))
        }
        Err(error) => Err(error),
    }
}

/// The model the user's character `id` talks through, when it has one that
/// the settings still have.
fn character_model(bench: &Workbench<'_>, id: &str) -> Option<String> {
    let store = bench.harness.character.as_ref()?;
    let character = match store.read_of(bench.user, id) {
        Ok(character) => character?,
        Err(error) => {
            eprintln!("warning: the character's model is not used: {error:#}");
            return None;
        }
    };
    let model = character.model;
    if model.is_empty() {
        return None;
    }
    if let Err(error) = bench.config.preset(&model) {
        eprintln!("warning: the character's model is not used: {error:#}");
        return None;
    }
    Some(model)
}

/// The settings of a session's runs and its model, as `ano chat` resolves
/// them from its options.
fn resolve_profile(
    bench: &Workbench<'_>,
    request: &NewSession,
) -> Result<(ExecutionProfile, ModelSelection)> {
    let config = bench.config;
    if let Some(name) = &request.environment {
        bail!(
            "named environments were removed; the session's environment '{name}' cannot be opened"
        );
    }
    if request.allow_exec && !CAN_START_PROCESSES {
        bail!("commands cannot be run on this device");
    }
    let mut profile = config.ad_hoc_profile(
        bench.user,
        WEB_ENVIRONMENT,
        &[],
        Permissions {
            workspace: None,
            allow_writes: request.allow_writes,
            allow_exec: request.allow_exec,
            approval_mode: request.approval_mode,
        },
    );
    profile.context.character = request.character.clone().unwrap_or_default();
    let layers: Vec<_> = request
        .preset
        .as_deref()
        .map(ModelRequest::preset)
        .into_iter()
        .collect();
    let selection = profile.choose_model(config, &layers)?;
    let workspace = resolve_folder(
        bench,
        request.workspace.as_deref(),
        request.create_workspace,
    )?;
    profile.context.workspace = Some(workspace);
    Ok((profile, selection))
}

/// The folder `path` that the page chose, canonical: from `~`, or relative
/// to the server's folder, which it is when empty. It must be one sessions
/// may work in. A missing one is made with `create`, and otherwise fails
/// with [`MissingWorkspace`].
pub(super) fn resolve_folder(
    bench: &Workbench<'_>,
    path: Option<&str>,
    create: bool,
) -> Result<PathBuf> {
    let path = path
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(expand_home)
        .transpose()?
        .map_or_else(
            || bench.default_workspace.to_path_buf(),
            |path| bench.default_workspace.join(path),
        );
    let inside_root = |canonical: &Path| {
        match bench.workspace_root {
        Some(root) if !canonical.starts_with(root) => bail!(
            "the workspace must be inside {} (start ano web with --allow-any-workspace to choose any folder): {}",
            root.display(),
            path.display()
        ),
        _ => Ok(()),
    }
    };
    let canonical = match std::fs::canonicalize(&path) {
        Ok(canonical) => canonical,
        // A folder the page chose may be created, where it may work.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let target = new_folder(&path)?;
            inside_root(&target)?;
            if !create {
                return Err(MissingWorkspace(target).into());
            }
            std::fs::create_dir_all(&target)
                .with_context(|| format!("failed to create {}", target.display()))?;
            std::fs::canonicalize(&target)?
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "workspace does not exist or cannot be accessed: {}",
                    path.display()
                )
            })
        }
    };
    if !canonical.is_dir() {
        bail!("workspace is not a directory: {}", path.display());
    }
    inside_root(&canonical)?;
    Ok(canonical)
}

/// Where the folder `path` would be created: its nearest existing ancestor,
/// resolved, followed by the names of the missing folders. Those must be
/// plain names; a `..` after a folder that does not exist yet could lead
/// anywhere.
/// The branch checked out in the repository `path` is in, read from its
/// files so it works where `git` cannot run: the name of the branch, or the
/// start of the commit when none is checked out. `None` outside a
/// repository.
fn git_branch(path: &Path) -> Option<String> {
    let dot_git = path
        .ancestors()
        .map(|folder| folder.join(".git"))
        .find(|dot_git| dot_git.exists())?;
    // A worktree or submodule has a file that names its git directory.
    let git_dir = if dot_git.is_file() {
        let text = std::fs::read_to_string(&dot_git).ok()?;
        let named = PathBuf::from(text.trim().strip_prefix("gitdir:")?.trim());
        dot_git.parent()?.join(named)
    } else {
        dot_git
    };
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let head = head.trim();
    match head.strip_prefix("ref:") {
        Some(reference) => {
            let reference = reference.trim();
            Some(
                reference
                    .strip_prefix("refs/heads/")
                    .unwrap_or(reference)
                    .to_string(),
            )
        }
        None => Some(head.chars().take(7).collect()).filter(|short: &String| !short.is_empty()),
    }
}

fn new_folder(path: &Path) -> Result<PathBuf> {
    let components: Vec<Component<'_>> = path.components().collect();
    let existing = (0..=components.len())
        .rev()
        .find(|&count| count > 0 && components[..count].iter().collect::<PathBuf>().exists())
        .context("no existing folder to create the workspace in")?;
    let mut target = std::fs::canonicalize(components[..existing].iter().collect::<PathBuf>())?;
    for component in &components[existing..] {
        match component {
            Component::Normal(name) => target.push(name),
            _ => bail!(
                "cannot create {}: it goes up from a folder that does not exist",
                path.display()
            ),
        }
    }
    Ok(target)
}

/// `path` with a leading `~` replaced by the home directory.
pub(super) fn expand_home(path: &str) -> Result<PathBuf> {
    let rest = match path.strip_prefix('~') {
        Some("") => "",
        Some(rest) if rest.starts_with(['/', std::path::MAIN_SEPARATOR]) => &rest[1..],
        _ => return Ok(PathBuf::from(path)),
    };
    let home = std::env::home_dir().context("cannot expand '~': the home directory is unknown")?;
    Ok(home.join(rest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::registry::ToolRegistry;
    use crate::infrastructure::mcp::McpPool;

    fn resolve(
        config: &AppConfig,
        default_workspace: &Path,
        request: NewSession,
    ) -> Result<(ExecutionProfile, ModelSelection)> {
        let harness = Harness::bare(ToolRegistry::new());
        let mcp: Arc<dyn McpGateway> = Arc::new(McpPool::new(Vec::new()));
        let bench = Workbench {
            config,
            harness: &harness,
            mcp: &mcp,
            user: "default",
            default_workspace,
            workspace_root: None,
        };
        resolve_profile(&bench, &request)
    }

    #[test]
    fn missing_folders_are_created_only_when_asked_and_only_inside_the_root() {
        let config = AppConfig::without_features();
        let root = tempfile::tempdir().unwrap();
        let canonical_root = std::fs::canonicalize(root.path()).unwrap();
        let harness = Harness::bare(ToolRegistry::new());
        let mcp: Arc<dyn McpGateway> = Arc::new(McpPool::new(Vec::new()));
        let resolve = |request: NewSession| {
            let bench = Workbench {
                config: &config,
                harness: &harness,
                mcp: &mcp,
                user: "default",
                default_workspace: root.path(),
                workspace_root: Some(&canonical_root),
            };
            resolve_profile(&bench, &request).map(|(profile, ..)| profile.context.workspace)
        };
        let at = |path: &str, create: bool| NewSession {
            workspace: Some(path.into()),
            create_workspace: create,
            ..NewSession::default()
        };

        // Asked first: nothing is created yet.
        let error = resolve(at("new/project", false)).unwrap_err();
        let missing = error.downcast_ref::<MissingWorkspace>().unwrap();
        assert_eq!(missing.0, canonical_root.join("new/project"));
        assert!(!root.path().join("new").exists());

        let created = resolve(at("new/project", true)).unwrap();
        assert_eq!(created, Some(canonical_root.join("new/project")));
        assert!(root.path().join("new/project").is_dir());

        // Never outside the root, and never by going up from a new folder.
        for path in ["../ano-outside-test", "other/../../ano-outside-test"] {
            let error = resolve(at(path, true)).unwrap_err();
            assert!(error.downcast_ref::<MissingWorkspace>().is_none(), "{path}");
        }
        assert!(!root.path().join("other").exists());
        assert!(!canonical_root
            .parent()
            .unwrap()
            .join("ano-outside-test")
            .exists());
    }

    #[test]
    fn the_page_chooses_workspaces_only_inside_the_root_unless_any_is_allowed() {
        let config = AppConfig::without_features();
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("project")).unwrap();
        let outside = tempfile::tempdir().unwrap();
        let canonical_root = std::fs::canonicalize(root.path()).unwrap();
        let harness = Harness::bare(ToolRegistry::new());
        let mcp: Arc<dyn McpGateway> = Arc::new(McpPool::new(Vec::new()));
        let resolve = |workspace_root: Option<&Path>, request: NewSession| {
            let bench = Workbench {
                config: &config,
                harness: &harness,
                mcp: &mcp,
                user: "default",
                default_workspace: root.path(),
                workspace_root,
            };
            resolve_profile(&bench, &request).map(|(profile, ..)| profile.context.workspace)
        };
        let at = |path: &Path| NewSession {
            workspace: Some(path.display().to_string()),
            ..NewSession::default()
        };
        let limited = Some(canonical_root.as_path());

        assert_eq!(
            resolve(limited, NewSession::default()).unwrap(),
            Some(canonical_root.clone())
        );
        assert_eq!(
            resolve(limited, at(&root.path().join("project"))).unwrap(),
            Some(canonical_root.join("project"))
        );
        // A relative path starts at the server's workspace.
        assert_eq!(
            resolve(limited, at(Path::new("project"))).unwrap(),
            Some(canonical_root.join("project"))
        );
        assert!(resolve(limited, at(Path::new(".."))).is_err());
        for escape in [outside.path().to_path_buf(), root.path().join("..")] {
            let error = resolve(limited, at(&escape)).unwrap_err().to_string();
            assert!(error.contains("--allow-any-workspace"), "{error}");
        }
        // Without a root, any folder.
        assert!(resolve(None, at(outside.path())).is_ok());
    }

    #[test]
    fn sessions_work_in_their_own_folder_with_the_permissions_chosen_for_them() {
        let config = AppConfig::parse("[agent]\nmodel = 'gpt-main'\n[providers.local]\nbase_url = 'http://127.0.0.1:1234/v1'\nmodel = 'qwen'\n[presets.quick]\nprovider = 'local'").unwrap();
        let server = tempfile::tempdir().unwrap();
        let chosen = tempfile::tempdir().unwrap();

        let (profile, selection) = resolve(
            &config,
            server.path(),
            NewSession {
                workspace: Some(chosen.path().display().to_string()),
                preset: Some("quick".into()),
                allow_writes: true,
                approval_mode: Some(ApprovalMode::Auto),
                ..NewSession::default()
            },
        )
        .unwrap();
        let context = &profile.context;
        assert_eq!(
            context.workspace,
            Some(std::fs::canonicalize(chosen.path()).unwrap())
        );
        assert_eq!(context.environment, WEB_ENVIRONMENT);
        assert!(context.allow_writes && !context.allow_exec);
        assert_eq!(profile.approval_mode, ApprovalMode::Auto);
        assert_eq!(selection.choice.provider, "local");
        assert_eq!(profile.settings.model, "qwen");

        let (profile, ..) = resolve(&config, server.path(), NewSession::default()).unwrap();
        assert_eq!(
            profile.context.workspace,
            Some(std::fs::canonicalize(server.path()).unwrap())
        );
        assert!(!profile.context.allow_writes);
        assert_eq!(profile.approval_mode, ApprovalMode::Auto);

        for invalid in [
            // Saved before environments were removed: never opened with
            // other permissions.
            NewSession {
                environment: Some("review".into()),
                ..NewSession::default()
            },
            NewSession {
                workspace: Some(chosen.path().join("missing").display().to_string()),
                ..NewSession::default()
            },
            NewSession {
                preset: Some("missing".into()),
                ..NewSession::default()
            },
        ] {
            assert!(resolve(&config, server.path(), invalid).is_err());
        }
    }

    #[test]
    fn the_branch_is_read_from_the_repository_files() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(git_branch(root.path()), None);

        let repo = root.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("src/inner")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/feature/x\n").unwrap();
        assert_eq!(git_branch(&repo).as_deref(), Some("feature/x"));
        assert_eq!(
            git_branch(&repo.join("src/inner")).as_deref(),
            Some("feature/x")
        );

        std::fs::write(repo.join(".git/HEAD"), "0123456789abcdef\n").unwrap();
        assert_eq!(git_branch(&repo).as_deref(), Some("0123456"));

        // A worktree names its git directory in a `.git` file.
        let worktree = root.path().join("worktree");
        std::fs::create_dir_all(repo.join(".git/worktrees/w")).unwrap();
        std::fs::write(repo.join(".git/worktrees/w/HEAD"), "ref: refs/heads/side\n").unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(worktree.join(".git"), "gitdir: ../repo/.git/worktrees/w\n").unwrap();
        assert_eq!(git_branch(&worktree).as_deref(), Some("side"));
    }

    #[test]
    fn a_leading_tilde_is_the_home_directory() {
        let home = std::env::home_dir().unwrap();
        assert_eq!(expand_home("~").unwrap(), home);
        assert_eq!(expand_home("~/src").unwrap(), home.join("src"));
        assert_eq!(expand_home("~src").unwrap(), PathBuf::from("~src"));
        assert_eq!(expand_home("/tmp").unwrap(), PathBuf::from("/tmp"));
    }
}
