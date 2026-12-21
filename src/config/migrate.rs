//! The earlier spellings of the model a run uses, rewritten into the current
//! one: `[agent].model` names a model of `[models]` (or a preset), and the
//! provider and the reasoning effort come with it.
//!
//! Earlier, `[agent]` had `provider`, `reasoning_effort`, and
//! `approval_model`, `[agent.roles]` had `default`, and each provider had the
//! `model` (and `approval_model`) a switch to it used. Reading a file, and
//! each change to it, moves them: the main agent's choice to `[agent].model`,
//! registering its model under `[models]` when no entry has it, and the
//! reviewer of the provider in use to `[agent.roles].approval`. A provider's
//! model stays a choice, under `[models]` when no entry has it, and presets
//! and `run` tables that chose the provider alone name it. A reviewer of a
//! provider not in use had no effect and is dropped.
//!
//! Earlier still, one provider was always there: `api`, written as the table
//! `[api]`. It ran the models that were not registered, and the others took
//! the timeout, the retries, and streaming from it. A file with `[api]`
//! becomes one where `api` is a provider like any other: what the others took
//! from it is written into them, and the model of `[agent]` that ran on it is
//! registered for it. Nothing outside this module knows the name.

use anyhow::{bail, Context, Result};
use toml_edit::{DocumentMut, Item, Table, TableLike, Value};

/// The provider that was always there.
const API: &str = "api";

/// What the other providers took from `[api]` when they left it out.
const SHARED_KEYS: &[&str] = &["timeout_secs", "max_retries", "stream"];

/// Where a provider without a `base_url` went.
const OPENAI_URL: &str = "https://api.openai.com/v1";

/// `text` with the earlier spellings rewritten; unchanged without them.
pub(super) fn settle_text(text: &str) -> Result<String> {
    let mut document: DocumentMut = text.parse().context("failed to parse TOML")?;
    if settle(&mut document)? {
        Ok(document.to_string())
    } else {
        Ok(text.to_string())
    }
}

/// Rewrite the earlier spellings in `document`; whether there were any.
fn settle(document: &mut DocumentMut) -> Result<bool> {
    let api = settle_api(document)?;
    let choice = settle_model_choice(document)?;
    let earlier = api.is_some() || choice;
    let has_api = document
        .get("providers")
        .and_then(Item::as_table_like)
        .is_some_and(|providers| providers.contains_key(API));
    // Without a table of its own it was still there to be named.
    let used = names_api(document);
    if !earlier && !has_api && !used {
        return Ok(false);
    }
    // The model of [agent] with no provider ran on `api`, also while the file
    // already spelled it `[providers.api]`.
    let model = document
        .get("agent")
        .and_then(|agent| agent.get("model"))
        .and_then(Item::as_str)
        .unwrap_or_default()
        .to_string();
    let pinned = match entry(document, &model) {
        _ if model.is_empty() => None,
        None => Some((model.clone(), None)),
        Some((Some(id), None, effort)) => Some((id, effort)),
        Some(_) => None,
    };
    if !earlier && has_api && pinned.is_none() {
        return Ok(false);
    }
    if let Some((id, effort)) = pinned {
        let name = register(document, API, &id, effort.as_deref(), true)?;
        if name != model {
            set_text(document, &["agent"], "model", &name)?;
        }
        // What chose a provider without a model of its own ran this one there.
        let with_models = providers_with_models(document);
        fill_models(document, |table, provider| {
            let own = provider == API
                || table.contains_key("preset")
                || with_models.iter().any(|name| name == provider);
            (!own).then(|| id.clone())
        });
    }
    let used = names_api(document);
    let providers = document
        .entry("providers")
        .or_insert_with(implicit_table)
        .as_table_like_mut()
        .context("providers is not a table")?;
    if used && !providers.contains_key(API) {
        providers.insert(API, Item::Table(Table::new()));
    }
    // It held what the others took, and was no provider anyone used.
    if api == Some(ApiTable::OnlyShared) && !used && providers.len() > 1 {
        providers.remove(API);
    }
    if providers.is_empty() {
        document.remove("providers");
    }
    Ok(true)
}

