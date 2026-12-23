//! Conversations that a client runs turn by turn, as the web UI and editors
//! do: opened once, one turn at a time, cancellable, and ended once.

use super::{
    approval::ApprovalFactory,
    models::{Connections, RunModels},
    profile::ExecutionProfile,
    Harness,
};
use crate::{
    application::{
        agent::{Agent, AgentResult, RunRequest},
        input::InputPart,
        ports::{ConversationStore, McpGateway},
    },
    config::{AppConfig, ModelRequest, ModelSelection},
    domain::{
        session::{SessionBinding, SessionStatus},
        tool::ToolContext,
    },
    infrastructure::memory_store::MemoryConversation,
};
use anyhow::{Context, Result};
use std::sync::{Arc, Mutex};
use tokio::sync::{oneshot, OwnedMutexGuard};

/// What a turn needs exclusively: one turn runs at a time.
pub struct Conversation {
    pub agent: Agent,
    /// Where the conversation is kept: in memory, or in a session file for
    /// clients that keep conversations across restarts.
    pub store: Box<dyn ConversationStore>,
    pub context: ToolContext,
    /// The provider and model in use.
    pub selection: ModelSelection,
    /// Clients of the providers in use, shared when the model changes.
    pub connections: Connections,
}

impl Conversation {
    /// Go back to before `turn` (`TurnInput::turn`). What the turns taken
    /// back did is not undone.
    pub fn rewind(&mut self, turn: &str) -> Result<()> {
        self.agent.rewind(self.store.as_mut(), turn)
    }
}

/// A conversation before its agent is built: its run settings, with the
/// instructions of the workspace and the user's skills, and its models.
pub struct Opening {
    pub profile: ExecutionProfile,
    pub models: RunModels,
    pub endpoint: String,
    selection: ModelSelection,
    connections: Connections,
    binding: SessionBinding,
}

impl Opening {
    /// Add the instructions to `profile`, off the async runtime, and connect
    /// the models of `selection`; `base` is what the roles' `default` preset
    /// stands for. Skills that cannot be read are left out with a warning.
    pub async fn prepare(
        harness: &Harness,
        config: &AppConfig,
        mut profile: ExecutionProfile,
        selection: ModelSelection,
        base: &[ModelRequest],
    ) -> Result<Self> {
        let harness = harness.clone();
        let profile = tokio::task::spawn_blocking(move || {
            harness.add_instructions(&mut profile).map(|problems| {
                for problem in problems {
                    eprintln!("warning: {problem}");
                }
                profile
            })
        })
        .await
        .context("instructions task failed")??;
        let mut connections = Connections::default();
        let models = RunModels::resolve(config, base, &selection, &mut connections)?;
        let endpoint = models.main.client.base_url().to_string();
        let binding = SessionBinding::new(&profile.context, &endpoint)?;
        Ok(Self {
            profile,
            models,
            endpoint,
            selection,
            connections,
            binding,
        })
    }

    /// What a store of this conversation must be bound to: its user,
    /// environment, workspace, and endpoint.
    pub fn binding(&self) -> &SessionBinding {
        &self.binding
    }

    /// Build the conversation's agent, whose calls that need approval are
    /// answered as `approval` says; `wire` adds the client's listeners. The
    /// conversation is kept in memory.
    pub fn open(
        self,
        harness: &Harness,
        mcp: Arc<dyn McpGateway>,
        approval: &ApprovalFactory,
        wire: impl FnOnce(Agent) -> Agent,
    ) -> Conversation {
        let store = Box::new(MemoryConversation::new(self.binding.clone()));
        self.open_in(store, harness, mcp, approval, wire)
    }

    /// `open`, keeping the conversation in `store`, which is bound to
    /// `binding()` and may hold earlier turns to continue from.
    pub fn open_in(
        self,
        store: Box<dyn ConversationStore>,
        harness: &Harness,
        mcp: Arc<dyn McpGateway>,
        approval: &ApprovalFactory,
        wire: impl FnOnce(Agent) -> Agent,
    ) -> Conversation {
        let Self {
            profile,
            models,
            selection,
            connections,
            ..
        } = self;
        Conversation {
            agent: wire(harness.agent(&profile, models, mcp, approval)),
            store,
            context: profile.context,
            selection,
            connections,
        }
    }
}

/// Why a turn cannot start.
#[derive(Debug, PartialEq, Eq)]
pub enum TurnRefused {
    /// Another turn runs.
    Busy,
    /// The session ended.
    Closed,
}

impl std::fmt::Display for TurnRefused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Busy => "a turn is already running in this session",
            Self::Closed => "the session has ended",
        })
    }
}

impl std::error::Error for TurnRefused {}

/// A conversation with the turns that run in it. Clones share it.
#[derive(Clone)]
pub struct Turns {
    conversation: Arc<tokio::sync::Mutex<Conversation>>,
    control: Arc<Mutex<TurnControl>>,
}

