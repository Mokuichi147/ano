//! Changes to the config file that keep its comments and formatting, for
//! the commands that manage providers, models, presets, and MCP tools.

use super::{AppConfig, API_PROVIDER, DEFAULT_PRESET};
use crate::domain::mcp::McpServerConfig;
use anyhow::{bail, Context, Result};
use std::{io::Write, path::Path};
use toml_edit::{Array, DocumentMut, Item, Table, TableLike, Value};

/// Save `server`'s `allowed_tools` and `disabled_tools` to its
/// `[[mcp_servers]]` entry in the config file at `path`. The rest of the
/// file, including comments and formatting, is kept as it is, and the file is
/// replaced only when the result is still a valid config.
pub fn save_mcp_tool_filters(path: &Path, server: &McpServerConfig) -> Result<()> {
    edit_config_file(path, false, |text| with_mcp_tool_filters(text, server))
}

/// A value to write to the config file.
#[derive(Debug, Clone, PartialEq)]
pub enum SettingValue {
    Text(String),
    Integer(i64),
    Bool(bool),
    List(Vec<String>),
}

/// Write `changes` to the settings of the provider `name` in the config file
/// at `path`, creating the file when it does not exist. `None` removes a key.
/// `adding` requires a new provider; otherwise it must exist. For `default`,
/// `model` and `approval_model` go to `[agent]` and the rest to the
/// provider's table (`[api]` where the file spells it so).
///
/// Comments and formatting are kept, and the file is replaced only when the
/// result is still a valid config.
pub fn update_provider(
    path: &Path,
    name: &str,
    adding: bool,
    changes: &[(&str, Option<SettingValue>)],
) -> Result<()> {
    edit_config_file(path, true, |text| {
        with_provider_changes(text, name, adding, changes)
    })
}

/// Write `changes` to the preset `name` in the config file at `path`,
/// creating the file when it does not exist. `None` removes a key. `adding`
/// requires a new preset; otherwise it must exist.
pub fn update_preset(
    path: &Path,
    name: &str,
    adding: bool,
    changes: &[(&str, Option<SettingValue>)],
) -> Result<()> {
    edit_config_file(path, true, |text| {
        if name == DEFAULT_PRESET {
            bail!("'{DEFAULT_PRESET}' is the settings of [agent]; change them with `ano provider set` or in the config file");
        }
        let mut document: DocumentMut = text.parse().context("failed to parse TOML")?;
        refuse_model(&document, name)?;
        set_entry_values(&mut document, "presets", name, adding, changes)?;
        Ok(document.to_string())
    })
}

/// A model of `[models]` is chosen as a preset is, but is not one to edit.
fn refuse_model(document: &DocumentMut, name: &str) -> Result<()> {
    let model = document
        .get("models")
        .and_then(Item::as_table_like)
        .is_some_and(|models| models.contains_key(name));
    if model {
        bail!("'{name}' is a model of [models], not a preset; change [models.\"{name}\"] in the config file or in the settings of `ano web`");
    }
    Ok(())
}

/// Remove the preset `name` from the config file at `path`. Refused while
/// a role or a run uses it.
pub fn remove_preset(path: &Path, name: &str) -> Result<()> {
    edit_config_file(path, false, |text| {
        let mut document: DocumentMut = text.parse().context("failed to parse TOML")?;
        refuse_model(&document, name)?;
        let removed = document
            .get_mut("presets")
            .and_then(Item::as_table_like_mut)
            .and_then(|presets| presets.remove(name));
        if removed.is_none() {
            bail!("preset '{name}' is not in the config file");
        }
        Ok(document.to_string())
    })
}

/// Set the preset of `role` in `[agent.roles]` of the config file at `path`,
/// or remove it for `None`. The role `default` is the main agent's:
/// `[agent].model`, which `None` returns to the built-in model.
pub fn set_role_preset(path: &Path, role: &str, preset: Option<&str>) -> Result<()> {
    edit_config_file(path, true, |text| {
        let mut document: DocumentMut = text.parse().context("failed to parse TOML")?;
        let agent = table_mut(&mut document, "agent")?;
        if role == DEFAULT_PRESET {
            let value = preset.map(|name| SettingValue::Text(name.into()));
            set_value(agent, "model", value.as_ref());
            return Ok(document.to_string());
        }
        let roles = agent
            .entry("roles")
            .or_insert(Item::Table(Table::new()))
            .as_table_like_mut()
            .context("agent.roles is not a table")?;
        let value = preset.map(|name| SettingValue::Text(name.into()));
        set_value(roles, role, value.as_ref());
        if roles.is_empty() {
            agent.remove("roles");
        }
        Ok(document.to_string())
    })
}

