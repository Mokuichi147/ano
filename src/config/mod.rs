//! The configuration file, which gathers the settings of every layer.
//!
//! Each layer owns its settings type; this module only combines them, loads
//! the TOML file, and resolves paths relative to it. `selection` resolves the
//! provider, model, and effort of a run from presets and other layers, and
//! `edit` rewrites the file for the `ano provider`, `ano model`, `ano preset`,
//! and `ano mcp` commands.

mod edit;
mod migrate;
pub mod schema;
mod selection;
#[cfg(test)]
mod tests;

pub use edit::{
    choose_mcp_tools, read_settings, remove_preset, remove_provider, rename_provider,
    save_mcp_tool_filters, save_settings, set_role_preset, update_preset, update_provider,
    SettingValue, SettingsConflict, SettingsFile,
};
pub use selection::{ModelRequest, ModelSelection, ModelSettings, PresetSettings, DEFAULT_PRESET};

use crate::{
    application::settings::validate_reasoning_effort,
    domain::{
        mcp::McpServerConfig,
        policy::UserPolicy,
        run::{CheckConfig, RunSettings},
    },
    harness::{
        profile::{ExecutionProfile, Permissions},
        settings::AgentConfig,
    },
    infrastructure::{
        agenda::AgendaSettings,
        character::CharacterSettings,
        chronotope::HistorySettings,
        events::EventSettings,
        feed::FeedSettings,
        objectives::ObjectiveSettings,
        openai::{ApiSettings, ProviderSettings},
        routines::RoutineSettings,
        skills::SkillSettings,
        spaces::SpaceSettings,
        user_memory::MemorySettings,
    },
    interface::webhook::{AutomationSettings, WebhookSettings},
};
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Component, Path, PathBuf},
};

/// The file name of the config file in the OS config directory.
pub const CONFIG_FILE_NAME: &str = "config.toml";

/// The project config path, namespaced to avoid reading another application's
/// `config.toml` when ano is started in an arbitrary project.
const PROJECT_CONFIG_PATH: &str = ".ano/config.toml";

/// The default `history.data_dir` before it moved to the OS data directory,
/// relative to the config file.
const LEGACY_HISTORY_DIR: &str = ".ano/history";

/// The OS config directory (macOS: `~/Library/Application Support/ano`,
/// Linux: `$XDG_CONFIG_HOME/ano` or `~/.config/ano`, Windows:
/// `%APPDATA%\ano\config`).
fn user_config_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "ano").map(|dirs| dirs.config_dir().to_path_buf())
}

/// `config.toml` in the OS config directory.
pub fn user_config_path() -> Option<PathBuf> {
    user_config_dir().map(|dir| dir.join(CONFIG_FILE_NAME))
}

/// `.env` in the OS config directory, read after the one of the current
/// directory, so that API keys need not be exported in every shell.
pub fn user_env_path() -> Option<PathBuf> {
    user_config_dir().map(|dir| dir.join(".env"))
}

/// The config file to read and edit when `--config` is not given:
/// `.ano/config.toml` in the current directory when it exists, otherwise
/// `config.toml` in the OS config directory, which the editing commands create
/// when missing. A bare `config.toml` must be selected explicitly with --config.
pub fn default_config_path() -> PathBuf {
    choose_config_path(Path::new("."), user_config_path())
}

fn choose_config_path(directory: &Path, user: Option<PathBuf>) -> PathBuf {
    let local = directory.join(PROJECT_CONFIG_PATH);
    match user {
        Some(user) if config_path_is_missing(&local) => user,
        _ => local,
    }
}