/// Whether the session ended, and how to cancel its running turn. Kept
/// under one lock, so a turn never starts after the session ends.
#[derive(Default)]
struct TurnControl {
    closed: bool,
    cancel: Option<oneshot::Sender<()>>,
}

/// A turn that may run: it holds the conversation until it ends.
pub struct Turn {
    conversation: OwnedMutexGuard<Conversation>,
    cancelled: oneshot::Receiver<()>,
    _slot: CancelSlot,
}

/// Empties the cancellation slot of a turn once the turn is gone, also when
/// it is dropped before or while it runs.
struct CancelSlot(Arc<Mutex<TurnControl>>);

impl Drop for CancelSlot {
    fn drop(&mut self) {
        let mut control = lock_control(&self.0);
        // Only this turn's sender, whose receiver is gone by now: another
        // turn may have started once the conversation was released.
        if control
            .cancel
            .as_ref()
            .is_some_and(oneshot::Sender::is_closed)
        {
            control.cancel = None;
        }
    }
}

/// What a turn runs with; see the fields of the same names in `RunRequest`.
#[derive(Debug, Default)]
pub struct TurnInput {
    pub input: Vec<InputPart>,
    pub approval_request: Option<String>,
    /// Added to the agent's instructions for this turn only.
    pub instructions: Option<String>,
    /// Written by an agent rather than the user.
    pub from_agent: bool,
    /// The turn's name, with which the conversation can go back to before it
    /// (`Conversation::rewind`).
    pub turn: Option<String>,
}

/// How a turn ended.
pub enum TurnOutcome {
    /// The run ended.
    Completed(Box<AgentResult>),
    /// The run failed. The failure is recorded in the conversation; the next
    /// turn continues from it.
    Failed(anyhow::Error),
    /// The turn was cancelled; the error, if recording the interruption in
    /// the conversation failed.
    Cancelled(Option<anyhow::Error>),
}

impl Turns {
    pub fn new(conversation: Conversation) -> Self {
        Self {
            conversation: Arc::new(tokio::sync::Mutex::new(conversation)),
            control: Arc::default(),
        }
    }

    /// Take the conversation for a turn. It can be cancelled from the moment
    /// this returns, before it runs.
    pub fn start(&self) -> Result<Turn, TurnRefused> {
        let mut control = lock_control(&self.control);
        if control.closed {
            return Err(TurnRefused::Closed);
        }
        let conversation = Arc::clone(&self.conversation)
            .try_lock_owned()
            .map_err(|_| TurnRefused::Busy)?;
        Ok(self.turn(&mut control, conversation))
    }

    /// Start the next turn with the conversation the last one returned, so
    /// nothing comes in between.
    pub fn start_next(
        &self,
        conversation: OwnedMutexGuard<Conversation>,
    ) -> Result<Turn, TurnRefused> {
        let mut control = lock_control(&self.control);
        if control.closed {
            return Err(TurnRefused::Closed);
        }
        Ok(self.turn(&mut control, conversation))
    }

    fn turn(&self, control: &mut TurnControl, conversation: OwnedMutexGuard<Conversation>) -> Turn {
        let (cancel, cancelled) = oneshot::channel();
        control.cancel = Some(cancel);
        Turn {
            conversation,
            cancelled,
            _slot: CancelSlot(Arc::clone(&self.control)),
        }
    }

    /// The conversation, while no turn runs and the session has not ended.
    pub fn between_turns(&self) -> Result<tokio::sync::MutexGuard<'_, Conversation>, TurnRefused> {
        // Under the control's lock, as in `start`, so the session cannot end
        // in between.
        let control = lock_control(&self.control);
        if control.closed {
            return Err(TurnRefused::Closed);
        }
        self.conversation.try_lock().map_err(|_| TurnRefused::Busy)
    }

    /// Cancel the running turn. Completed actions are not undone. False
    /// when no turn runs.
    pub fn cancel(&self) -> bool {
        lock_control(&self.control)
            .cancel
            .take()
            .is_some_and(|cancel| cancel.send(()).is_ok())
    }

    /// Refuse further turns and cancel the running one.
    pub fn close(&self) {
        let mut control = lock_control(&self.control);
        control.closed = true;
        if let Some(cancel) = control.cancel.take() {
            cancel.send(()).ok();
        }
    }

    /// Close, and wait until the running turn has stopped.
    pub async fn end(&self) {
        self.close();
        drop(self.conversation.lock().await);
    }
}