/// What `[api]` was in a file.
#[derive(PartialEq)]
enum ApiTable {
    Provider,
    /// Nothing but what the other providers took from it.
    OnlyShared,
}

/// Move `[api]` to `[providers.api]`, and what the other providers took
/// from it into them. `None` when the file has no `[api]`.
fn settle_api(document: &mut DocumentMut) -> Result<Option<ApiTable>> {
    let Some(mut api) = document.remove(API) else {
        return Ok(None);
    };
    if let Some(table) = api.as_table_mut() {
        table.set_dotted(false);
        table.set_implicit(false);
    }
    let table = api.as_table_like().context("[api] is not a table")?;
    let shared: Vec<(&str, Value)> = SHARED_KEYS
        .iter()
        .filter_map(|key| {
            let mut value = table.get(key)?.as_value()?.clone();
            value.decor_mut().clear();
            Some((*key, value))
        })
        .collect();
    let kind = if table.iter().all(|(key, _)| SHARED_KEYS.contains(&key)) {
        ApiTable::OnlyShared
    } else {
        ApiTable::Provider
    };
    let providers = document
        .entry("providers")
        .or_insert_with(implicit_table)
        .as_table_like_mut()
        .context("providers is not a table")?;
    if providers.contains_key(API) {
        bail!("[api] and [providers.{API}] are the same provider; keep one of them");
    }
    for (_, provider) in providers.iter_mut() {
        let Some(provider) = provider.as_table_like_mut() else {
            continue;
        };
        for (key, value) in &shared {
            if !provider.contains_key(key) {
                provider.insert(key, Item::Value(value.clone()));
            }
        }
        // OPENAI_BASE_URL was for `[api]` alone.
        let text = |key: &str| provider.get(key).and_then(Item::as_str);
        if !provider.contains_key("base_url")
            && text("auth") != Some("chatgpt")
            && text("wire_api") != Some("anthropic")
        {
            provider.insert("base_url", toml_edit::value(OPENAI_URL));
        }
    }
    providers.insert(API, api);
    Ok(Some(kind))
}

/// A table whose own header is not written, only those of its entries.
fn implicit_table() -> Item {
    let mut table = Table::new();
    table.set_implicit(true);
    Item::Table(table)
}

/// Whether anything in `document` names the provider `api`.
fn names_api(document: &DocumentMut) -> bool {
    let is_api = |item: Option<&Item>| item.and_then(Item::as_str) == Some(API);
    let entries = |section: &str| {
        document
            .get(section)
            .and_then(Item::as_table_like)
            .into_iter()
            .flat_map(|entries| entries.iter())
    };
    let run_of =
        |table: &dyn TableLike| is_api(table.get("run").and_then(|run| run.get("provider")));
    entries("models")
        .chain(entries("presets"))
        .any(|(_, entry)| is_api(entry.get("provider")))
        || entries("models").any(|(name, _)| super::selection::model_key(name).1 == Some(API))
        || entries("providers").any(|(_, provider)| {
            provider
                .get("fallback")
                .and_then(Item::as_array)
                .is_some_and(|names| names.iter().any(|name| name.as_str() == Some(API)))
        })
        || document
            .get("webhook")
            .and_then(Item::as_table_like)
            .is_some_and(run_of)
        || match document
            .get("automation")
            .and_then(|automation| automation.get("rules"))
        {
            Some(Item::ArrayOfTables(rules)) => rules.iter().any(|rule| run_of(rule)),
            // `rules = [{ ... }]`
            Some(Item::Value(Value::Array(rules))) => rules
                .iter()
                .filter_map(Value::as_inline_table)
                .any(|rule| run_of(rule)),
            _ => false,
        }
}

