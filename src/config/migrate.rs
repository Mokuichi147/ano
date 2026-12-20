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
//! model stays a choice, under `[models]` when no entry has it. A reviewer
//! of a provider not in use, and the effort of `[agent]` under a preset of
//! `[agent.roles].default`, had no effect and are dropped.

use super::API_PROVIDER;
use crate::application::settings::AgentSettings;
use anyhow::{bail, Context, Result};
use toml_edit::{DocumentMut, Item, Table, TableLike, Value};

/// `text` with the earlier spellings rewritten; unchanged without them.
pub(super) fn settle_model_choice_text(text: &str) -> Result<String> {
    let mut document: DocumentMut = text.parse().context("failed to parse TOML")?;
    if settle_model_choice(&mut document)? {
        Ok(document.to_string())
    } else {
        Ok(text.to_string())
    }
}

/// Rewrite the earlier spellings in `document`; whether there were any.
pub(super) fn settle_model_choice(document: &mut DocumentMut) -> Result<bool> {
    // What each provider switched to: its model and reviewer.
    let mut switched: Vec<(String, Option<String>, Option<String>)> = Vec::new();
    if let Some(providers) = document
        .get_mut("providers")
        .and_then(Item::as_table_like_mut)
    {
        for (name, provider) in providers.iter_mut() {
            // `api` never had them: they stay, to be refused.
            if name == API_PROVIDER {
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

    let provider = provider.unwrap_or_else(|| API_PROVIDER.to_string());
    let switched_to = |name: &str| {
        switched
            .iter()
            .find(|(provider, _, _)| provider == name)
            .map(|(_, model, reviewer)| (model.clone(), reviewer.clone()))
            .unwrap_or_default()
    };
    // The main agent: the preset of the default role over [agent], else the
    // model of [agent]'s provider (that of [agent] for `api`).
    // A preset of the default role that names no model applied over [agent].
    let mut provider = provider;
    let mut effort = effort;
    let default = match default {
        Some(name) => match document
            .get("presets")
            .and_then(|presets| presets.get(&name))
        {
            Some(preset)
                if preset.get("model").is_none()
                    && document
                        .get("models")
                        .and_then(|models| models.get(&name))
                        .is_none() =>
            {
                let text = |key: &str| preset.get(key).and_then(Item::as_str).map(str::to_string);
                provider = text("provider").unwrap_or(provider);
                effort = text("reasoning_effort").or(effort);
                None
            }
            _ => Some(name),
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
            let model = match (provider.as_str(), switched_to(&provider).0) {
                (API_PROVIDER, _) | (_, None) => {
                    model.unwrap_or_else(|| AgentSettings::default().model)
                }
                (_, Some(model)) => model,
            };
            // A name of [models] was the model itself on `api`.
            let taken = ["models", "presets"].iter().any(|table| {
                document
                    .get(table)
                    .and_then(|entries| entries.get(&model))
                    .is_some()
            });
            if provider != API_PROVIDER || effort.is_some() || taken {
                let name = register(document, &provider, &model, effort.as_deref())?;
                set_text(document, &["agent"], "model", &name)?;
            }
            provider
        }
    };
    // The reviewer of the provider in use, unless a role chose one.
    let reviewer = match main_provider.as_str() {
        API_PROVIDER => reviewer,
        name => switched_to(name).1,
    };
    let chosen = document
        .get("agent")
        .and_then(|agent| agent.get("roles"))
        .and_then(|roles| roles.get("approval"))
        .is_some();
    if let Some(reviewer) = reviewer.filter(|_| !chosen) {
        let name = register(document, &main_provider, &reviewer, None)?;
        set_text(document, &["agent", "roles"], "approval", &name)?;
    }
    // The model of each provider stays a choice.
    for (name, model, _) in &switched {
        if let Some(model) = model {
            register(document, name, model, None)?;
        }
    }
    Ok(true)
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
    names.push(API_PROVIDER.to_string());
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
pub(super) fn register(
    document: &mut DocumentMut,
    provider: &str,
    model: &str,
    effort: Option<&str>,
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
            let on_provider = own.as_deref().unwrap_or(provider) == provider;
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
    let models = document.entry("models").or_insert_with(|| {
        let mut table = Table::new();
        table.set_implicit(true);
        Item::Table(table)
    });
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
        settle_model_choice_text(text).unwrap()
    }

    #[test]
    fn comments_above_a_rewritten_key_stay() {
        let text = "[agent]\n# the model\nmodel = 'gpt-main' # main\n[agent.roles]\ndefault = 'best'\n[presets.best]\nmodel = 'x'\n";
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
