//! What an unattended run may do, written where the run is set up: the
//! `run` table of an automation rule, and `[webhook.run]` for signed task
//! requests. Requests choose none of it; it comes from the config file.

use crate::domain::approval::ApprovalMode;
use anyhow::{bail, Result};
use serde::Deserialize;
use std::{collections::BTreeMap, path::PathBuf};

/// The workspace, permissions, model, and checks of an unattended run.
///
/// Everything is off unless written: no workspace, no writes, no commands,
/// and calls that need approval are denied, because nobody is there to ask.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RunSettings {
    pub workspace: Option<PathBuf>,
    /// `[models]` に登録したモデルの名前（以前の `[presets]` の名前も可）。`provider`・`model`・`reasoning_effort`
    /// はその上に重なる。
    pub preset: Option<String>,
    /// `[providers]` の接続先名。`api` は `[providers.api]`。省略時は既定の接続先。
    pub provider: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub instructions: Option<String>,
    pub allowed_tools: Option<Vec<String>>,
    pub disabled_tools: Vec<String>,
    pub allow_writes: bool,
    /// Let `workspace_exec` run arbitrary commands in the workspace. Every
    /// command still goes through the approval mode.
    pub allow_exec: bool,
    /// How calls that need approval are answered. Defaults to `deny`.
    pub approval_mode: Option<ApprovalMode>,
    /// Explicitly trusted validation programs. Arguments are fixed by config.
    pub checks: BTreeMap<String, CheckConfig>,
}

impl RunSettings {
    /// The approval mode, `deny` unless one is written.
    pub fn effective_approval_mode(&self) -> ApprovalMode {
        self.approval_mode.unwrap_or(ApprovalMode::Deny)
    }

    /// Check what can be checked without the rest of the config.
    pub fn validate(&self) -> Result<()> {
        if self
            .model
            .as_ref()
            .is_some_and(|model| model.trim().is_empty())
        {
            bail!("model must not be empty");
        }
        if self
            .provider
            .as_ref()
            .is_some_and(|provider| provider.trim().is_empty())
        {
            bail!("provider must not be empty");
        }
        for (name, check) in &self.checks {
            if name.trim().is_empty() {
                bail!("a check has an empty name");
            }
            check
                .validate()
                .map_err(|error| error.context(format!("invalid checks.{name}")))?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckConfig {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_check_timeout")]
    pub timeout_secs: u64,
}

fn default_check_timeout() -> u64 {
    90
}

impl CheckConfig {
    pub fn validate(&self) -> Result<()> {
        if self.program.trim().is_empty() {
            bail!("check.program must not be empty");
        }
        if self.timeout_secs == 0 || self.timeout_secs > 3600 {
            bail!("check.timeout_secs must be between 1 and 3600");
        }
        Ok(())
    }
}