/// Rename the provider `old` to `new` in the config file at `path`, with the
/// references to it: `[agent].provider`, the `run` of `[webhook]` and of the
/// automation rules, and fallback lists.
///
/// Renaming `api` moves its connection (and its models, filters,
/// and fallbacks) to `[providers.NEW]`. The shared `timeout_secs`,
/// `max_retries`, and `stream` stay with `api`. A model of `[agent]` on
/// `api` is registered under `[models]` for the new provider, so the main
/// agent stays on it.
pub fn rename_provider(path: &Path, old: &str, new: &str) -> Result<()> {
    edit_config_file(path, false, |text| with_provider_renamed(text, old, new))
}

/// Settings of `api` that describe its connection rather than transport
/// defaults shared by every provider.
const API_CONNECTION_KEYS: &[&str] = &[
    "auth",
    "chatgpt_auth_file",
    "base_url",
    "api_key_env",
    "wire_api",
    "models",
    "allowed_models",
    "disabled_models",
    "fallback",
    "context_window",
];

pub(super) fn with_provider_renamed(text: &str, old: &str, new: &str) -> Result<String> {
    if new == API_PROVIDER {
        bail!("'{API_PROVIDER}' is the provider that is always there");
    }
    let mut document: DocumentMut = text.parse().context("failed to parse TOML")?;
    let exists = |document: &DocumentMut, name: &str| {
        document
            .get("providers")
            .and_then(Item::as_table_like)
            .is_some_and(|providers| providers.contains_key(name))
    };
    if exists(&document, new) {
        bail!("provider '{new}' already exists");
    }
    let moved = if old == API_PROVIDER {
        let mut table = Table::new();
        let spelled_api = document.contains_key("api");
        let api = if spelled_api {
            document.get_mut("api")
        } else {
            document
                .get_mut("providers")
                .and_then(|providers| providers.get_mut(API_PROVIDER))
        };
        match api {
            // Moving the keys with their decor keeps the comments above them.
            Some(Item::Table(api)) => {
                for key in API_CONNECTION_KEYS {
                    if let Some((key, item)) = api.remove_entry(key) {
                        table.insert_formatted(&key, item);
                    }
                }
            }
            Some(item) => {
                if let Some(api) = item.as_table_like_mut() {
                    for key in API_CONNECTION_KEYS {
                        if let Some(item) = api.remove(key) {
                            table.insert(key, item);
                        }
                    }
                }
            }
            None => {}
        }
        // What is left of `[providers.api]` is what the others share; an
        // empty one says nothing.
        if !spelled_api {
            if let Some(providers) = document
                .get_mut("providers")
                .and_then(Item::as_table_like_mut)
            {
                let empty = providers
                    .get(API_PROVIDER)
                    .and_then(Item::as_table_like)
                    .is_some_and(|api| api.is_empty());
                if empty {
                    providers.remove(API_PROVIDER);
                }
            }
        }
        Item::Table(table)
    } else {
        if !exists(&document, old) {
            bail!("provider '{old}' is not in the config file");
        }
        document["providers"]
            .as_table_like_mut()
            .and_then(|providers| providers.remove(old))
            .context("providers is not a table")?
    };
    let providers = document.entry("providers").or_insert_with(|| {
        let mut table = Table::new();
        table.set_implicit(true);
        Item::Table(table)
    });
    providers
        .as_table_like_mut()
        .context("providers is not a table")?
        .insert(new, moved);

    let renamed = |table: &mut dyn TableLike, key: &str| {
        if let Some(Item::Value(Value::String(name))) = table.get_mut(key) {
            if name.value() == old {
                let decor = name.decor().clone();
                *name = toml_edit::Formatted::new(new.to_string());
                *name.decor_mut() = decor;
            }
        }
        if let Some(Item::Value(Value::Array(names))) = table.get_mut(key) {
            for name in names.iter_mut() {
                if name.as_str() == Some(old) {
                    let decor = name.decor().clone();
                    *name = Value::from(new);
                    *name.decor_mut() = decor;
                }
            }
        }
    };
    if let Some(api) = document.get_mut("api").and_then(Item::as_table_like_mut) {
        renamed(api, "fallback");
    }
    if let Some(run) = document
        .get_mut("webhook")
        .and_then(|webhook| webhook.get_mut("run"))
        .and_then(Item::as_table_like_mut)
    {
        renamed(run, "provider");
    }
    if let Some(rules) = document
        .get_mut("automation")
        .and_then(|automation| automation.get_mut("rules"))
        .and_then(Item::as_array_of_tables_mut)
    {
        for rule in rules.iter_mut() {
            if let Some(run) = rule.get_mut("run").and_then(Item::as_table_like_mut) {
                renamed(run, "provider");
            }
        }
    }
    // A model registered as MODEL@OLD moves to MODEL@NEW, with what chooses
    // it by that name: the roles and the `preset` of runs.
    let mut moved: Vec<(String, String)> = Vec::new();
    if let Some(models) = document.get_mut("models").and_then(Item::as_table_like_mut) {
        let names: Vec<String> = models.iter().map(|(name, _)| name.to_string()).collect();
        for name in names {
            let (model, provider) = super::selection::model_key(&name);
            if provider != Some(old) {
                continue;
            }
            let to = format!("{model}@{new}");
            if models.contains_key(&to) {
                bail!("[models] already has '{to}'");
            }
            if let Some(entry) = models.remove(&name) {
                models.insert(&to, entry);
            }
            moved.push((name, to));
        }
    }
    if !moved.is_empty() {
        let chosen = |table: &mut dyn TableLike, key: &str| {
            let to = table
                .get(key)
                .and_then(Item::as_str)
                .and_then(|name| moved.iter().find(|(from, _)| from == name))
                .map(|(_, to)| to.clone());
            if let Some(to) = to {
                set_value(table, key, Some(&SettingValue::Text(to)));
            }
        };
        if let Some(agent) = document.get_mut("agent").and_then(Item::as_table_like_mut) {
            chosen(agent, "model");
        }
        if let Some(roles) = document
            .get_mut("agent")
            .and_then(|agent| agent.get_mut("roles"))
            .and_then(Item::as_table_like_mut)
        {
            let roles_set: Vec<String> = roles.iter().map(|(role, _)| role.to_string()).collect();
            for role in roles_set {
                chosen(roles, &role);
            }
        }
        if let Some(run) = document
            .get_mut("webhook")
            .and_then(|webhook| webhook.get_mut("run"))
            .and_then(Item::as_table_like_mut)
        {
            chosen(run, "preset");
        }
        if let Some(rules) = document
            .get_mut("automation")
            .and_then(|automation| automation.get_mut("rules"))
            .and_then(Item::as_array_of_tables_mut)
        {
            for rule in rules.iter_mut() {
                if let Some(run) = rule.get_mut("run").and_then(Item::as_table_like_mut) {
                    chosen(run, "preset");
                }
            }
        }
    }
    for section in ["providers", "presets", "models"] {
        if let Some(tables) = document.get_mut(section).and_then(Item::as_table_like_mut) {
            for (_, table) in tables.iter_mut() {
                if let Some(table) = table.as_table_like_mut() {
                    renamed(table, "provider");
                    renamed(table, "fallback");
                }
            }
        }
    }
    // The model of [agent] on `api` stays where it ran.
    if old == API_PROVIDER {
        let model = document
            .get("agent")
            .and_then(|agent| agent.get("model"))
            .and_then(Item::as_str)
            .map_or_else(
                || crate::application::settings::AgentSettings::default().model,
                str::to_string,
            );
        // Unregistered, or registered without a provider, it ran on `api`.
        let pinned = match super::migrate::entry(&document, &model) {
            None => Some(super::migrate::register(&mut document, new, &model, None)?),
            Some((Some(id), None, effort)) => Some(super::migrate::register_in(
                &mut document,
                new,
                &id,
                effort.as_deref(),
                true,
            )?),
            Some(_) => None,
        };
        if let Some(name) = pinned {
            let agent = table_mut(&mut document, "agent")?;
            set_value(agent, "model", Some(&SettingValue::Text(name)));
        }
    }
    Ok(document.to_string())
}

