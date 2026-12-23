//! Conversation state and its transitions. Tool calls are journaled before
//! execution; interrupted calls are never replayed automatically.
//!
//! Persistence (locking, atomic saves, archives) belongs to the store that
//! holds this data. Every transition here only changes memory.

use crate::domain::{
    compaction::CompactionRecord, plan::TaskPlan, tool::ToolContext, usage::UsageSummary,
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;

pub const SESSION_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionBinding {
    pub user_id: String,
    pub environment: String,
    pub workspace: Option<PathBuf>,
    pub endpoint: String,
    /// The id of the user's character the conversation is with; empty for
    /// the first one, which conversations saved before there were several
    /// characters are with.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub character: String,
}

/// Whose past conversations a conversation of `user` with `character` (an
/// id; empty for the first one) belongs to: the user's own for the first
/// character, where their history was kept before there were several, and
/// `<user>#<id>` for the others, so each character recalls only what was
/// said to it.
pub fn history_owner(user: &str, character: &str) -> String {
    if character.is_empty() || character == "main" {
        user.to_string()
    } else {
        format!("{user}#{character}")
    }
}

impl SessionBinding {
    /// Whose past conversations this conversation belongs to.
    pub fn history_owner(&self) -> String {
        history_owner(&self.user_id, &self.character)
    }

    pub fn new(context: &ToolContext, endpoint: &str) -> Result<Self> {
        Ok(Self {
            character: context.character.clone(),
            user_id: context.user_id.clone(),
            environment: context.environment.clone(),
            workspace: context
                .workspace
                .as_ref()
                .map(std::fs::canonicalize)
                .transpose()?,
            endpoint: endpoint.trim_end_matches('/').to_string(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Ready,
    Running,
    Failed,
}

/// 会話で明示的に選ばれた接続先とモデル。セッションを再開するとき、
/// 指定がなければ同じ組み合わせを使う。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelChoice {
    /// `[providers]` の名前。
    pub provider: String,
    pub model: String,
    /// 推論の強さ。`None` はモデルの既定値。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
}

/// Where a turn began, so that the conversation can go back to before it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checkpoint {
    /// The id the client gave the turn.
    pub turn: String,
    /// Items of the history before the turn, not counting reasoning, which
    /// is dropped when the conversation moves to another endpoint.
    items: usize,
    /// Compactions before the turn. A later one replaced the history that
    /// `items` counts in, which then is in that compaction's archive.
    compactions: usize,
    completed_turns: u64,
    #[serde(default, skip_serializing_if = "is_default_plan")]
    plan: TaskPlan,
}

fn is_default_plan(plan: &TaskPlan) -> bool {
    *plan == TaskPlan::default()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionData {
    pub version: u32,
    /// 圧縮やプロセス再起動後も原文履歴と対応する会話 ID。
    #[serde(default = "new_conversation_id")]
    pub conversation_id: String,
    pub binding: SessionBinding,
    pub status: SessionStatus,
    pub completed_turns: u64,
    pub updated_at_unix: u64,
    pub last_response_id: Option<String>,
    pub last_error: Option<String>,
    pub history: Vec<Value>,
    #[serde(default)]
    pub plan: TaskPlan,
    #[serde(default)]
    pub usage: UsageSummary,
    #[serde(default)]
    pub compactions: Vec<CompactionRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelChoice>,
    /// The turns the conversation can go back to before, oldest first; only
    /// of clients that name their turns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    checkpoints: Vec<Checkpoint>,
    pending_calls: Vec<Value>,
}

impl SessionData {
    pub fn new(binding: SessionBinding, now_unix: u64) -> Self {
        Self {
            version: SESSION_VERSION,
            conversation_id: new_conversation_id(),
            binding,
            status: SessionStatus::Ready,
            completed_turns: 0,
            updated_at_unix: now_unix,
            last_response_id: None,
            last_error: None,
            history: Vec::new(),
            plan: TaskPlan::default(),
            usage: UsageSummary::default(),
            compactions: Vec::new(),
            model: None,
            checkpoints: Vec::new(),
            pending_calls: Vec::new(),
        }
    }

    /// Note that `turn` begins here. It is kept with the next save, which
    /// the turn's input makes.
    pub fn checkpoint(&mut self, turn: &str) {
        self.checkpoints.push(Checkpoint {
            turn: turn.to_string(),
            items: self.history.iter().filter(|item| counts(item)).count(),
            compactions: self.compactions.len(),
            completed_turns: self.completed_turns,
            plan: self.plan.clone(),
        });
    }

    /// Whether the conversation knows where `turn` began.
    pub fn has_checkpoint(&self, turn: &str) -> bool {
        self.checkpoints
            .iter()
            .any(|checkpoint| checkpoint.turn == turn)
    }

    /// How many turns there are from `turn` on, with it.
    pub fn turns_from(&self, turn: &str) -> usize {
        self.checkpoints
            .iter()
            .skip_while(|checkpoint| checkpoint.turn != turn)
            .count()
    }

    /// The conversation as it was before `turn`, to go on with the model and
    /// endpoint it has now. The usage stays: those tokens were spent. When
    /// the history was compacted since, `archived` reads what it was just
    /// before the given compaction.
    pub fn before_turn(
        &self,
        turn: &str,
        archived: impl FnOnce(&CompactionRecord) -> Result<SessionData>,
    ) -> Result<Self> {
        if self.status == SessionStatus::Running {
            bail!("cannot go back during a turn");
        }
        let index = self
            .checkpoints
            .iter()
            .position(|checkpoint| checkpoint.turn == turn)
            .context("the conversation does not know where that turn began")?;
        let checkpoint = &self.checkpoints[index];
        let mut data = match self.compactions.get(checkpoint.compactions) {
            None => self.clone(),
            Some(record) => archived(record)?,
        };
        if data.compactions.len() != checkpoint.compactions {
            bail!("the archive of the conversation does not match it");
        }
        // Of the items that count, the first one of the turn.
        let mut counted = data
            .history
            .iter()
            .enumerate()
            .filter(|(_, item)| counts(item))
            .map(|(index, _)| index)
            .skip(checkpoint.items);
        let end = match counted.next() {
            Some(end) => end,
            // The turn failed before its input was added.
            None if data.history.iter().filter(|item| counts(item)).count() == checkpoint.items => {
                data.history.len()
            }
            None => bail!("the conversation is shorter than where that turn began"),
        };
        data.history.truncate(end);
        data.move_to_endpoint(&self.binding.endpoint)?;
        Ok(Self {
            conversation_id: self.conversation_id.clone(),
            binding: self.binding.clone(),
            status: SessionStatus::Ready,
            completed_turns: checkpoint.completed_turns,
            last_response_id: None,
            last_error: None,
            plan: checkpoint.plan.clone(),
            usage: self.usage.clone(),
            model: self.model.clone(),
            checkpoints: self.checkpoints[..index].to_vec(),
            pending_calls: Vec::new(),
            ..data
        })
    }

    /// Make this copy a conversation of its own: its raw history is kept
    /// apart from the original's, and its usage starts at zero.
    pub fn branch_off(&mut self) {
        self.conversation_id = new_conversation_id();
        self.usage = UsageSummary::default();
    }

    /// Calls from the last response whose results are not recorded yet.
    pub fn pending_calls(&self) -> &[Value] {
        &self.pending_calls
    }

    pub fn validate(&self) -> Result<()> {
        if self.version != SESSION_VERSION {
            bail!("unsupported session version {}", self.version);
        }
        self.plan.validate().context("invalid session plan")
    }

    pub fn begin_turn(&mut self, input: &Value) -> Result<()> {
        if self.status == SessionStatus::Running {
            bail!("session already has an active turn");
        }
        self.history.extend(
            input
                .as_array()
                .context("session input must be an array")?
                .iter()
                .cloned(),
        );
        self.status = SessionStatus::Running;
        self.last_error = None;
        Ok(())
    }

    /// The store must persist this before executing any of the returned calls.
    pub fn record_response(&mut self, id: &str, output: &[Value]) {
        self.history.extend_from_slice(output);
        self.last_response_id = Some(id.to_string());
        self.pending_calls = output
            .iter()
            .filter(|item| {
                matches!(
                    item["type"].as_str(),
                    Some("function_call" | "mcp_approval_request")
                )
            })
            .cloned()
            .collect();
    }

    pub fn record_tool_results(&mut self, results: &[Value]) {
        for result in results {
            self.pending_calls
                .retain(|call| !matches_result(call, result));
        }
        self.history.extend_from_slice(results);
    }

    pub fn checkpoint_tool_result(&mut self, result: &Value, plan: &TaskPlan) {
        self.plan = plan.clone();
        self.record_tool_results(std::slice::from_ref(result));
    }

    pub fn replace_plan(&mut self, plan: &TaskPlan) {
        self.plan = plan.clone();
    }

    pub fn record_runtime_input(&mut self, input: &Value) -> Result<()> {
        self.history.extend(
            input
                .as_array()
                .context("runtime input must be an array")?
                .iter()
                .cloned(),
        );
        Ok(())
    }

    pub fn complete(&mut self) {
        self.status = SessionStatus::Ready;
        self.completed_turns += 1;
    }

    pub fn record_usage(&mut self, delta: &UsageSummary) {
        self.usage.add(delta);
    }

    pub fn ensure_compactable(&self) -> Result<()> {
        if !self.pending_calls.is_empty() {
            bail!("cannot compact while tool results are pending");
        }
        Ok(())
    }

    pub fn apply_compaction(
        &mut self,
        history: Vec<Value>,
        record: CompactionRecord,
    ) -> Result<()> {
        self.ensure_compactable()?;
        self.history = history;
        self.compactions.push(record);
        Ok(())
    }

    /// 以後の応答を `choice` のモデルで、`endpoint` の接続先から受け取る。
    /// 接続先が変わる場合は、元の接続先でしか読めない暗号化された推論を
    /// 履歴から除く。リモート圧縮の結果は会話そのものなので、除けず移動を断る。
    pub fn switch_model(&mut self, choice: &ModelChoice, endpoint: &str) -> Result<()> {
        if self.status == SessionStatus::Running {
            bail!("cannot switch models during a turn");
        }
        self.move_to_endpoint(endpoint)?;
        self.model = Some(choice.clone());
        Ok(())
    }

    fn move_to_endpoint(&mut self, endpoint: &str) -> Result<()> {
        let endpoint = endpoint.trim_end_matches('/');
        if self.binding.endpoint != endpoint {
            if self.history.iter().any(|item| item["type"] == "compaction") {
                bail!("this conversation was compacted by {} into a form only that endpoint can read; start a new conversation to use {endpoint}", self.binding.endpoint);
            }
            self.history.retain(|item| item["type"] != "reasoning");
            self.last_response_id = None;
            self.binding.endpoint = endpoint.to_string();
        }
        Ok(())
    }

    /// Close pending calls without running them, e.g. at a token budget.
    pub fn skip_pending(&mut self, message: &str) {
        let results = self.pending_calls.iter().map(|call| {
            if call["type"] == "function_call" {
                json!({"type":"function_call_output","call_id":call.get("call_id").or_else(|| call.get("id")),
                    "output":json!({"error":"execution_limit","message":message}).to_string()})
            } else {
                json!({"type":"mcp_approval_response","approval_request_id":call.get("approval_request_id").or_else(|| call.get("id")),"approve":false})
            }
        }).collect::<Vec<_>>();
        self.record_tool_results(&results);
    }

    /// Mark the turn failed. Pending calls get an "outcome unknown" result so
    /// the model never assumes they ran, and they are never replayed.
    pub fn fail(&mut self, error: &str) -> Result<()> {
        for call in self.pending_calls.drain(..) {
            if call["type"] == "function_call" {
                let call_id = call
                    .get("call_id")
                    .or_else(|| call.get("id"))
                    .cloned()
                    .unwrap_or(Value::Null);
                self.history.push(json!({"type":"function_call_output", "call_id":call_id,
                    "output":serde_json::to_string(&json!({"error":"execution_interrupted", "message":"Outcome unknown. This call was not replayed. Inspect current state before repeating any side effects."}))?}));
            } else {
                let id = call
                    .get("approval_request_id")
                    .or_else(|| call.get("id"))
                    .cloned()
                    .unwrap_or(Value::Null);
                self.history.push(json!({"type":"mcp_approval_response", "approval_request_id":id, "approve":false}));
            }
        }
        self.last_error = Some(error.to_string());
        self.history.push(json!({"role":"user", "content":[{"type":"input_text", "text":format!("Agent execution stopped: {error}")}]}));
        self.status = SessionStatus::Failed;
        Ok(())
    }
}

/// Whether a checkpoint counts `item`.
fn counts(item: &Value) -> bool {
    item["type"] != "reasoning"
}

fn new_conversation_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn matches_result(call: &Value, result: &Value) -> bool {
    let (kind, key) = match call["type"].as_str() {
        Some("function_call") => ("function_call_output", "call_id"),
        Some("mcp_approval_request") => ("mcp_approval_response", "approval_request_id"),
        _ => return false,
    };
    result["type"] == kind
        && call
            .get(key)
            .or_else(|| call.get("id"))
            .is_some_and(|id| !id.is_null() && Some(id) == result.get(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conversation() -> SessionData {
        let binding = SessionBinding::new(&ToolContext::default(), "http://one.invalid").unwrap();
        SessionData::new(binding, 0)
    }

    fn record(id: &str) -> CompactionRecord {
        CompactionRecord {
            id: id.into(),
            before_bytes: 0,
            after_bytes: 0,
            before_items: 0,
            after_items: 0,
            archive_file: Some(id.into()),
        }
    }

    fn user(text: &str) -> Value {
        json!({"role": "user", "content": text})
    }

    /// A turn that thinks, calls a tool, and answers.
    fn talk(data: &mut SessionData, turn: &str) {
        data.checkpoint(turn);
        data.begin_turn(&json!([user(turn)])).unwrap();
        data.record_response(
            "r",
            &[
                json!({"type": "reasoning", "encrypted_content": turn}),
                json!({"type": "message", "role": "assistant", "content": format!("re: {turn}")}),
            ],
        );
        data.complete();
    }

    fn said(data: &SessionData) -> Vec<&str> {
        data.history
            .iter()
            .filter_map(|item| item["content"].as_str())
            .collect()
    }

    fn no_archive(_: &CompactionRecord) -> Result<SessionData> {
        panic!("nothing was compacted")
    }

    #[test]
    fn going_back_drops_the_turn_and_what_followed() {
        let mut data = conversation();
        for turn in ["a", "b", "c"] {
            talk(&mut data, turn);
        }
        data.fail("stopped").unwrap();
        let back = data.before_turn("b", no_archive).unwrap();
        assert_eq!(said(&back), ["a", "re: a"]);
        assert_eq!(back.history.len(), 3);
        assert_eq!(back.status, SessionStatus::Ready);
        assert_eq!(back.completed_turns, 1);
        assert!(back.last_error.is_none());
        assert_eq!(back.conversation_id, data.conversation_id);
        assert!(back.has_checkpoint("a") && !back.has_checkpoint("b"));
        assert!(back.before_turn("c", no_archive).is_err());

        let mut branch = back.clone();
        branch.branch_off();
        assert_ne!(branch.conversation_id, data.conversation_id);

        // A turn that failed before its input was added began at the end.
        let mut data = back;
        data.checkpoint("d");
        assert_eq!(
            said(&data.before_turn("d", no_archive).unwrap()),
            ["a", "re: a"]
        );
    }

    #[test]
    fn a_running_turn_cannot_be_gone_back_to() {
        let mut data = conversation();
        data.checkpoint("a");
        data.begin_turn(&json!([user("a")])).unwrap();
        assert!(data.before_turn("a", no_archive).is_err());
    }

    #[test]
    fn checkpoints_hold_after_the_endpoint_changed() {
        let mut data = conversation();
        talk(&mut data, "a");
        talk(&mut data, "b");
        let choice = ModelChoice {
            provider: "other".into(),
            model: "m".into(),
            reasoning_effort: None,
        };
        // This drops the reasoning that came before the second turn.
        data.switch_model(&choice, "http://two.invalid").unwrap();
        talk(&mut data, "c");
        assert_eq!(
            said(&data.before_turn("b", no_archive).unwrap()),
            ["a", "re: a"]
        );
        let back = data.before_turn("c", no_archive).unwrap();
        assert_eq!(said(&back), ["a", "re: a", "b", "re: b"]);
        assert_eq!(back.model, Some(choice));
    }

    #[test]
    fn going_back_past_a_compaction_takes_the_history_from_its_archive() {
        let mut data = conversation();
        talk(&mut data, "a");
        // Compacted in the middle of the second turn, and again later.
        data.checkpoint("b");
        data.begin_turn(&json!([user("b")])).unwrap();
        let first = data.clone();
        data.apply_compaction(vec![user("summary 1")], record("one"))
            .unwrap();
        data.complete();
        talk(&mut data, "c");
        let second = data.clone();
        data.apply_compaction(vec![user("summary 2")], record("two"))
            .unwrap();
        talk(&mut data, "d");
        data.switch_model(
            &ModelChoice {
                provider: "other".into(),
                model: "m".into(),
                reasoning_effort: None,
            },
            "http://two.invalid",
        )
        .unwrap();

        let archived = |record: &CompactionRecord| {
            Ok(if record.id == "one" { &first } else { &second }.clone())
        };
        let back = data.before_turn("b", archived).unwrap();
        assert_eq!(said(&back), ["a", "re: a"]);
        assert!(back.compactions.is_empty());
        // As it goes on, on the endpoint it has now.
        assert_eq!(back.binding, data.binding);
        assert!(back.history.iter().all(counts));
        assert_eq!(back.status, SessionStatus::Ready);

        let back = data.before_turn("c", archived).unwrap();
        assert_eq!(said(&back), ["summary 1"]);
        assert_eq!(back.compactions.len(), 1);
        let back = data.before_turn("d", no_archive).unwrap();
        assert_eq!(said(&back), ["summary 2"]);
        // An archive that is not the one the checkpoint needs is refused.
        assert!(data.before_turn("b", |_| Ok(second.clone())).is_err());
    }

    #[test]
    fn conversations_without_named_turns_are_saved_as_before() {
        let mut data = conversation();
        data.begin_turn(&json!([user("a")])).unwrap();
        data.complete();
        let saved = serde_json::to_value(&data).unwrap();
        assert!(saved.get("checkpoints").is_none());
        let read: SessionData = serde_json::from_value(saved).unwrap();
        assert!(!read.has_checkpoint("a"));
    }
}
