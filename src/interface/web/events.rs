//! What a session shows in the browser: a numbered log of its events, which
//! a page that connects or reconnects reads from where it left off, and the
//! text of the message being generated, which is sent as it grows but not
//! kept in the log.

use super::markdown;
use crate::{
    application::{agent::AgentEvent, ports::ResponseDelta},
    domain::{
        plan::{RunOutcome, TaskPlan},
        usage::{StopReason, UsageSummary},
    },
    interface::summarize_event,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tokio::sync::broadcast;

/// Events kept per session for pages that connect later.
const MAX_LOGGED_EVENTS: usize = 5000;
/// Live updates a slow page may fall behind by before it reconnects.
const BROADCAST_CAPACITY: usize = 1024;
/// Longer fields of agent events (tool arguments and outputs) are cut.
const MAX_EVENT_FIELD_CHARS: usize = 4000;

/// An event of a session, as the page receives it.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum UiEvent {
    UserMessage {
        text: String,
        /// The id of the `MessageQueued` it was, when it waited.
        #[serde(skip_serializing_if = "Option::is_none")]
        queued: Option<String>,
        /// The title of the user's session whose agent sent it, when it was
        /// not typed by the user.
        #[serde(skip_serializing_if = "Option::is_none")]
        from: Option<String>,
        /// The id of the turn it starts, with which the page can go back to
        /// before it.
        #[serde(skip_serializing_if = "Option::is_none")]
        turn: Option<String>,
    },
    /// What the user said while a turn runs: it waits until the agent takes
    /// it (`UserMessage`) or it is dropped.
    MessageQueued {
        id: String,
        text: String,
    },
    /// A waiting message that is not sent after all, because the user
    /// stopped the turn or the session ended.
    MessageDropped {
        id: String,
        text: String,
    },
    TurnStarted,
    /// What the model thought before it went on (its reasoning text, when
    /// the endpoint streams it).
    Thinking {
        text: String,
    },
    /// A complete message of the model, with its Markdown as HTML.
    Message {
        text: String,
        html: String,
    },
    /// An event of the run loop, with long fields cut to a preview.
    Agent {
        event: Value,
    },
    ApprovalRequested {
        id: String,
        /// An MCP call rather than a local tool.
        mcp: bool,
        target: String,
        arguments: Value,
    },
    ApprovalResolved {
        id: String,
        approved: bool,
    },
    TurnFinished {
        #[serde(skip_serializing_if = "Option::is_none")]
        outcome: Option<RunOutcome>,
        #[serde(skip_serializing_if = "Option::is_none")]
        stop_reason: Option<StopReason>,
        /// The conversation's usage so far.
        usage: UsageSummary,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        cancelled: bool,
    },
    /// The conversation went back to before `turn`: the message that
    /// started it and all that follows it are no longer part of it.
    Rewound {
        turn: String,
        /// The plan as it was then.
        plan: TaskPlan,
    },
    /// The page starts over with what was said before, which follows up to a
    /// `Rewound`.
    Reset,
    /// The session was deleted; no more events follow.
    Closed,
}

impl UiEvent {
    /// What the user said, sent without waiting.
    #[cfg(test)]
    pub(super) fn said(text: String) -> Self {
        Self::UserMessage {
            text,
            queued: None,
            from: None,
            turn: None,
        }
    }

    pub(super) fn message(text: String) -> Self {
        let html = markdown::render(&text);
        Self::Message { text, html }
    }
}

/// One server-sent event: numbered when it is kept in the log, so the page
/// can resume after it.
#[derive(Debug, Clone)]
pub(super) struct Outgoing {
    pub(super) id: Option<u64>,
    pub(super) data: Arc<str>,
}

/// A message of a session's conversation.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(super) struct Said {
    /// `user`, `assistant`, or `other_session` for the agent of another of
    /// the user's sessions.
    pub(super) role: &'static str,
    pub(super) text: String,
}

/// What the page shows outside the timeline.
#[derive(Debug, Clone, Default, Serialize)]
pub(super) struct Progress {
    pub(super) running: bool,
    pub(super) plan: Option<TaskPlan>,
    pub(super) usage: UsageSummary,
}

#[derive(Default)]
struct LogState {
    next_id: u64,
    /// The last event dropped from `events` because there were too many.
    dropped: u64,
    events: VecDeque<Outgoing>,
    /// The message being generated.
    partial: String,
    /// The reasoning being streamed.
    reasoning: String,
    /// Reasoning was streamed since the last reasoning summary, which then
    /// repeats it.
    reasoning_streamed: bool,
    progress: Progress,
}