/// Only a confirmed absence permits fallback. A dangling symlink or a
/// metadata/permission error must be reported by loading the selected path.
fn config_path_is_missing(path: &Path) -> bool {
    if !matches!(std::fs::symlink_metadata(path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    {
        return false;
    }
    // NotFound can also mean that a parent (such as `.ano`) is a dangling
    // symlink. Check every ancestor before considering the file absent.
    for parent in path
        .ancestors()
        .skip(1)
        .filter(|p| !p.as_os_str().is_empty())
    {
        match std::fs::symlink_metadata(parent) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                if std::fs::metadata(parent).is_err() {
                    return false;
                }
            }
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return false,
            _ => {}
        }
    }
    true
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppConfig {
    pub api: ApiSettings,
    /// `api`（`[providers.api]`、旧表記は `[api]`）以外の名前付き接続先。`--provider`・自動化のルールの `run` の
    /// `provider`・`ano chat` の `/provider` で選ぶ。
    pub providers: BTreeMap<String, ProviderSettings>,
    /// 接続先・モデル・推論の強さの名前付きの組。`--preset`・自動化のルールの
    /// `run` の `preset`・`ano chat` の `/preset`・`[agent.roles]` で選ぶ。
    pub presets: BTreeMap<String, PresetSettings>,
    /// モデルごとの既定値（接続先・推論の強さ）。モデルはその名前で、
    /// モデルを名前で選ぶところで選べる（読み込み時に `presets` にも入る）。
    pub models: BTreeMap<String, ModelSettings>,
    pub agent: AgentConfig,
    pub mcp_servers: Vec<McpServerConfig>,
    pub users: HashMap<String, UserPolicy>,
    /// Trusted validation programs that `ano run` and `ano chat` offer
    /// through `workspace_check`. Unattended runs have their own in `run`.
    pub checks: BTreeMap<String, CheckConfig>,
    pub webhook: WebhookSettings,
    /// Events posted to `ano serve` that it reacts to by itself, such as
    /// reports, alerts, and runs started from cron.
    pub automation: AutomationSettings,
    pub history: HistorySettings,
    pub skills: SkillSettings,
    /// The name and personality the agent takes on with its user.
    pub character: CharacterSettings,
    /// Facts about the user that conversations save and later runs read.
    pub memory: MemorySettings,
    /// The user's long-term objectives and the progress toward them.
    pub objectives: ObjectiveSettings,
    /// Reminders and recurring tasks set up in conversations, which
    /// `ano serve` carries out.
    pub routines: RoutineSettings,
    /// Ideas, articles, and reports the agent leaves for the user.
    pub feed: FeedSettings,
    /// Small pages the agent builds for the user, shown in `ano web`.
    pub spaces: SpaceSettings,
    /// Plans the user mentions in passing, left in the feed as candidates
    /// for reminders. On unless turned off, not as `AppConfig::default()`
    /// settled it: whether what it needs is on is decided after parsing.
    #[serde(default)]
    pub agenda: AgendaSettings,
    /// Dated events from articles the user reads, kept in chronotope. Its
    /// default is its own, like `agenda`'s.
    #[serde(default)]
    pub events: EventSettings,
}

/// Every feature that can run is on: one whose dependency is off by
/// default (`[events]`, which needs `[history]`) waits for it.
impl Default for AppConfig {
    fn default() -> Self {
        let mut config = Self {
            api: Default::default(),
            providers: Default::default(),
            presets: Default::default(),
            models: Default::default(),
            agent: Default::default(),
            mcp_servers: Default::default(),
            users: Default::default(),
            checks: Default::default(),
            webhook: Default::default(),
            automation: Default::default(),
            history: Default::default(),
            skills: Default::default(),
            character: Default::default(),
            memory: Default::default(),
            objectives: Default::default(),
            routines: Default::default(),
            feed: Default::default(),
            spaces: Default::default(),
            agenda: Default::default(),
            events: Default::default(),
        };
        config
            .settle_features(|_| false)
            .expect("nothing is turned on explicitly");
        config
    }
}

impl AppConfig {
    /// Load and validate a config file. The file must exist, so a mistyped
    /// path never silently falls back to a policy-free default config.
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read config file {}", path.display()))?;
        let mut config = Self::parse(&text)
            .with_context(|| format!("invalid config file {}", path.display()))?;
        let absolute_path = std::fs::canonicalize(path)
            .with_context(|| format!("failed to resolve config file {}", path.display()))?;
        let directory = absolute_path
            .parent()
            .context("config file has no parent directory")?;
        // An unset variable leaves only that server unusable, so that one
        // missing key does not stop every command.
        for server in &mut config.mcp_servers {
            if let Some(url) = &mut server.url {
                match expand_environment_variables(url.as_str(), |name| std::env::var(name).ok()) {
                    Ok(expanded) if is_http_url(&expanded) => *url = expanded,
                    // The message leaves out the URL, which may carry a key.
                    Ok(_) => {
                        server.unavailable =
                            Some("url must start with http:// or https://".to_string())
                    }
                    Err(error) => server.unavailable = Some(format!("invalid url: {error:#}")),
                }
            }
        }
        config.resolve_paths(directory, std::env::home_dir().as_deref())?;
        // Check the original project namespace as well: `.ano` may
        // be a symlink to a directory with a different name.
        if config.history.data_dir.is_none()
            && path.parent().and_then(Path::file_name) == Some(".ano".as_ref())
        {
            let migrated_legacy = directory.join("history");
            if migrated_legacy.is_dir() {
                config.history.data_dir = Some(migrated_legacy);
            }
        }
        Ok(config)
    }

    /// Expand a leading `~` to `home` and resolve other relative paths from
    /// the config file's `directory`. A stdio `command` is only expanded:
    /// bare names such as `node` are still looked up on `PATH`.
    fn resolve_paths(&mut self, directory: &Path, home: Option<&Path>) -> Result<()> {
        if let Some(path) = &mut self.api.chatgpt_auth_file {
            *path = resolve_path(path, directory, home).context("invalid api.chatgpt_auth_file")?;
        }
        for (name, provider) in &mut self.providers {
            if let Some(path) = &mut provider.chatgpt_auth_file {
                *path = resolve_path(path, directory, home)
                    .with_context(|| format!("invalid providers.{name}.chatgpt_auth_file"))?;
            }
        }
        match &mut self.history.data_dir {
            Some(dir) => *dir = resolve_path(dir, directory, home)?,
            // 以前の既定の保存先に未送信キューが残っていれば、送れるように使い続ける。
            None => {
                let legacy = directory.join(LEGACY_HISTORY_DIR);
                if legacy.is_dir() {
                    self.history.data_dir = Some(legacy);
                } else if directory.file_name() == Some(".ano".as_ref()) {
                    // Moving project/config.toml into project/.ano must not
                    // hide the queue at project/.ano/history.
                    let migrated_legacy = directory.join("history");
                    if migrated_legacy.is_dir() {
                        self.history.data_dir = Some(migrated_legacy);
                    }
                }
            }
        }
        if let Some(dir) = &mut self.history.store_dir {
            *dir = resolve_path(dir, directory, home).context("invalid history.store_dir")?;
        }
        if let Some(dir) = &mut self.skills.dir {
            *dir = resolve_path(dir, directory, home).context("invalid skills.dir")?;
        }
        if let Some(dir) = &mut self.spaces.dir {
            *dir = resolve_path(dir, directory, home).context("invalid spaces.dir")?;
        }
        if let Some(dir) = &mut self.feed.dir {
            *dir = resolve_path(dir, directory, home).context("invalid feed.dir")?;
        }
        if let Some(dir) = &mut self.routines.dir {
            *dir = resolve_path(dir, directory, home).context("invalid routines.dir")?;
        }
        if let Some(dir) = &mut self.objectives.dir {
            *dir = resolve_path(dir, directory, home).context("invalid objectives.dir")?;
        }
        if let Some(dir) = &mut self.memory.dir {
            *dir = resolve_path(dir, directory, home).context("invalid memory.dir")?;
        }
        if let Some(dir) = &mut self.character.dir {
            *dir = resolve_path(dir, directory, home).context("invalid character.dir")?;
        }
        if let Some(file) = &mut self.automation.state_file {
            *file = resolve_path(file, directory, home).context("invalid automation.state_file")?;
        }
        for (label, run) in self.runs_mut() {
            if let Some(workspace) = &mut run.workspace {
                *workspace = resolve_path(workspace, directory, home)
                    .with_context(|| format!("invalid {label}.workspace"))?;
            }
        }
        for server in &mut self.mcp_servers {
            let label = &server.label;
            if let Some(cwd) = &mut server.cwd {
                *cwd = resolve_path(cwd, directory, home)
                    .with_context(|| format!("invalid cwd of MCP server '{label}'"))?;
            }
            if let Some(command) = &mut server.command {
                if let Some(expanded) = expand_home(Path::new(command.as_str()), home)
                    .with_context(|| format!("invalid command of MCP server '{label}'"))?
                {
                    *command = expanded.to_string_lossy().into_owned();
                }
            }
        }
        Ok(())
    }

    /// Load `path`, using built-in defaults only when it is confirmed absent.
    pub fn load_or_default(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if config_path_is_missing(path) {
            Ok(Self::default())
        } else {
            Self::load(path)
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        let text = migrate::settle_model_choice_text(text)?;
        let mut table: toml::Table = toml::from_str(&text).context("failed to parse TOML")?;
        reject_environments(&table)?;
        settle_api_provider(&mut table)?;
        let mut config: Self = table.clone().try_into().context("failed to parse TOML")?;
        config.settle_features(|section| {
            table
                .get(section)
                .and_then(|section| section.get("enabled"))
                .and_then(toml::Value::as_bool)
                == Some(true)
        })?;
        config.api.apply_wire_api_defaults();
        config.settle_models()?;
        config.validate()?;
        Ok(config)
    }

    /// Features are on unless the file turns them off, so one that needs
    /// another follows it off: turning off `[feed]` also turns off
    /// `[agenda]`. Only a feature that `explicit` says the file turns on
    /// itself is an error without what it needs.
    fn settle_features(&mut self, explicit: impl Fn(&str) -> bool) -> Result<()> {
        if self.agenda.enabled && !(self.feed.enabled && self.routines.enabled) {
            if explicit("agenda") {
                bail!("[agenda] leaves candidates for reminders in the feed; set [feed] enabled = true and [routines] enabled = true");
            }
            self.agenda.enabled = false;
        }
        if self.events.enabled && !self.history.enabled {
            if explicit("events") {
                bail!("[events] keeps events in chronotope; set [history] enabled = true");
            }
            self.events.enabled = false;
        }
        Ok(())
    }

    /// The defaults with every optional feature off, for tests that must not
    /// read or write the user's data directory.
    #[cfg(test)]
    pub(crate) fn without_features() -> Self {
        let mut config = Self::default();
        config.history.enabled = false;
        config.skills.enabled = false;
        config.character.enabled = false;
        config.memory.enabled = false;
        config.objectives.enabled = false;
        config.routines.enabled = false;
        config.feed.enabled = false;
        config.spaces.enabled = false;
        config.events.enabled = false;
        config.agenda.enabled = false;
        config
    }

    pub fn validate(&self) -> Result<()> {
        self.agent.validate()?;
        self.webhook.validate()?;
        self.history.validate()?;
        if self.agenda.enabled && !(self.feed.enabled && self.routines.enabled) {
            bail!("[agenda] leaves candidates for reminders in the feed; set [feed] enabled = true and [routines] enabled = true");
        }
        if self.events.enabled && !self.history.enabled {
            bail!("[events] keeps events in chronotope; set [history] enabled = true");
        }
        if self.api.timeout_secs == 0 {
            bail!("api.timeout_secs must be greater than zero");
        }
        if self.api.context_window == Some(0) {
            bail!("api.context_window must be greater than zero");
        }
        for (name, provider) in &self.providers {
            validate_provider(name, provider)
                .with_context(|| format!("invalid providers.{name}"))?;
        }
        for (name, model) in &self.models {
            self.validate_model(name, model)
                .with_context(|| format!("invalid models.{name}"))?;
        }
        for (name, preset) in &self.presets {
            // A model of [models] is there under its own name.
            if !self.models.contains_key(name) {
                self.validate_preset(name, preset)
                    .with_context(|| format!("invalid presets.{name}"))?;
            }
        }
        if let Some(preset) = self.agent_preset() {
            if preset.model.is_none() {
                bail!(
                    "agent.model names '{}', which sets no model; name a model of [models]",
                    self.agent.settings.model
                );
            }
        }
        for (role, preset) in self.agent.roles.iter() {
            if let Some(preset) = preset {
                self.check_preset(preset)
                    .with_context(|| format!("invalid agent.roles.{role}"))?;
            }
        }
        for name in self.provider_names() {
            let settings = self.provider_settings(name)?;
            let table = match name {
                API_PROVIDER => API_PROVIDER.to_string(),
                _ => format!("providers.{name}"),
            };
            for rule in settings
                .disabled_models
                .iter()
                .chain(settings.allowed_models.iter().flatten())
            {
                if rule.trim().is_empty() {
                    bail!("{table} has an empty model name");
                }
                if rule.trim_end_matches('*').contains('*') {
                    bail!("{table} has the model rule '{rule}'; '*' is only allowed at the end");
                }
            }
            for model in &settings.models {
                if model.trim().is_empty() || model.contains('*') {
                    bail!("{table}.models must name models exactly; '{model}' is not a model name");
                }
            }
            for next in &settings.fallback {
                if next == name {
                    bail!("{table}.fallback must not name the provider itself");
                }
                self.provider_settings(next)
                    .with_context(|| format!("invalid {table}.fallback"))?;
            }
        }
        for (name, check) in &self.checks {
            if name.trim().is_empty() {
                bail!("[checks] has an empty check name");
            }
            check
                .validate()
                .with_context(|| format!("invalid checks.{name}"))?;
        }
        for (label, run) in self.runs() {
            run.validate().with_context(|| format!("invalid {label}"))?;
            if let Some(provider) = &run.provider {
                self.provider_settings(provider)
                    .with_context(|| format!("invalid {label}.provider"))?;
            }
            if let Some(preset) = &run.preset {
                self.check_preset(preset)
                    .with_context(|| format!("invalid {label}.preset"))?;
            }
            if let Some(effort) = &run.reasoning_effort {
                validate_reasoning_effort(&format!("{label}.reasoning_effort"), effort)?;
            }
        }
        self.automation.validate(|user| self.has_user(user))?;
        let mut labels = HashSet::new();
        for server in &self.mcp_servers {
            server.validate()?;
            if !labels.insert(server.label.as_str()) {
                bail!("MCP server label '{}' is used more than once", server.label);
            }
        }
        Ok(())
    }

    /// Whether `user_id` has an entry in `[users]`. `default` always exists.
    pub fn has_user(&self, user_id: &str) -> bool {
        user_id == "default" || self.users.contains_key(user_id)
    }

    /// Every user: `default`, and those of `[users]`.
    pub(crate) fn user_ids(&self) -> Vec<String> {
        let others = self.users.keys().filter(|user| *user != "default");
        std::iter::once("default".to_string())
            .chain(others.cloned())
            .collect()
    }

    pub fn policy_for(&self, user_id: &str, extra_disabled: &[String]) -> UserPolicy {
        self.users
            .get(user_id)
            .or_else(|| self.users.get("default"))
            .cloned()
            .unwrap_or_default()
            .with_extra_disabled(extra_disabled.iter().cloned())
    }

    /// The settings of every unattended run the file sets up, each with
    /// where it is written: `[webhook.run]`, then each rule's `run`.
    pub fn runs(&self) -> impl Iterator<Item = (String, &RunSettings)> {
        std::iter::once(("webhook.run".to_string(), &self.webhook.run)).chain(
            self.automation
                .rules
                .iter()
                .enumerate()
                .map(|(index, rule)| (format!("automation.rules[{index}].run"), &rule.run)),
        )
    }

    fn runs_mut(&mut self) -> impl Iterator<Item = (String, &mut RunSettings)> {
        std::iter::once(("webhook.run".to_string(), &mut self.webhook.run)).chain(
            self.automation
                .rules
                .iter_mut()
                .enumerate()
                .map(|(index, rule)| (format!("automation.rules[{index}].run"), &mut rule.run)),
        )
    }

    /// Names of every provider, `api` (`[api]`) first.
    pub fn provider_names(&self) -> impl Iterator<Item = &str> {
        std::iter::once(API_PROVIDER).chain(self.providers.keys().map(String::as_str))
    }

    /// Names of the providers to show: `api` only while it is the default
    /// provider or something refers to it, so an unused `[api]` never
    /// appears beside the configured providers.
    pub fn listed_provider_names(&self) -> impl Iterator<Item = &str> {
        let api_in_use = self.default_provider() == API_PROVIDER
            || self
                .presets
                .values()
                .any(|preset| preset.provider.as_deref() == Some(API_PROVIDER))
            || self
                .runs()
                .any(|(_, run)| run.provider.as_deref() == Some(API_PROVIDER))
            || self
                .providers
                .values()
                .any(|provider| provider.fallback.iter().any(|name| name == API_PROVIDER));
        self.provider_names()
            .filter(move |name| api_in_use || *name != API_PROVIDER)
    }

    /// The connection settings of the provider `name`; `api` is `[api]`.
    pub fn provider_settings(&self, name: &str) -> Result<ApiSettings> {
        if name == API_PROVIDER {
            return Ok(self.api.clone());
        }
        match self.providers.get(name) {
            Some(provider) => Ok(provider.api_settings(&self.api)),
            None => bail!(
                "unknown provider '{name}'; choose one of: {}",
                self.provider_names().collect::<Vec<_>>().join(", ")
            ),
        }
    }

    /// Whether the provider `name` may be used. `api` always may.
    pub fn provider_enabled(&self, name: &str) -> bool {
        self.providers
            .get(name)
            .is_none_or(|provider| provider.enabled)
    }

    /// The model of `[agent]` when it runs on the provider `name`.
    fn agent_model_on(&self, name: &str) -> Option<&str> {
        match self.agent_preset() {
            Some(preset) => preset
                .model
                .as_deref()
                .filter(|_| preset.provider.as_deref().unwrap_or(API_PROVIDER) == name),
            None => (name == API_PROVIDER).then_some(self.agent.settings.model.as_str()),
        }
    }

    /// The models registered for the provider `name`: the main agent's when
    /// it runs there, then those of `[models]` and the presets that name
    /// it. Each once, in the order of their names.
    pub fn provider_models(&self, name: &str) -> Vec<&str> {
        let mut models: Vec<&str> = Vec::new();
        let registered = self.presets.values().filter_map(|preset| {
            (preset.provider.as_deref() == Some(name))
                .then_some(preset.model.as_deref())
                .flatten()
        });
        for model in self.agent_model_on(name).into_iter().chain(registered) {
            if !models.contains(&model) {
                models.push(model);
            }
        }
        models
    }

    /// The model a switch to the provider `name` alone uses: the main
    /// agent's when it runs there, else the one registered for it when
    /// there is only one.
    pub fn provider_model(&self, name: &str) -> Option<&str> {
        self.agent_model_on(name)
            .or_else(|| match self.provider_models(name).as_slice() {
                [model] => Some(model),
                _ => None,
            })
    }

    /// Resolve an unattended run of `user_id` with `run`, under the label
    /// `label` (such as `webhook`).
    pub fn execution_profile(
        &self,
        user_id: &str,
        label: &str,
        run: &RunSettings,
        extra_disabled: &[String],
    ) -> ExecutionProfile {
        ExecutionProfile::for_run(
            &self.agent,
            &self.policy_for(user_id, extra_disabled),
            user_id,
            label,
            run,
        )
    }

    /// The settings of a run of `user_id` whose permissions its command line
    /// or client chose, under the label `environment`.
    pub fn ad_hoc_profile(
        &self,
        user_id: &str,
        environment: &str,
        extra_disabled: &[String],
        permissions: Permissions,
    ) -> ExecutionProfile {
        ExecutionProfile::ad_hoc(
            &self.agent,
            self.policy_for(user_id, extra_disabled),
            user_id,
            environment,
            permissions,
        )
    }
}

/// Named environments were removed: an unattended run's permissions are
/// written where it is set up. A file that still has them says how to move
/// them, rather than failing on an unknown field.
fn reject_environments(table: &toml::Table) -> Result<()> {
    if table.contains_key("environments") {
        bail!("[environments] was removed; write the workspace and permissions of an automation rule in its `run` table, and those of signed webhook tasks in [webhook.run]");
    }
    let rules = table
        .get("automation")
        .and_then(|automation| automation.get("rules"))
        .and_then(toml::Value::as_array);
    for (index, rule) in rules.into_iter().flatten().enumerate() {
        if rule.get("environment").is_some() {
            bail!("automation.rules[{index}].environment was removed; write the rule's workspace and permissions in its `run` table instead");
        }
    }
    Ok(())
}

/// The name of the provider runs use unless another is chosen. It is
/// `[providers.api]` in the file, or `[api]`, its earlier spelling.
pub const API_PROVIDER: &str = "api";

/// Keys of other providers that `api` does not take: it cannot be turned off.
pub(crate) const NOT_OF_API: &[&str] = &["enabled"];

/// Read `[providers.api]` as `[api]`, the table the settings are parsed
/// from. A file may use either spelling, not both.
fn settle_api_provider(table: &mut toml::Table) -> Result<()> {
    let Some(api) = table
        .get_mut("providers")
        .and_then(toml::Value::as_table_mut)
        .and_then(|providers| providers.remove(API_PROVIDER))
    else {
        return Ok(());
    };
    if table.contains_key("api") {
        bail!("[api] and [providers.{API_PROVIDER}] are the same provider; keep one of them");
    }
    for key in NOT_OF_API {
        if api.get(key).is_some() {
            bail!("providers.{API_PROVIDER}.{key} is not a setting: the '{API_PROVIDER}' provider cannot be disabled");
        }
    }
    table.insert("api".into(), api);
    Ok(())
}

/// Names of providers and presets: ASCII letters, digits, '-', '_', and '.'.
fn validate_name(name: &str) -> Result<()> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        bail!("names may contain only ASCII letters, digits, '-', '_', and '.'");
    }
    Ok(())
}