/// The table `name` of `document`, created when missing.
fn table_mut<'a>(document: &'a mut DocumentMut, name: &str) -> Result<&'a mut dyn TableLike> {
    document
        .entry(name)
        .or_insert(Item::Table(Table::new()))
        .as_table_like_mut()
        .with_context(|| format!("[{name}] is not a table"))
}

/// Remove the provider `name` from the config file at `path`. Refused while
/// a run or a fallback list names it.
pub fn remove_provider(path: &Path, name: &str) -> Result<()> {
    edit_config_file(path, false, |text| {
        let mut document: DocumentMut = text.parse().context("failed to parse TOML")?;
        let removed = document
            .get_mut("providers")
            .and_then(Item::as_table_like_mut)
            .and_then(|providers| providers.remove(name));
        if removed.is_none() {
            bail!("provider '{name}' is not in the config file");
        }
        Ok(document.to_string())
    })
}

/// Replace the config file at `path` with `edit` applied to its text, when
/// the result is a valid config. With `create`, a missing file is edited as
/// an empty one and created.
fn edit_config_file(
    path: &Path,
    create: bool,
    edit: impl FnOnce(&str) -> Result<String>,
) -> Result<()> {
    edit_config_text(path, create, |text| {
        edit(&super::migrate::settle_model_choice_text(text)?)
    })
}