pub(super) struct EventLog {
    state: Mutex<LogState>,
    sender: broadcast::Sender<Outgoing>,
}

impl Default for EventLog {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            sender: broadcast::channel(BROADCAST_CAPACITY).0,
        }
    }
}

impl EventLog {
    fn lock(&self) -> std::sync::MutexGuard<'_, LogState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(super) fn push(&self, event: UiEvent) {
        let mut state = self.lock();
        self.push_locked(&mut state, &event);
    }

    fn push_locked(&self, state: &mut LogState, event: &UiEvent) {
        // Reasoning ends when anything else happens, and comes before it.
        if !matches!(event, UiEvent::Thinking { .. }) {
            self.flush_reasoning(state);
        }
        state.next_id += 1;
        let outgoing = Outgoing {
            id: Some(state.next_id),
            data: serialize(event),
        };
        state.events.push_back(outgoing.clone());
        if state.events.len() > MAX_LOGGED_EVENTS {
            let oldest = state.events.pop_front();
            state.dropped = oldest.and_then(|event| event.id).unwrap_or(state.dropped);
        }
        // Nobody may be listening.
        self.sender.send(outgoing).ok();
    }

    fn send_transient(&self, data: Value) {
        self.sender
            .send(Outgoing {
                id: None,
                data: data.to_string().into(),
            })
            .ok();
    }

    /// Text the model streams. A finished message joins the log.
    pub(super) fn text_delta(&self, delta: ResponseDelta<'_>) {
        let mut state = self.lock();
        match delta {
            ResponseDelta::Text(text) => {
                self.flush_reasoning(&mut state);
                state.partial.push_str(text);
                self.send_transient(json!({"type": "delta", "text": text}));
            }
            ResponseDelta::MessageDone => self.flush_locked(&mut state),
            ResponseDelta::Reasoning(text) => {
                state.reasoning.push_str(text);
                self.send_transient(json!({"type": "reasoning", "text": text}))
            }
        }
    }

    /// Keep the streamed reasoning in the log.
    fn flush_reasoning(&self, state: &mut LogState) {
        let text = std::mem::take(&mut state.reasoning);
        if !text.trim().is_empty() {
            state.reasoning_streamed = true;
            self.push_locked(state, &UiEvent::Thinking { text });
        }
    }

    /// Keep a message that was cut off, e.g. by cancellation, in the log.
    pub(super) fn flush_partial(&self) {
        let mut state = self.lock();
        self.flush_locked(&mut state);
    }

    fn flush_locked(&self, state: &mut LogState) {
        let text = std::mem::take(&mut state.partial);
        if !text.trim().is_empty() {
            self.push_locked(state, &UiEvent::message(text));
        }
    }

    /// An event of the run loop.
    pub(super) fn record(&self, event: &AgentEvent) {
        let mut state = self.lock();
        match event {
            // Streamed messages are already in the log.
            AgentEvent::AssistantProgress { streamed: true, .. } => return,
            AgentEvent::AssistantProgress { text, .. } => {
                self.push_locked(&mut state, &UiEvent::message(text.clone()));
                return;
            }
            // The summary of reasoning that was not streamed is shown as
            // thinking; streamed reasoning already is.
            AgentEvent::ReasoningSummary { text, .. } => {
                self.flush_reasoning(&mut state);
                if !std::mem::take(&mut state.reasoning_streamed) {
                    self.push_locked(&mut state, &UiEvent::Thinking { text: text.clone() });
                }
                return;
            }
            AgentEvent::PlanUpdated { plan, .. } => state.progress.plan = Some(plan.clone()),
            _ => {}
        }
        let event = UiEvent::Agent {
            event: summarize_event(event, MAX_EVENT_FIELD_CHARS),
        };
        self.push_locked(&mut state, &event);
    }

    /// Start a turn with what was said (`UserMessage`s).
    pub(super) fn start_turn(&self, said: &[UiEvent]) {
        let mut state = self.lock();
        state.progress.running = true;
        state.reasoning_streamed = false;
        for message in said {
            self.push_locked(&mut state, message);
        }
        self.push_locked(&mut state, &UiEvent::TurnStarted);
    }

    /// End the turn with `finished` (a `TurnFinished`), taking the plan and
    /// usage from the conversation.
    pub(super) fn finish_turn(&self, finished: UiEvent, plan: &TaskPlan, usage: &UsageSummary) {
        let mut state = self.lock();
        self.flush_locked(&mut state);
        state.progress.running = false;
        state.progress.plan = Some(plan.clone());
        state.progress.usage = usage.clone();
        self.push_locked(&mut state, &finished);
    }

    /// Take back `turn` and what followed. `kept` is what was said before
    /// it, with which the log starts over when it no longer holds the
    /// beginning of the turn.
    pub(super) fn rewind(&self, turn: &str, plan: &TaskPlan, kept: Vec<UiEvent>) {
        let mut state = self.lock();
        let start = state.events.iter().position(|event| {
            // Few events name the turn, so few are parsed.
            event.data.contains(turn)
                && serde_json::from_str::<Value>(&event.data)
                    .is_ok_and(|event| event["type"] == "user_message" && event["turn"] == turn)
        });
        state.progress.plan = Some(plan.clone());
        // Ids go on from the last one, so a page that reconnects after an
        // event taken back still gets what follows.
        match start {
            Some(start) => state.events.truncate(start),
            None => {
                state.events.clear();
                state.dropped = 0;
                self.push_locked(&mut state, &UiEvent::Reset);
                for event in &kept {
                    self.push_locked(&mut state, event);
                }
            }
        }
        let rewound = UiEvent::Rewound {
            turn: turn.to_string(),
            plan: plan.clone(),
        };
        self.push_locked(&mut state, &rewound);
    }

    /// A log for a conversation kept from before: what was said in it
    /// (`timeline`, oldest first), with the plan and usage. What the agent
    /// did in between is not kept, so it is not shown.
    pub(super) fn restored(timeline: Vec<UiEvent>, plan: &TaskPlan, usage: &UsageSummary) -> Self {
        let log = Self::default();
        {
            let mut state = log.lock();
            for event in &timeline {
                log.push_locked(&mut state, event);
            }
            if !plan.steps.is_empty() {
                state.progress.plan = Some(plan.clone());
            }
            state.progress.usage = usage.clone();
        }
        log
    }

    pub(super) fn progress(&self) -> Progress {
        self.lock().progress.clone()
    }

    /// What follows from now on, for waiting until something changes.
    pub(super) fn watch(&self) -> broadcast::Receiver<Outgoing> {
        self.sender.subscribe()
    }

    /// The last `limit` messages of the user and the agent, oldest first,
    /// and how the last turn ended (`None` while one runs, and before the
    /// first one since the server started).
    pub(super) fn recent(&self, limit: usize) -> (Vec<Said>, Option<Value>) {
        let state = self.lock();
        let mut said = Vec::new();
        let mut ended = None;
        for event in state.events.iter().rev() {
            if said.len() >= limit {
                break;
            }
            let Ok(mut event) = serde_json::from_str::<Value>(&event.data) else {
                continue;
            };
            match event["type"].as_str() {
                Some("user_message") => said.push(Said {
                    role: if event["from"].is_null() {
                        "user"
                    } else {
                        "other_session"
                    },
                    text: event["text"].as_str().unwrap_or_default().to_string(),
                }),
                Some("message") => said.push(Said {
                    role: "assistant",
                    text: event["text"].as_str().unwrap_or_default().to_string(),
                }),
                Some("turn_finished") if ended.is_none() && !state.progress.running => {
                    // The type says nothing, and the usage is the page's.
                    if let Some(event) = event.as_object_mut() {
                        event.remove("type");
                        event.remove("usage");
                    }
                    ended = Some(event);
                }
                _ => {}
            }
        }
        said.reverse();
        (said, ended)
    }

    /// The logged events after `after`, the message being generated, and a
    /// receiver of what follows, with nothing lost or repeated between them.
    /// When events after `after` were already dropped from the log, the
    /// backlog starts with a `reset`: the page rebuilds from the events kept,
    /// and `truncated` tells it that older ones are missing.
    pub(super) fn subscribe(&self, after: u64) -> (Vec<Outgoing>, broadcast::Receiver<Outgoing>) {
        let state = self.lock();
        let mut backlog = Vec::new();
        if state.dropped > after {
            backlog.push(Outgoing {
                id: None,
                data: json!({
                    "type": "reset",
                    "truncated": true,
                    "progress": state.progress,
                })
                .to_string()
                .into(),
            });
        }
        backlog.extend(
            state
                .events
                .iter()
                .filter(|event| event.id.is_some_and(|id| id > after))
                .cloned(),
        );
        if !state.reasoning.is_empty() {
            backlog.push(Outgoing {
                id: None,
                data: json!({"type": "reasoning_partial", "text": state.reasoning})
                    .to_string()
                    .into(),
            });
        }
        if !state.partial.is_empty() {
            backlog.push(Outgoing {
                id: None,
                data: json!({"type": "partial", "text": state.partial})
                    .to_string()
                    .into(),
            });
        }
        (backlog, self.sender.subscribe())
    }

    /// [`Self::subscribe`] for a page that followed another log, the
    /// session's before the server was restarted: it starts over with this
    /// one. What ran then may not be in it, so the `reset` says how the
    /// session is now.
    pub(super) fn subscribe_anew(&self) -> (Vec<Outgoing>, broadcast::Receiver<Outgoing>) {
        let (mut backlog, receiver) = self.subscribe(0);
        let reset = json!({"type": "reset", "progress": self.progress()});
        backlog.insert(
            0,
            Outgoing {
                id: None,
                data: reset.to_string().into(),
            },
        );
        (backlog, receiver)
    }
}

