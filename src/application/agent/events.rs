use crate::application::ports::ResponseDelta;
use crate::domain::{
    compaction::CompactionRecord,
    plan::{RunOutcome, TaskPlan},
    usage::{ApiOperation, StopReason, UsageSummary},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    ContextCompacted {
        round: usize,
        record: CompactionRecord,
    },
    UsageUpdated {
        round: usize,
        operation: ApiOperation,
        usage: UsageSummary,
    },
    ExecutionStopped {
        reason: StopReason,
        usage: UsageSummary,
    },
    PlanUpdated {
        round: usize,
        plan: TaskPlan,
    },
    AssistantProgress {
        round: usize,
        text: String,
        /// The text was already shown through the agent's text listener.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        streamed: bool,
    },
    /// What the run loop itself tells the user about the run, such as that
    /// it asked the model to change its approach. Not the model's words.
    RuntimeNotice {
        round: usize,
        text: String,
    },
    /// Summary of the model's reasoning, when `reasoning_summary` is set.
    ReasoningSummary {
        round: usize,
        text: String,
    },
    LocalToolCall {
        round: usize,
        /// The id the model gave the call, shared by its result and approval.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        name: String,
        arguments: Value,
    },
    LocalToolResult {
        round: usize,
        /// The id the model gave the call, shared by its result and approval.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        name: String,
        output: Value,
    },
    LocalToolBlocked {
        round: usize,
        /// The id the model gave the call, shared by its result and approval.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        name: String,
    },
    /// Decision on a local tool that requires approval, such as
    /// `workspace_exec`.
    LocalToolApproval {
        round: usize,
        /// The id the model gave the call, shared by its result and approval.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        name: String,
        approved: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    McpToolCall {
        round: usize,
        /// The id the model gave the call, shared by its result and approval.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        server_label: String,
        tool_name: String,
        arguments: Value,
    },
    McpToolResult {
        round: usize,
        /// The id the model gave the call, shared by its result and approval.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        server_label: String,
        tool_name: String,
        output: Value,
    },
    McpToolBlocked {
        round: usize,
        /// The id the model gave the call, shared by its result and approval.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        server_label: String,
        tool_name: String,
    },
    McpApproval {
        round: usize,
        /// The id the model gave the call, shared by its result and approval.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        server_label: String,
        tool_name: String,
        approved: bool,
        /// Present when the decision was explained, e.g. by automatic review.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// The settings of an MCP server do not let ano use it, so the run goes on
    /// without it. One that could not be reached is not reported: the run may
    /// not need it.
    McpServerUnavailable {
        server_label: String,
        error: String,
    },
    ToolSearch {
        round: usize,
        query: String,
        results: Vec<Value>,
    },
    /// `delegate_task` started a sub-agent. Its own events follow through
    /// the event listener but are not part of this run's events.
    SubagentStarted {
        round: usize,
        /// The id the model gave the call, shared by its result and approval.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        task: String,
        /// The model the sub-agent runs on.
        #[serde(default)]
        model: String,
    },
    SubagentFinished {
        round: usize,
        /// The id the model gave the call, shared by its result and approval.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        outcome: Option<RunOutcome>,
        usage: UsageSummary,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

/// Receives the text of the model's messages while it is generated. Only the
/// caller's run streams; sub-agents report through their final answer.
pub type TextListener = Arc<dyn Fn(ResponseDelta<'_>) + Send + Sync>;

/// Receives each event as soon as it happens, so progress is visible during a
/// long run and is not lost when the run fails.
pub type EventListener = Arc<dyn Fn(&AgentEvent) + Send + Sync>;

/// What the user said while a turn runs.
#[derive(Debug, Clone, Default)]
pub struct Interjection {
    /// The user's words, oldest first. Nothing joins the conversation when
    /// there are none.
    pub said: Vec<String>,
    /// What the model should know about them that the user did not say. It
    /// is given as a runtime notice, not as the user's words.
    pub notice: Option<String>,
}

/// Returns what the user said since it was last called. The run loop asks
/// before it sends tool results back to the model, and what is returned
/// joins the conversation there.
pub type Interjections = Arc<dyn Fn() -> Interjection + Send + Sync>;

/// Collects events from concurrently running tool calls. The listener is
/// called under the same lock, so it sees events one at a time and in the
/// same order as `AgentResult::events`.
pub(super) struct EventLog<'a> {
    events: Mutex<Vec<AgentEvent>>,
    listener: Option<&'a EventListener>,
}

impl<'a> EventLog<'a> {
    pub(super) fn new(listener: Option<&'a EventListener>) -> Self {
        Self {
            events: Mutex::new(Vec::new()),
            listener,
        }
    }

    pub(super) fn push(&self, event: AgentEvent) {
        let mut events = self
            .events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(listener) = self.listener {
            listener(&event);
        }
        events.push(event);
    }

    pub(super) fn into_events(self) -> Vec<AgentEvent> {
        self.events
            .into_inner()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}