/// [`edit_config_file`], with `edit` given the text as the file has it,
/// earlier spellings and all.
fn edit_config_text(
    path: &Path,
    create: bool,
    edit: impl FnOnce(&str) -> Result<String>,
) -> Result<()> {
    let (path, text) = match std::fs::canonicalize(path) {
        Ok(path) => {
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("failed to read config file {}", path.display()))?;
            (path, Some(text))
        }
        Err(error) if create && error.kind() == std::io::ErrorKind::NotFound => {
            (std::path::absolute(path)?, None)
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("failed to resolve config file {}", path.display()))
        }
    };
    let updated = edit(text.as_deref().unwrap_or_default())?;
    AppConfig::parse(&updated).context("the updated config would be invalid")?;

    let directory = path
        .parent()
        .context("config file has no parent directory")?;
    if text.is_none() {
        // The config names commands and workspaces, so a directory created for
        // it is the owner's only.
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(directory)
            .with_context(|| format!("failed to create directory {}", directory.display()))?;
    }
    let mut file = tempfile::NamedTempFile::new_in(directory)
        .with_context(|| format!("failed to write config file {}", path.display()))?;
    file.write_all(updated.as_bytes())?;
    if text.is_some() {
        std::fs::set_permissions(file.path(), std::fs::metadata(&path)?.permissions())?;
    }
    file.persist(&path)
        .with_context(|| format!("failed to replace config file {}", path.display()))?;
    Ok(())
}

pub(super) fn with_provider_changes(
    text: &str,
    name: &str,
    adding: bool,
    changes: &[(&str, Option<SettingValue>)],
) -> Result<String> {
    let mut document: DocumentMut = text.parse().context("failed to parse TOML")?;
    if name == API_PROVIDER {
        if adding {
            bail!("'{API_PROVIDER}' is always there; change it with `ano provider set {API_PROVIDER}`, or give it a name with `ano provider rename {API_PROVIDER} NAME`");
        }
        for (key, value) in changes {
            if *key == "enabled" {
                bail!("the '{API_PROVIDER}' provider cannot be disabled");
            }
            set_value(api_table_mut(&mut document)?, key, value.as_ref());
        }
        return Ok(document.to_string());
    }
    set_entry_values(&mut document, "providers", name, adding, changes)?;
    Ok(document.to_string())
}

/// Apply `changes` to the table `[SECTION.NAME]` (`providers` or `presets`).
/// `adding` requires a new entry; otherwise it must exist.
fn set_entry_values(
    document: &mut DocumentMut,
    section: &str,
    name: &str,
    adding: bool,
    changes: &[(&str, Option<SettingValue>)],
) -> Result<()> {
    // `providers` -> `provider`, `presets` -> `preset`
    let kind = section.trim_end_matches('s');
    let exists = document
        .get(section)
        .and_then(Item::as_table_like)
        .is_some_and(|entries| entries.contains_key(name));
    match (adding, exists) {
        (true, true) => {
            bail!("{kind} '{name}' already exists; change it with `ano {kind} set {name}`")
        }
        (false, false) => bail!("{kind} '{name}' is not in the config file"),
        _ => {}
    }
    let entries = document.entry(section).or_insert_with(|| {
        let mut table = Table::new();
        table.set_implicit(true);
        Item::Table(table)
    });
    let entry = entries
        .as_table_like_mut()
        .with_context(|| format!("{section} is not a table"))?
        .entry(name)
        .or_insert(Item::Table(Table::new()))
        .as_table_like_mut()
        .with_context(|| format!("{section}.{name} is not a table"))?;
    for (key, value) in changes {
        set_value(entry, key, value.as_ref());
    }
    Ok(())
}

/// Set `key` to `value`, or remove it for `None`. A replaced value keeps its
/// place and surrounding comments.
fn set_value(entry: &mut dyn TableLike, key: &str, value: Option<&SettingValue>) {
    let Some(value) = value else {
        entry.remove(key);
        return;
    };
    let mut value = match value {
        SettingValue::Text(text) => Value::from(text.as_str()),
        SettingValue::Integer(number) => Value::from(*number),
        SettingValue::Bool(flag) => Value::from(*flag),
        SettingValue::List(names) => {
            Value::Array(names.iter().map(String::as_str).collect::<Array>())
        }
    };
    if let Some(Item::Value(existing)) = entry.get(key) {
        *value.decor_mut() = existing.decor().clone();
    }
    entry.insert(key, Item::Value(value));
}