fn validate_provider(name: &str, provider: &ProviderSettings) -> Result<()> {
    if name == API_PROVIDER {
        bail!("'{API_PROVIDER}' is the provider that is always there");
    }
    validate_name(name).context("invalid provider name")?;
    if provider.timeout_secs == Some(0) {
        bail!("timeout_secs must be greater than zero");
    }
    if provider.context_window == Some(0) {
        bail!("context_window must be greater than zero");
    }
    for (field, value) in [
        ("base_url", &provider.base_url),
        ("api_key_env", &provider.api_key_env),
    ] {
        if value.as_ref().is_some_and(|value| value.trim().is_empty()) {
            bail!("{field} must not be empty");
        }
    }
    Ok(())
}

fn resolve_path(path: &Path, directory: &Path, home: Option<&Path>) -> Result<PathBuf> {
    Ok(match expand_home(path, home)? {
        Some(expanded) => expanded,
        None if path.is_relative() => directory.join(path),
        None => path.to_path_buf(),
    })
}

/// `~` or `~/rest` under `home`; `None` when the path does not start with `~`.
/// Other forms such as `~user` are left as they are.
fn expand_home(path: &Path, home: Option<&Path>) -> Result<Option<PathBuf>> {
    let mut components = path.components();
    if components.next() != Some(Component::Normal("~".as_ref())) {
        return Ok(None);
    }
    let home = home.context("cannot expand '~': the home directory is unknown")?;
    Ok(Some(home.join(components.as_path())))
}