/// Rewrite the earlier spellings of the model a run uses; whether there
/// were any.
fn settle_model_choice(document: &mut DocumentMut) -> Result<bool> {
    // What each provider switched to: its model and reviewer.
    let mut switched: Vec<(String, Option<String>, Option<String>)> = Vec::new();
    if let Some(providers) = document
        .get_mut("providers")
        .and_then(Item::as_table_like_mut)
    {
        for (name, provider) in providers.iter_mut() {
            // `api` never had them: they stay, to be refused.
            if name == API {
                continue;
            }
            // A provider left with nothing is still there.
            if let Some(table) = provider.as_table_mut() {
                table.set_implicit(false);
            }
            let Some(provider) = provider.as_table_like_mut() else {
                continue;
            };
            let table = format!("providers.{name}");
            let model = take_text(provider, "model", &table)?;
            let reviewer = take_text(provider, "approval_model", &table)?;
            if model.is_some() || reviewer.is_some() {
                switched.push((name.to_string(), model, reviewer));
            }
        }
    }
    let (provider, effort, reviewer, default, model) =
        match document.get_mut("agent").and_then(Item::as_table_like_mut) {
            Some(agent) => {
                let default = match agent.get_mut("roles").and_then(Item::as_table_like_mut) {
                    Some(roles) => {
                        let default = take_text(roles, "default", "agent.roles")?;
                        if roles.is_empty() {
                            agent.remove("roles");
                        }
                        default
                    }
                    None => None,
                };
                (
                    take_text(agent, "provider", "agent")?,
                    take_text(agent, "reasoning_effort", "agent")?,
                    take_text(agent, "approval_model", "agent")?,
                    default,
                    agent
                        .get("model")
                        .and_then(Item::as_str)
                        .map(str::to_string),
                )
            }
            None => (None, None, None, None, None),
        };
    let earlier = !switched.is_empty()
        || provider.is_some()
        || effort.is_some()
        || reviewer.is_some()
        || default.is_some();
    if !earlier {
        return Ok(false);
    }

    let provider = provider.unwrap_or_else(|| API.to_string());
    let switched_to = |name: &str| {
        switched
            .iter()
            .find(|(provider, _, _)| provider == name)
            .map(|(_, model, reviewer)| (model.clone(), reviewer.clone()))
            .unwrap_or_default()
    };
    // The main agent: the preset of the default role over [agent], else the
    // model of [agent]'s provider (that of [agent] for `api`). What the
    // preset leaves out came from [agent]: when [agent] gave it something,
    // the model is registered with what it gave.
    let mut provider = provider;
    let mut effort = effort;
    let mut chosen_model = None;
    let default = match default {
        Some(name) => match entry(document, &name) {
            Some((own_model, own_provider, own_effort)) => {
                let inherits = own_model.is_none()
                    || (own_provider.is_none() && provider != API)
                    || (own_effort.is_none() && effort.is_some());
                if inherits {
                    provider = own_provider.unwrap_or(provider);
                    effort = own_effort.or(effort);
                    chosen_model = own_model;
                    None
                } else {
                    Some(name)
                }
            }
            None => bail!(
                "agent.roles.default names '{name}', which is not a model of [models] or a preset"
            ),
        },
        None => None,
    };
    let main_provider = match default {
        Some(name) => {
            let in_use = registered_provider(document, &name).unwrap_or(provider);
            set_text(document, &["agent"], "model", &name)?;
            in_use
        }
        None => {
            let model = match (chosen_model, provider.as_str(), switched_to(&provider).0) {
                (Some(model), _, _) => Some(model),
                (None, API, _) | (None, _, None) => model.clone(),
                (None, _, Some(model)) => Some(model),
            };
            if !provider_names(document).contains(&provider) {
                bail!("[agent] names the unknown provider '{provider}'");
            }
            // Without a model there is none to register: it is still to be
            // chosen.
            if let Some(model) = model {
                // A name of [models] was the model itself on `api`.
                let taken = ["models", "presets"].iter().any(|table| {
                    document
                        .get(table)
                        .and_then(|entries| entries.get(&model))
                        .is_some()
                });
                if provider != API || effort.is_some() || taken {
                    let name = register(document, &provider, &model, effort.as_deref(), false)?;
                    set_text(document, &["agent"], "model", &name)?;
                }
            }
            provider
        }
    };
    // The reviewer of the provider in use, unless a role chose one.
    let reviewer = match main_provider.as_str() {
        API => reviewer,
        name => switched_to(name).1,
    };
    let chosen = document
        .get("agent")
        .and_then(|agent| agent.get("roles"))
        .and_then(|roles| roles.get("approval"))
        .is_some();
    if let Some(reviewer) = reviewer.filter(|_| !chosen) {
        let name = register(document, &main_provider, &reviewer, None, false)?;
        set_text(document, &["agent", "roles"], "approval", &name)?;
    }
    // The model of each provider stays a choice.
    for (name, model, _) in &switched {
        if let Some(model) = model {
            register(document, name, model, None, false)?;
        }
    }
    // A preset or a `run` that chose a provider alone switched to its model
    // (that of [agent] for `api`): it now names it.
    let switched_model = |name: &str| match name {
        API => model.clone(),
        name => switched_to(name).0,
    };
    fill_models(document, |_, name| switched_model(name));
    Ok(true)
}