pub(super) fn with_mcp_tool_filters(text: &str, server: &McpServerConfig) -> Result<String> {
    let mut document: DocumentMut = text.parse().context("failed to parse TOML")?;
    let label = server.label.as_str();
    let has_label =
        |entry: &dyn TableLike| entry.get("label").and_then(Item::as_str) == Some(label);
    let entry: Option<&mut dyn TableLike> = match document.get_mut("mcp_servers") {
        Some(Item::ArrayOfTables(tables)) => tables
            .iter_mut()
            .map(|table| table as &mut dyn TableLike)
            .find(|entry| has_label(&**entry)),
        Some(Item::Value(Value::Array(array))) => array
            .iter_mut()
            .filter_map(|value| value.as_inline_table_mut())
            .map(|table| table as &mut dyn TableLike)
            .find(|entry| has_label(&**entry)),
        _ => None,
    };
    let entry = entry.with_context(|| format!("MCP server '{label}' is not in the config file"))?;
    set_string_list(entry, "allowed_tools", server.allowed_tools.as_deref());
    let disabled = Some(server.disabled_tools.as_slice()).filter(|names| !names.is_empty());
    set_string_list(entry, "disabled_tools", disabled);
    Ok(document.to_string())
}

fn set_string_list(entry: &mut dyn TableLike, key: &str, names: Option<&[String]>) {
    set_value(
        entry,
        key,
        names
            .map(|names| SettingValue::List(names.to_vec()))
            .as_ref(),
    );
}

/// The config file as the settings page reads it.
#[derive(Debug, Clone)]
pub struct SettingsFile {
    /// Whether the file exists; when it does not, saving creates it.
    pub exists: bool,
    /// Every key the file sets, as JSON in the shape of the file. `${VAR}`
    /// references are left as written.
    pub values: serde_json::Value,
    /// Identifies the text read, so a save does not overwrite a change made
    /// elsewhere since.
    pub revision: String,
}

/// The file changed after the page read it.
#[derive(Debug)]
pub struct SettingsConflict;

impl std::fmt::Display for SettingsConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the config file was changed elsewhere; read it again")
    }
}

impl std::error::Error for SettingsConflict {}

/// Read the config file at `path` for the settings page.
pub fn read_settings(path: &Path) -> Result<SettingsFile> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(error)
                .with_context(|| format!("failed to read config file {}", path.display()))
        }
    };
    let values = settings_values(text.as_deref().unwrap_or_default())?;
    Ok(SettingsFile {
        exists: text.is_some(),
        values,
        revision: revision(text.as_deref()),
    })
}

/// Make the config file at `path` set what `values` sets (in the shape
/// [`read_settings`] returns) among the keys of [`super::schema::SCHEMA`].
/// Only the keys that differ are written, so the rest of the file, its
/// comments included, stays as it is. Refused with [`SettingsConflict`] when
/// the file is no longer the one of `revision`, and like the other edits,
/// when the result would not be a valid config.
pub fn save_settings(path: &Path, revision_read: &str, values: &serde_json::Value) -> Result<()> {
    edit_config_text(path, true, |text| {
        let current = std::fs::metadata(path).is_ok().then_some(text);
        if revision(current) != revision_read {
            return Err(SettingsConflict.into());
        }
        with_settings(text, values)
    })
}

/// Enable and disable tools of the MCP server at `index` in `values` (in the
/// shape [`read_settings`] returns), as `ano mcp edit` does in the file.
pub fn choose_mcp_tools(
    values: &mut serde_json::Value,
    index: usize,
    enable: &[String],
    disable: &[String],
) -> Result<()> {
    let entry = values
        .get_mut("mcp_servers")
        .and_then(|servers| servers.get_mut(index))
        .with_context(|| format!("mcp_servers has no item {index}"))?;
    let mut server: McpServerConfig = serde_json::from_value(entry.clone())
        .with_context(|| format!("mcp_servers.{index} is not a valid MCP server"))?;
    // Enable first: disabling then only removes names from lists.
    server.set_tools_enabled(enable.iter().map(String::as_str), true);
    server.set_tools_enabled(disable.iter().map(String::as_str), false);
    let entry = entry
        .as_object_mut()
        .with_context(|| format!("mcp_servers.{index} is not a table"))?;
    // An empty `allowed_tools` stays: it allows no tool, no list allows all.
    match server.allowed_tools {
        Some(names) => entry.insert("allowed_tools".into(), names.into()),
        None => entry.remove("allowed_tools"),
    };
    if server.disabled_tools.is_empty() {
        entry.remove("disabled_tools");
    } else {
        entry.insert("disabled_tools".into(), server.disabled_tools.into());
    }
    Ok(())
}