/// Whether `url` parses as an absolute HTTP or HTTPS URL with a host.
pub(crate) fn is_http_url(url: &str) -> bool {
    reqwest::Url::parse(url)
        .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some())
}

/// Replace environment-variable references in `text` with each variable's
/// value, using `get_env` to look them up. `${VAR}` and `$VAR` are expanded
/// when their name is a valid identifier; a literal `$$` becomes one `$`. A
/// reference whose variable is unset or set to an empty string is an error, so
/// an omitted setting never silently yields an empty endpoint. Anything that is
/// not a clean `${IDENTIFIER}` (unclosed brace, dots, spaces) is left untouched.
pub fn expand_environment_variables(
    text: &str,
    get_env: impl Fn(&str) -> Option<String>,
) -> Result<String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '$' => match chars.peek() {
                None => out.push('$'),
                Some(&'$') => {
                    out.push('$');
                    chars.next();
                }
                Some(&'{') => {
                    chars.next();
                    let mut name = String::new();
                    let mut terminated = false;
                    while let Some(&ch) = chars.peek() {
                        chars.next();
                        if ch == '}' {
                            terminated = true;
                            break;
                        }
                        name.push(ch);
                    }
                    if terminated && is_valid_var_name(&name) {
                        out.push_str(&lookup_env_variable(&name, &get_env)?);
                    } else {
                        // Not a clean reference: keep the whole `${...}` (or an
                        // unterminated `${`) as literal text.
                        out.push_str("${");
                        out.push_str(&name);
                        if terminated {
                            out.push('}');
                        }
                    }
                }
                Some(&first) if is_var_start(first) => {
                    let mut name = String::new();
                    while let Some(&ch) = chars.peek() {
                        if is_var_part(ch) {
                            chars.next();
                            name.push(ch);
                        } else {
                            break;
                        }
                    }
                    out.push_str(&lookup_env_variable(&name, &get_env)?);
                }
                _ => out.push('$'),
            },
            other => out.push(other),
        }
    }
    Ok(out)
}

fn lookup_env_variable<F>(name: &str, get_env: &F) -> Result<String>
where
    F: Fn(&str) -> Option<String>,
{
    match get_env(name) {
        Some(value) if !value.is_empty() => Ok(value),
        Some(_) => bail!("environment variable '{name}' is set but empty"),
        None => bail!("environment variable '{name}' is not set; the URL was not expanded"),
    }
}

fn is_var_start(c: char) -> bool {
    c == '_' || c.is_ascii_alphabetic()
}

fn is_var_part(c: char) -> bool {
    c == '_' || c.is_ascii_alphanumeric()
}

fn is_valid_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if is_var_start(c) => chars.all(is_var_part),
        _ => false,
    }
}