fn lock_control(control: &Mutex<TurnControl>) -> std::sync::MutexGuard<'_, TurnControl> {
    control
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Turn {
    /// The conversation the turn holds, before it runs.
    pub fn conversation(&mut self) -> &mut Conversation {
        &mut self.conversation
    }

    /// Give the conversation back without running the turn.
    pub fn release(self) -> OwnedMutexGuard<Conversation> {
        self.conversation
    }

    /// Run the turn with `input` until it ends or is cancelled. A cancelled
    /// turn is recorded as interrupted. Returns the conversation, which stays
    /// taken until it is dropped, with how the turn ended.
    pub async fn run(self, input: TurnInput) -> (OwnedMutexGuard<Conversation>, TurnOutcome) {
        let TurnInput {
            input,
            approval_request,
            instructions,
            from_agent,
            turn,
        } = input;
        let Self {
            mut conversation,
            cancelled,
            _slot,
        } = self;
        let Conversation {
            agent,
            store,
            context,
            ..
        } = &mut *conversation;
        let request = RunRequest {
            input,
            raw_input: None,
            context: context.clone(),
            goal: None,
            approval_request,
            instructions,
            from_agent,
        };
        if let Some(turn) = &turn {
            store.checkpoint(turn);
        }
        // A dropped sender cancels as well. Cancellation comes first, so a
        // turn cancelled before it ran does not start.
        let outcome = tokio::select! {
            biased;
            _ = cancelled => None,
            result = agent.run_in_session(request, store.as_mut()) => Some(result),
        };
        let outcome = match outcome {
            Some(Ok(result)) => TurnOutcome::Completed(Box::new(result)),
            Some(Err(error)) => TurnOutcome::Failed(error),
            None => TurnOutcome::Cancelled(
                (store.data().status == SessionStatus::Running)
                    .then(|| store.fail("Interrupted by the user."))
                    .and_then(Result::err),
            ),
        };
        (conversation, outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        application::{approval::AlwaysApprove, registry::ToolRegistry},
        domain::policy::UserPolicy,
        infrastructure::{mcp::McpPool, openai::OpenAiClient},
    };
    use serde_json::json;

    /// A conversation whose model is never reached: the turns of these
    /// tests are cancelled before they run.
    fn turns() -> Turns {
        let config =
            AppConfig::parse("[agent]\nmodel = 'm'\n[api]\nbase_url = 'http://127.0.0.1:9/v1'")
                .unwrap();
        let agent = Agent::new(
            OpenAiClient::new("", "http://127.0.0.1:9/v1"),
            Default::default(),
            Arc::new(McpPool::new(Vec::new())),
            ToolRegistry::new(),
            UserPolicy::default(),
            Arc::new(AlwaysApprove),
        );
        let context = ToolContext::default();
        let binding = SessionBinding::new(&context, "http://127.0.0.1:9/v1").unwrap();
        Turns::new(Conversation {
            agent,
            store: Box::new(MemoryConversation::new(binding)),
            context,
            selection: config.select_model(&[]).unwrap(),
            connections: Connections::default(),
        })
    }

    #[tokio::test]
    async fn one_turn_runs_at_a_time_and_cancellation_ends_with_the_turn() {
        let turns = turns();
        assert!(!turns.cancel());
        let turn = turns.start().unwrap();
        assert_eq!(turns.start().err(), Some(TurnRefused::Busy));
        assert_eq!(turns.between_turns().err(), Some(TurnRefused::Busy));

        // Cancelled before it ran, the turn does not start.
        assert!(turns.cancel());
        let (conversation, outcome) = turn.run(TurnInput::default()).await;
        assert!(matches!(outcome, TurnOutcome::Cancelled(None)));
        assert_eq!(conversation.store.data().status, SessionStatus::Ready);
        drop(conversation);

        assert!(!turns.cancel());
        assert!(turns.between_turns().is_ok());
    }

    #[tokio::test]
    async fn a_cancelled_turn_records_an_unfinished_conversation_as_failed() {
        let turns = turns();
        turns
            .between_turns()
            .unwrap()
            .store
            .begin_turn(&json!([{"role": "user", "content": "hello"}]))
            .unwrap();
        let turn = turns.start().unwrap();
        turns.cancel();
        let (conversation, outcome) = turn.run(TurnInput::default()).await;
        assert!(matches!(outcome, TurnOutcome::Cancelled(None)));
        assert_eq!(conversation.store.data().status, SessionStatus::Failed);
    }

    #[tokio::test]
    async fn a_dropped_turn_leaves_nothing_to_cancel() {
        let turns = turns();
        drop(turns.start().unwrap());
        assert!(!turns.cancel());

        let turn = turns.start().unwrap();
        assert!(turns.cancel());
        drop(turn);
        assert!(turns.start().is_ok());
    }

    #[tokio::test]
    async fn an_ended_session_refuses_turns_and_changes() {
        let turns = turns();
        turns.end().await;
        assert_eq!(turns.start().err(), Some(TurnRefused::Closed));
        assert_eq!(turns.between_turns().err(), Some(TurnRefused::Closed));
    }
}
