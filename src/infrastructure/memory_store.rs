//! In-memory conversation store for multi-turn use within one process.

use crate::{
    application::{clock::unix_now, ports::ConversationStore},
    domain::{
        compaction::CompactionRecord,
        plan::TaskPlan,
        session::{ModelChoice, SessionBinding, SessionData},
        usage::UsageSummary,
    },
};
use anyhow::Result;
use serde_json::Value;

/// Keeps a conversation for the lifetime of the process, e.g. an interactive
/// chat without `--session`. Nothing is written to disk.
pub struct MemoryConversation {
    data: SessionData,
    replays_history: bool,
}

impl MemoryConversation {
    pub fn new(binding: SessionBinding) -> Self {
        Self {
            data: SessionData::new(binding, unix_now()),
            replays_history: true,
        }
    }

    /// Go on with `data`, such as a copy of another conversation.
    pub fn continuing(data: SessionData) -> Self {
        Self {
            data,
            replays_history: true,
        }
    }

    /// 原文履歴の記録だけに使い、リクエストはセッションなしと同じ形で送る。
    pub fn transcript_only(binding: SessionBinding) -> Self {
        Self {
            replays_history: false,
            ..Self::new(binding)
        }
    }
}

impl ConversationStore for MemoryConversation {
    fn data(&self) -> &SessionData {
        &self.data
    }

    fn replays_history(&self) -> bool {
        self.replays_history
    }

    fn begin_turn(&mut self, input: &Value) -> Result<()> {
        self.data.begin_turn(input)
    }

    fn record_response(&mut self, id: &str, output: &[Value]) -> Result<()> {
        self.data.record_response(id, output);
        Ok(())
    }

    fn checkpoint_tool_result(&mut self, result: &Value, plan: &TaskPlan) -> Result<()> {
        self.data.checkpoint_tool_result(result, plan);
        Ok(())
    }

    fn replace_plan(&mut self, plan: &TaskPlan) -> Result<()> {
        self.data.replace_plan(plan);
        Ok(())
    }

    fn record_runtime_input(&mut self, input: &Value) -> Result<()> {
        self.data.record_runtime_input(input)
    }

    fn record_usage(&mut self, delta: &UsageSummary) -> Result<()> {
        self.data.record_usage(delta);
        Ok(())
    }

    fn replace_history(
        &mut self,
        history: Vec<Value>,
        record: CompactionRecord,
    ) -> Result<CompactionRecord> {
        self.data.apply_compaction(history, record.clone())?;
        Ok(record)
    }

    fn skip_pending(&mut self, message: &str) -> Result<()> {
        self.data.skip_pending(message);
        Ok(())
    }

    fn complete(&mut self) -> Result<()> {
        self.data.complete();
        Ok(())
    }

    fn fail(&mut self, error: &str) -> Result<()> {
        self.data.fail(error)
    }

    fn checkpoint(&mut self, turn: &str) {
        self.data.checkpoint(turn);
    }

    fn before_turn(&self, turn: &str) -> Result<SessionData> {
        self.data.before_turn(turn, |_| {
            anyhow::bail!("the conversation was compacted since, and what it was before is not kept because the conversation is not saved")
        })
    }

    fn rewind(&mut self, turn: &str) -> Result<()> {
        self.data = self.before_turn(turn)?;
        Ok(())
    }

    fn switch_model(&mut self, choice: &ModelChoice, endpoint: &str) -> Result<()> {
        self.data.switch_model(choice, endpoint)
    }
}