fn revision(text: Option<&str>) -> String {
    use sha2::{Digest, Sha256};
    match text {
        Some(text) => hex::encode(Sha256::digest(text.as_bytes())),
        None => "missing".to_string(),
    }
}

/// What the file sets, with `[api]` under its name among the providers
/// (`providers.api`), whichever way the file spells it, and the model of
/// a run as it is spelled now.
fn settings_values(text: &str) -> Result<serde_json::Value> {
    let text = super::migrate::settle_model_choice_text(text)?;
    let mut table: toml::Table = toml::from_str(&text).context("failed to parse TOML")?;
    if let Some(api) = table.remove("api") {
        let providers = table
            .entry("providers")
            .or_insert_with(|| toml::Value::Table(toml::Table::new()))
            .as_table_mut()
            .context("providers is not a table")?;
        if providers.contains_key(API_PROVIDER) {
            bail!("[api] and [providers.{API_PROVIDER}] are the same provider; keep one of them");
        }
        providers.insert(API_PROVIDER.into(), api);
    }
    serde_json::to_value(table).context("the config file holds a value JSON cannot")
}

/// Where a change goes: keys of tables and indexes of arrays of tables.
#[derive(Debug, Clone, PartialEq)]
enum Segment {
    Key(String),
    Index(usize),
}

/// Set a key (`Some`) or remove it (`None`). An empty object at an entry
/// of a named table or an array of tables adds the entry.
type Change = (Vec<Segment>, Option<serde_json::Value>);

pub(super) fn with_settings(text: &str, values: &serde_json::Value) -> Result<String> {
    use super::schema::SCHEMA;
    // Saving writes the model of a run as it is spelled now.
    let text = &super::migrate::settle_model_choice_text(text)?;
    let old = settings_values(text)?;
    // A page from before `[providers.api]` still sends the provider as
    // `api`; read as it stands, that would be a provider taken away.
    let mut values = values.clone();
    if let Some(table) = values.as_object_mut() {
        if let Some(api) = table.remove("api") {
            let providers = table
                .entry("providers")
                .or_insert_with(|| serde_json::json!({}))
                .as_object_mut()
                .context("providers is not a table")?;
            if providers.contains_key(API_PROVIDER) {
                bail!(
                    "[api] and [providers.{API_PROVIDER}] are the same provider; keep one of them"
                );
            }
            providers.insert(API_PROVIDER.into(), api);
        }
    }
    let mut changes = Vec::new();
    diff_table(
        old.as_object(),
        values.as_object(),
        SCHEMA,
        &mut Vec::new(),
        &mut changes,
    );
    let mut document: DocumentMut = text.parse().context("failed to parse TOML")?;
    // A file that spells the provider `[api]` keeps that spelling, so
    // builds from before `[providers.api]` can still read it.
    let legacy = document.contains_key("api");
    for (path, value) in &changes {
        let applied = match path.as_slice() {
            [Segment::Key(table), Segment::Key(name), rest @ ..]
                if legacy && table == "providers" && name == API_PROVIDER =>
            {
                let mut path = vec![Segment::Key("api".into())];
                path.extend(rest.iter().cloned());
                apply_in_table(
                    document.as_table_mut(),
                    super::schema::LEGACY_API,
                    &path,
                    value.as_ref(),
                )
            }
            _ => apply_in_table(document.as_table_mut(), SCHEMA, path, value.as_ref()),
        };
        applied.with_context(|| format!("cannot change {}", describe(path)))?;
    }
    // The api provider is there without a table, so an empty one says
    // nothing, and a build from before `[providers.api]` cannot read it.
    if let Some(providers) = document
        .get_mut("providers")
        .and_then(Item::as_table_like_mut)
    {
        let empty = providers
            .get(API_PROVIDER)
            .and_then(Item::as_table_like)
            .is_some_and(|api| api.is_empty());
        if empty {
            providers.remove(API_PROVIDER);
        }
        if providers.is_empty() {
            document.remove("providers");
        }
    }
    Ok(document.to_string())
}