/// Give each preset and `run` that names a provider but no model the one
/// `model` says for it and the provider.
fn fill_models(document: &mut DocumentMut, model: impl Fn(&dyn TableLike, &str) -> Option<String>) {
    let fill = |table: &mut dyn TableLike| {
        if table.contains_key("model") {
            return;
        }
        let Some(name) = table.get("provider").and_then(Item::as_str) else {
            return;
        };
        if let Some(model) = model(table, name) {
            table.insert("model", toml_edit::value(model));
        }
    };
    let root = document.as_table_mut();
    if let Some(presets) = root.get_mut("presets").and_then(Item::as_table_like_mut) {
        for (_, preset) in presets.iter_mut() {
            if let Some(preset) = preset.as_table_like_mut() {
                fill(preset);
            }
        }
    }
    if let Some(run) = root
        .get_mut("webhook")
        .and_then(|webhook| webhook.get_mut("run"))
        .and_then(Item::as_table_like_mut)
    {
        fill(run);
    }
    let rules = root
        .get_mut("automation")
        .and_then(|automation| automation.get_mut("rules"));
    let fill_rule = |rule: &mut dyn TableLike| {
        if let Some(run) = rule.get_mut("run").and_then(Item::as_table_like_mut) {
            fill(run);
        }
    };
    match rules {
        Some(Item::ArrayOfTables(rules)) => {
            rules.iter_mut().for_each(|rule| fill_rule(rule));
        }
        // `rules = [{ ... }]`
        Some(Item::Value(Value::Array(rules))) => {
            for rule in rules.iter_mut().filter_map(Value::as_inline_table_mut) {
                fill_rule(rule);
            }
        }
        _ => {}
    }
}

/// The providers a model of `[models]`, or a preset with a model, names.
fn providers_with_models(document: &DocumentMut) -> Vec<String> {
    let entries = |section: &str| {
        document
            .get(section)
            .and_then(Item::as_table_like)
            .into_iter()
            .flat_map(|entries| entries.iter())
    };
    let presets = entries("presets")
        .filter(|(_, preset)| preset.get("model").is_some())
        .filter_map(|(_, preset)| Some(preset.get("provider")?.as_str()?.to_string()));
    entries("models")
        .filter_map(|(name, entry)| model_entry(document, name, entry).1)
        .chain(presets)
        .collect()
}

/// Refuse an edited config that names `api` without having it: reading it
/// would take it for an earlier file, and bring the provider back.
pub(super) fn refuse_missing_api(text: &str) -> Result<()> {
    let document: DocumentMut = text.parse().context("failed to parse TOML")?;
    let there = document
        .get("providers")
        .and_then(Item::as_table_like)
        .is_some_and(|providers| providers.contains_key(API));
    if !there && names_api(&document) {
        bail!("the provider '{API}' is not in the config file, but a model, a preset, a `run`, or a `fallback` uses it; change that first");
    }
    Ok(())
}

/// The provider a session saved as `name` runs on: before a config file had
/// any, the one of the environment was `api`.
pub(super) fn saved_provider(name: &str, without_providers: bool) -> &str {
    if without_providers && name == API {
        super::ENV_PROVIDER
    } else {
        name
    }
}

/// The model, provider, and effort of the registered model or preset `name`.
#[allow(clippy::type_complexity)]
fn entry(
    document: &DocumentMut,
    name: &str,
) -> Option<(Option<String>, Option<String>, Option<String>)> {
    let text = |item: &Item, key: &str| item.get(key).and_then(Item::as_str).map(str::to_string);
    if let Some(item) = document.get("models").and_then(|models| models.get(name)) {
        let (model, provider) = model_entry(document, name, item);
        return Some((Some(model), provider, text(item, "reasoning_effort")));
    }
    let preset = document
        .get("presets")
        .and_then(|presets| presets.get(name))?;
    Some((
        text(preset, "model"),
        text(preset, "provider"),
        text(preset, "reasoning_effort"),
    ))
}