fn serialize(event: &UiEvent) -> Arc<str> {
    serde_json::to_string(event)
        .unwrap_or_else(|_| r#"{"type":"unknown"}"#.to_string())
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn types(events: &[Outgoing]) -> Vec<String> {
        events
            .iter()
            .map(|event| {
                let value: Value = serde_json::from_str(&event.data).unwrap();
                value["type"].as_str().unwrap().to_string()
            })
            .collect()
    }

    #[test]
    fn reconnecting_pages_resume_after_their_last_event_and_see_the_partial_message() {
        let log = EventLog::default();
        log.start_turn(&[UiEvent::said("hello".into())]);
        log.text_delta(ResponseDelta::Text("Hi"));
        let (backlog, _) = log.subscribe(0);
        assert_eq!(types(&backlog), ["user_message", "turn_started", "partial"]);
        assert_eq!(backlog[1].id, Some(2));

        let (_, mut live) = log.subscribe(2);
        log.text_delta(ResponseDelta::Text(" there"));
        log.text_delta(ResponseDelta::MessageDone);
        let delta = live.try_recv().unwrap();
        assert_eq!(delta.id, None);
        let message = live.try_recv().unwrap();
        let value: Value = serde_json::from_str(&message.data).unwrap();
        assert_eq!(value["text"], "Hi there");
        assert_eq!(value["html"], "<p>Hi there</p>\n");

        let (backlog, _) = log.subscribe(2);
        assert_eq!(types(&backlog), ["message"]);
        assert_eq!(backlog[0].id, Some(3));
    }

    #[test]
    fn streamed_progress_is_not_repeated_and_cut_off_text_is_kept() {
        let log = EventLog::default();
        log.record(&AgentEvent::AssistantProgress {
            round: 1,
            text: "shown".into(),
            streamed: true,
        });
        log.record(&AgentEvent::AssistantProgress {
            round: 1,
            text: "not streamed".into(),
            streamed: false,
        });
        log.text_delta(ResponseDelta::Text("cut"));
        log.finish_turn(
            UiEvent::TurnFinished {
                outcome: None,
                stop_reason: None,
                usage: UsageSummary::default(),
                error: None,
                cancelled: true,
            },
            &TaskPlan::default(),
            &UsageSummary::default(),
        );
        let (backlog, _) = log.subscribe(0);
        assert_eq!(types(&backlog), ["message", "message", "turn_finished"]);
        assert!(!log.progress().running);
    }

    #[test]
    fn pages_behind_the_kept_events_are_told_to_rebuild() {
        let log = EventLog::default();
        for _ in 0..MAX_LOGGED_EVENTS + 2 {
            log.push(UiEvent::TurnStarted);
        }
        let (backlog, _) = log.subscribe(1);
        assert_eq!(backlog.len(), MAX_LOGGED_EVENTS + 1);
        let reset: Value = serde_json::from_str(&backlog[0].data).unwrap();
        assert_eq!(
            reset,
            json!({"type": "reset", "truncated": true, "progress": log.progress()})
        );
        assert_eq!(backlog[1].id, Some(3));
        // A page that kept up resumes without a reset.
        let (backlog, _) = log.subscribe(2);
        assert_eq!(backlog.len(), MAX_LOGGED_EVENTS);
        assert_eq!(backlog[0].id, Some(3));
    }

    fn turn(log: &EventLog, id: &str) {
        log.start_turn(&[UiEvent::UserMessage {
            text: id.into(),
            queued: None,
            from: None,
            turn: Some(id.into()),
        }]);
        log.push(UiEvent::message(format!("re: {id}")));
    }

    #[test]
    fn a_turn_taken_back_leaves_the_log_and_every_page_hears_of_it() {
        let log = EventLog::default();
        turn(&log, "one");
        turn(&log, "two");
        let (_, mut live) = log.subscribe(6);
        log.rewind("two", &TaskPlan::default(), Vec::new());
        assert_eq!(live.try_recv().unwrap().id, Some(7));
        // A new page sees only what is left, and one that was at an event
        // taken back hears what became of it.
        let left = ["user_message", "turn_started", "message", "rewound"];
        assert_eq!(types(&log.subscribe(0).0), left);
        assert_eq!(types(&log.subscribe(5).0), ["rewound"]);
        // Going back to the start is not events lost.
        log.rewind("one", &TaskPlan::default(), Vec::new());
        assert_eq!(types(&log.subscribe(0).0), ["rewound"]);
    }

    #[test]
    fn a_log_without_the_beginning_of_the_turn_starts_over() {
        let log = EventLog::default();
        turn(&log, "one");
        turn(&log, "two");
        for _ in 0..MAX_LOGGED_EVENTS {
            log.push(UiEvent::TurnStarted);
        }
        let kept = vec![UiEvent::said("one".into())];
        log.rewind("two", &TaskPlan::default(), kept);
        for after in [0, MAX_LOGGED_EVENTS as u64] {
            let shown = types(&log.subscribe(after).0);
            // The last one brings the plan, and that no turn runs.
            assert_eq!(shown, ["reset", "user_message", "rewound"]);
        }
    }

    #[test]
    fn streamed_reasoning_is_kept_before_what_follows_it() {
        let log = EventLog::default();
        log.start_turn(&[UiEvent::said("hello".into())]);
        log.text_delta(ResponseDelta::Reasoning("Let me "));
        log.text_delta(ResponseDelta::Reasoning("check."));
        // A page that connects now gets the reasoning so far.
        let (backlog, _) = log.subscribe(2);
        let partial: Value = serde_json::from_str(&backlog[0].data).unwrap();
        assert_eq!(
            partial,
            json!({"type": "reasoning_partial", "text": "Let me check."})
        );

        log.record(&AgentEvent::ToolSearch {
            round: 1,
            query: "x".into(),
            results: Vec::new(),
        });
        log.text_delta(ResponseDelta::Reasoning("Now answer."));
        log.text_delta(ResponseDelta::Text("Done"));
        log.text_delta(ResponseDelta::MessageDone);
        let (backlog, _) = log.subscribe(0);
        let events: Vec<Value> = backlog
            .iter()
            .map(|event| serde_json::from_str(&event.data).unwrap())
            .collect();
        let types: Vec<&str> = events
            .iter()
            .map(|event| event["type"].as_str().unwrap())
            .collect();
        assert_eq!(
            types,
            [
                "user_message",
                "turn_started",
                "thinking",
                "agent",
                "thinking",
                "message"
            ]
        );
        assert_eq!(events[2]["text"], "Let me check.");
        assert_eq!(events[4]["text"], "Now answer.");
    }

    #[test]
    fn reasoning_summaries_show_as_thinking_unless_the_reasoning_was_streamed() {
        let log = EventLog::default();
        let summary = |text: &str| AgentEvent::ReasoningSummary {
            round: 1,
            text: text.into(),
        };
        log.text_delta(ResponseDelta::Reasoning("Planning."));
        log.record(&summary("Planning."));
        log.record(&summary("Only a summary."));
        let (backlog, _) = log.subscribe(0);
        let events: Vec<Value> = backlog
            .iter()
            .map(|event| serde_json::from_str(&event.data).unwrap())
            .collect();
        assert_eq!(
            events,
            [
                json!({"type": "thinking", "text": "Planning."}),
                json!({"type": "thinking", "text": "Only a summary."}),
            ]
        );
    }
}