/// The table of the `api` provider: `[api]` where the file has it,
/// `[providers.api]` otherwise, made when missing.
fn api_table_mut(document: &mut DocumentMut) -> Result<&mut dyn TableLike> {
    if document.contains_key("api") {
        return document["api"]
            .as_table_like_mut()
            .context("[api] is not a table");
    }
    let providers = document.entry("providers").or_insert_with(|| {
        let mut table = Table::new();
        table.set_implicit(true);
        Item::Table(table)
    });
    providers
        .as_table_like_mut()
        .context("providers is not a table")?
        .entry(API_PROVIDER)
        .or_insert(Item::Table(Table::new()))
        .as_table_like_mut()
        .with_context(|| format!("[providers.{API_PROVIDER}] is not a table"))
}

fn describe(path: &[Segment]) -> String {
    path.iter()
        .map(|segment| match segment {
            Segment::Key(key) => key.clone(),
            Segment::Index(index) => index.to_string(),
        })
        .collect::<Vec<_>>()
        .join(".")
}

type JsonMap = serde_json::Map<String, serde_json::Value>;

/// The changes that make the table `old` into `new`, for the keys of `fields`.
fn diff_table(
    old: Option<&JsonMap>,
    new: Option<&JsonMap>,
    fields: &[super::schema::Field],
    path: &mut Vec<Segment>,
    changes: &mut Vec<Change>,
) {
    use super::schema::Kind;
    for field in fields {
        let before = old.and_then(|table| table.get(field.key));
        let after = new.and_then(|table| table.get(field.key));
        path.push(Segment::Key(field.key.to_string()));
        match &field.kind {
            Kind::Table { fields } => diff_table(
                before.and_then(|value| value.as_object()),
                after.and_then(|value| value.as_object()),
                fields,
                path,
                changes,
            ),
            Kind::Named { fields } => {
                let before = before.and_then(|value| value.as_object());
                let after = after.and_then(|value| value.as_object());
                for name in before.into_iter().flat_map(|entries| entries.keys()) {
                    if !after.is_some_and(|entries| entries.contains_key(name)) {
                        let mut entry = path.clone();
                        entry.push(Segment::Key(name.clone()));
                        changes.push((entry, None));
                    }
                }
                for (name, entry) in after.into_iter().flatten() {
                    path.push(Segment::Key(name.clone()));
                    let existing = before.and_then(|entries| entries.get(name));
                    if existing.is_none() {
                        changes.push((path.clone(), Some(serde_json::json!({}))));
                    }
                    diff_table(
                        existing.and_then(|value| value.as_object()),
                        entry.as_object(),
                        fields,
                        path,
                        changes,
                    );
                    path.pop();
                }
            }
            Kind::List { fields, .. } => {
                let empty = Vec::new();
                let before = before.and_then(|value| value.as_array()).unwrap_or(&empty);
                let after = after.and_then(|value| value.as_array()).unwrap_or(&empty);
                for (index, item) in after.iter().enumerate() {
                    path.push(Segment::Index(index));
                    let existing = before.get(index);
                    if existing.is_none() {
                        changes.push((path.clone(), Some(serde_json::json!({}))));
                    }
                    diff_table(
                        existing.and_then(|value| value.as_object()),
                        item.as_object(),
                        fields,
                        path,
                        changes,
                    );
                    path.pop();
                }
                // From the end, so the indexes stay where they were.
                for index in (after.len()..before.len()).rev() {
                    let mut item = path.clone();
                    item.push(Segment::Index(index));
                    changes.push((item, None));
                }
            }
            _ => {
                if before != after {
                    changes.push((path.clone(), after.cloned()));
                }
            }
        }
        path.pop();
    }
}