/// Remove `key` from `table` (named `name` in errors) and return its text.
fn take_text(table: &mut dyn TableLike, key: &str, name: &str) -> Result<Option<String>> {
    match table.remove(key) {
        None => Ok(None),
        Some(item) => match item.as_str() {
            Some(text) => Ok(Some(text.to_string())),
            None => bail!("{name}.{key} must be a string"),
        },
    }
}

/// Set `key` of the table at `path` to `text`, making the tables.
fn set_text(document: &mut DocumentMut, path: &[&str], key: &str, text: &str) -> Result<()> {
    let mut table: &mut dyn TableLike = document.as_table_mut();
    for name in path {
        table = table
            .entry(name)
            .or_insert(Item::Table(Table::new()))
            .as_table_like_mut()
            .with_context(|| format!("{} is not a table", path.join(".")))?;
    }
    // In place, so the comments above the key stay.
    if let Some(Item::Value(existing)) = table.get_mut(key) {
        let decor = existing.decor().clone();
        *existing = Value::from(text);
        *existing.decor_mut() = decor;
        return Ok(());
    }
    table.insert(key, toml_edit::value(text));
    Ok(())
}

/// The names of the providers in `document`, `api` among them.
fn provider_names(document: &DocumentMut) -> Vec<String> {
    let mut names: Vec<String> = document
        .get("providers")
        .and_then(Item::as_table_like)
        .map(|providers| providers.iter().map(|(name, _)| name.to_string()).collect())
        .unwrap_or_default();
    names.push(API.to_string());
    names
}

/// The model and the provider an entry of `[models]` named `name` stands
/// for: `MODEL@PROVIDER` names the provider, else its `provider` key does.
fn model_entry(document: &DocumentMut, name: &str, entry: &Item) -> (String, Option<String>) {
    if let Some((model, provider)) = name.rsplit_once('@') {
        if provider_names(document)
            .iter()
            .any(|known| known == provider)
        {
            return (model.to_string(), Some(provider.to_string()));
        }
    }
    let provider = entry
        .get("provider")
        .and_then(Item::as_str)
        .map(str::to_string);
    (name.to_string(), provider)
}

/// The provider of the registered model or preset `name`, when it has one.
fn registered_provider(document: &DocumentMut, name: &str) -> Option<String> {
    if let Some(entry) = document.get("models").and_then(|models| models.get(name)) {
        return model_entry(document, name, entry).1;
    }
    document
        .get("presets")
        .and_then(|presets| presets.get(name))
        .and_then(|preset| preset.get("provider"))
        .and_then(Item::as_str)
        .map(str::to_string)
}

/// The name of a model of `[models]` for `model` on `provider`, given
/// `effort` when it has none, or of a preset for it with `effort` (any
/// effort for `None`), registering it under `[models]` when there is none.
/// With `pinned`, an entry of `[models]` that names no provider (and so runs
/// on any) is not one for `provider`.
fn register(
    document: &mut DocumentMut,
    provider: &str,
    model: &str,
    effort: Option<&str>,
    pinned: bool,
) -> Result<String> {
    let effort_of = |entry: &Item| {
        entry
            .get("reasoning_effort")
            .and_then(Item::as_str)
            .map(str::to_string)
    };
    let fits = |own: Option<String>| effort.is_none() || own.as_deref() == effort;
    let mut found = None;
    if let Some(models) = document.get("models").and_then(Item::as_table_like) {
        for (name, entry) in models.iter() {
            let (id, own) = model_entry(document, name, entry);
            let on_provider = match own.as_deref() {
                Some(own) => own == provider,
                None => !pinned,
            };
            // The effort of a model of [models] was over that of [agent].
            if id == model && on_provider {
                found = Some((name.to_string(), effort_of(entry).is_none()));
                break;
            }
        }
    }
    if let Some((name, without_effort)) = found {
        if let (Some(effort), true) = (effort, without_effort) {
            set_text(document, &["models", &name], "reasoning_effort", effort)?;
        }
        return Ok(name);
    }
    if let Some(presets) = document.get("presets").and_then(Item::as_table_like) {
        for (name, preset) in presets.iter() {
            let text = |key: &str| preset.get(key).and_then(Item::as_str);
            if text("model") == Some(model)
                && text("provider") == Some(provider)
                && fits(effort_of(preset))
            {
                return Ok(name.to_string());
            }
        }
    }
    let taken = |name: &str| {
        ["models", "presets"].iter().any(|table| {
            document
                .get(table)
                .and_then(Item::as_table_like)
                .is_some_and(|entries| entries.contains_key(name))
        })
    };
    let (name, own_provider) = if taken(model) {
        (format!("{model}@{provider}"), false)
    } else {
        (model.to_string(), true)
    };
    if taken(&name) {
        bail!("cannot register model '{model}' of provider '{provider}' under [models]: '{name}' is taken");
    }
    let models = document.entry("models").or_insert_with(implicit_table);
    let models = models
        .as_table_like_mut()
        .context("models is not a table")?;
    let mut entry = Table::new();
    if own_provider {
        entry.insert("provider", toml_edit::value(provider));
    }
    if let Some(effort) = effort {
        entry.insert("reasoning_effort", toml_edit::value(effort));
    }
    models.insert(&name, Item::Table(entry));
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settled(text: &str) -> String {
        settle_text(text).unwrap()
    }

    #[test]
    fn comments_above_a_rewritten_key_stay() {
        let text = "[agent]\n# the model\nmodel = 'gpt-main' # main\n[agent.roles]\ndefault = 'best'\n[presets.best]\nprovider = 'lan'\nmodel = 'x'\n[providers.lan]\n";
        let settled = settled(text);
        assert!(
            settled.contains("# the model\nmodel = \"best\" # main"),
            "{settled}"
        );
    }

    #[test]
    fn a_file_without_earlier_spellings_is_left_as_it_is() {
        let text = "[agent]\nmodel = 'qwen'  # the model\n[models.qwen]\nprovider = 'lan'\n[providers.lan]\n";
        assert_eq!(settled(text), text);
    }

    #[test]
    fn the_provider_of_agent_becomes_a_registered_model() {
        let text = "[agent]\nmodel = 'gpt-main'\nprovider = 'lan'\nreasoning_effort = 'low'\n[providers.lan]\nbase_url = 'http://x/v1'\nmodel = 'qwen'\n";
        let document: DocumentMut = settled(text).parse().unwrap();
        assert_eq!(document["agent"]["model"].as_str(), Some("qwen"));
        assert!(document["agent"].get("provider").is_none());
        assert!(document["agent"].get("reasoning_effort").is_none());
        assert!(document["providers"]["lan"].get("model").is_none());
        assert_eq!(document["models"]["qwen"]["provider"].as_str(), Some("lan"));
        assert_eq!(
            document["models"]["qwen"]["reasoning_effort"].as_str(),
            Some("low")
        );
    }

    #[test]
    fn the_default_role_becomes_the_model_of_agent() {
        let text = "[agent]\nmodel = 'gpt-main'\nprovider = 'chatgpt'\n[agent.roles]\ndefault = 'best'\n[providers.chatgpt]\nmodel = 'gpt-main'\n[providers.strata]\nmodel = 'small'\n[presets.best]\nprovider = 'strata'\nmodel = 'large'\n[presets.quick]\nprovider = 'strata'\nmodel = 'small'\n[presets.main]\nprovider = 'chatgpt'\nmodel = 'gpt-main'\nreasoning_effort = 'max'\n";
        let document: DocumentMut = settled(text).parse().unwrap();
        assert_eq!(document["agent"]["model"].as_str(), Some("best"));
        assert!(document["agent"].get("roles").is_none());
        // Each provider's model is there already, as a preset.
        assert!(document.get("models").is_none(), "{document}");
    }

    #[test]
    fn the_reviewer_of_the_provider_in_use_becomes_the_approval_role() {
        let text = "[agent]\nprovider = 'lan'\napproval_model = 'gpt-mini'\n[providers.lan]\nmodel = 'qwen'\napproval_model = 'qwen-mini'\n[providers.other]\napproval_model = 'dropped'\n";
        let document: DocumentMut = settled(text).parse().unwrap();
        assert_eq!(
            document["agent"]["roles"]["approval"].as_str(),
            Some("qwen-mini")
        );
        assert_eq!(
            document["models"]["qwen-mini"]["provider"].as_str(),
            Some("lan")
        );
        assert!(document["models"].get("gpt-mini").is_none());
        assert!(document["models"].get("dropped").is_none());

        // On `api`, [agent]'s reviewer; a chosen role stays.
        let text = "[agent]\nmodel = 'gpt-main'\napproval_model = 'gpt-mini'\n";
        let document: DocumentMut = settled(text).parse().unwrap();
        assert_eq!(document["agent"]["model"].as_str(), Some("gpt-main"));
        assert_eq!(
            document["agent"]["roles"]["approval"].as_str(),
            Some("gpt-mini")
        );
        let text = "[agent]\napproval_model = 'gpt-mini'\n[agent.roles]\napproval = 'judge'\n[presets.judge]\nmodel = 'j'\n";
        let document: DocumentMut = settled(text).parse().unwrap();
        assert_eq!(
            document["agent"]["roles"]["approval"].as_str(),
            Some("judge")
        );
    }

    #[test]
    fn a_default_preset_keeps_what_it_took_from_agent() {
        let text = "[agent]\nprovider = 'lan'\nreasoning_effort = 'high'\n[agent.roles]\ndefault = 'big'\n[providers.lan]\n[presets.big]\nmodel = 'qwen-72b'\n";
        let document: DocumentMut = settled(text).parse().unwrap();
        assert_eq!(document["agent"]["model"].as_str(), Some("qwen-72b"));
        assert_eq!(
            document["models"]["qwen-72b"]["provider"].as_str(),
            Some("lan")
        );
        assert_eq!(
            document["models"]["qwen-72b"]["reasoning_effort"].as_str(),
            Some("high")
        );
        // One that names nothing was an error, and stays one.
        let dangling = "[agent.roles]\ndefault = 'missing'\n";
        assert!(settle_text(dangling).is_err());
    }

    #[test]
    fn a_provider_chosen_alone_names_the_model_it_switched_to() {
        let text = "[agent]\nmodel = 'gpt-main'\n[providers.lan]\nmodel = 'qwen'\n[presets.quick]\nprovider = 'lan'\nreasoning_effort = 'low'\n[presets.cloud]\nprovider = 'api'\n[webhook.run]\nprovider = 'lan'\n[[automation.rules]]\nname = 'r'\nrun = { provider = 'lan', model = 'own' }\n";
        let document: DocumentMut = settled(text).parse().unwrap();
        assert_eq!(document["presets"]["quick"]["model"].as_str(), Some("qwen"));
        assert_eq!(
            document["presets"]["cloud"]["model"].as_str(),
            Some("gpt-main")
        );
        assert_eq!(document["webhook"]["run"]["model"].as_str(), Some("qwen"));
        let rule = &document["automation"]["rules"][0];
        assert_eq!(rule["run"]["model"].as_str(), Some("own"));
    }

    #[test]
    fn a_name_taken_by_another_provider_gets_the_provider_after_at() {
        let text = "[agent]\nprovider = 'lan'\n[providers.lan]\nmodel = 'qwen'\n[providers.mac]\n[models.qwen]\nprovider = 'mac'\n";
        let document: DocumentMut = settled(text).parse().unwrap();
        assert_eq!(document["agent"]["model"].as_str(), Some("qwen@lan"));
        assert!(document["models"]["qwen@lan"].get("provider").is_none());
    }

    #[test]
    fn the_effort_of_agent_on_api_goes_to_its_model() {
        let text = "[agent]\nmodel = 'gpt-main'\nreasoning_effort = 'high'\n";
        let document: DocumentMut = settled(text).parse().unwrap();
        assert_eq!(document["agent"]["model"].as_str(), Some("gpt-main"));
        assert_eq!(
            document["models"]["gpt-main"]["reasoning_effort"].as_str(),
            Some("high")
        );
        assert_eq!(
            document["models"]["gpt-main"]["provider"].as_str(),
            Some("api")
        );
    }
}