fn apply_in_table(
    table: &mut dyn TableLike,
    fields: &[super::schema::Field],
    path: &[Segment],
    value: Option<&serde_json::Value>,
) -> Result<()> {
    use super::schema::Kind;
    let (Some(Segment::Key(key)), rest) = (path.first(), &path[1.min(path.len())..]) else {
        bail!("expected a key");
    };
    let field = fields
        .iter()
        .find(|field| field.key == key)
        .with_context(|| format!("unknown setting '{key}'"))?;
    if rest.is_empty() {
        match value {
            None => {
                table.remove(key);
            }
            Some(value) => set_json(table, key, &field.kind, value)?,
        }
        return Ok(());
    }
    let empty = match &field.kind {
        Kind::Table { fields } => {
            let inner = table
                .entry(key)
                .or_insert_with(|| Item::Table(Table::new()))
                .as_table_like_mut()
                .with_context(|| format!("{key} is not a table"))?;
            apply_in_table(inner, fields, rest, value)?;
            inner.is_empty()
        }
        Kind::Named { fields } => {
            let entries = table
                .entry(key)
                .or_insert_with(|| {
                    let mut table = Table::new();
                    table.set_implicit(true);
                    Item::Table(table)
                })
                .as_table_like_mut()
                .with_context(|| format!("{key} is not a table"))?;
            let (Segment::Key(name), rest) = (&rest[0], &rest[1..]) else {
                bail!("expected the name of an entry of {key}");
            };
            if rest.is_empty() {
                match value {
                    None => {
                        entries.remove(name);
                    }
                    Some(_) if entries.contains_key(name) => bail!("{key}.{name} already exists"),
                    Some(_) => {
                        entries.insert(name, Item::Table(Table::new()));
                    }
                }
            } else {
                let entry = entries
                    .get_mut(name)
                    .and_then(Item::as_table_like_mut)
                    .with_context(|| format!("{key}.{name} is not a table"))?;
                apply_in_table(entry, fields, rest, value)?;
            }
            entries.is_empty()
        }
        Kind::List { fields, .. } => {
            let item = table
                .entry(key)
                .or_insert_with(|| Item::ArrayOfTables(toml_edit::ArrayOfTables::new()));
            let Segment::Index(index) = rest[0] else {
                bail!("expected an index of {key}");
            };
            let rest = &rest[1..];
            match item {
                Item::ArrayOfTables(items) => {
                    if rest.is_empty() {
                        match value {
                            None if index < items.len() => items.remove(index),
                            Some(_) if index == items.len() => items.push(Table::new()),
                            _ => bail!("{key} has no item {index}"),
                        }
                    } else {
                        let entry = items
                            .get_mut(index)
                            .with_context(|| format!("{key} has no item {index}"))?;
                        apply_in_table(entry, fields, rest, value)?;
                    }
                    items.is_empty()
                }
                Item::Value(Value::Array(items)) => {
                    if rest.is_empty() {
                        match value {
                            None if index < items.len() => {
                                items.remove(index);
                            }
                            Some(_) if index == items.len() => {
                                items.push(toml_edit::InlineTable::new())
                            }
                            _ => bail!("{key} has no item {index}"),
                        }
                    } else {
                        let entry = items
                            .get_mut(index)
                            .and_then(Value::as_inline_table_mut)
                            .with_context(|| format!("{key} has no item {index}"))?;
                        apply_in_table(entry, fields, rest, value)?;
                    }
                    items.is_empty()
                }
                _ => bail!("{key} is not an array of tables"),
            }
        }
        _ => bail!("{key} has no settings inside"),
    };
    // A table left with nothing in it says nothing; the entries of named
    // tables and arrays are removed only when asked.
    if empty {
        table.remove(key);
    }
    Ok(())
}

/// Write `value` to `key` as the kind of value `kind` says. A replaced value
/// keeps its place and surrounding comments.
fn set_json(
    table: &mut dyn TableLike,
    key: &str,
    kind: &super::schema::Kind,
    value: &serde_json::Value,
) -> Result<()> {
    use super::schema::Kind;
    use serde_json::Value as Json;
    let strings = |value: &Json| -> Result<Array> {
        value
            .as_array()
            .context("expected a list")?
            .iter()
            .map(|item| item.as_str().context("expected a list of strings"))
            .collect()
    };
    let mut converted = match (kind, value) {
        (Kind::Bool, Json::Bool(flag)) => Value::from(*flag),
        (Kind::Integer, Json::Number(number)) => {
            Value::from(number.as_i64().context("expected a whole number")?)
        }
        (Kind::Text | Kind::LongText | Kind::Model { .. } | Kind::Provider, Json::String(text)) => {
            Value::from(text.as_str())
        }
        (Kind::Choice { options }, Json::String(text)) => {
            if !options.contains(&text.as_str()) {
                bail!("expected one of {}", options.join(", "));
            }
            Value::from(text.as_str())
        }
        (Kind::Strings, _) => Value::Array(strings(value)?),
        (Kind::Pairs, Json::Object(pairs)) => {
            let mut table = toml_edit::InlineTable::new();
            for (name, value) in pairs {
                table.insert(name, Value::from(value.as_str().context("expected text")?));
            }
            Value::InlineTable(table)
        }
        _ => bail!("{key} cannot take {value}"),
    };
    // In place, so the comment above the key stays too.
    if let Some(Item::Value(existing)) = table.get_mut(key) {
        *converted.decor_mut() = existing.decor().clone();
        *existing = converted;
        return Ok(());
    }
    table.insert(key, Item::Value(converted));
    Ok(())
}
