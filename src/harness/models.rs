//! The providers and models of a run: clients connected from the config
//! file, and the models of the main agent and of its roles.

use crate::{
    application::{
        agent::{Agent, ModelTarget, SubagentModels, DELEGATE_ROLE},
        ports::{ApprovalHandler, ConversationStore, ResponsesApi},
    },
    config::{AppConfig, ModelRequest, ModelSelection},
    harness::review::REVIEW_ROLE,
    infrastructure::{
        fallback::{FallbackClient, FallbackTarget},
        openai::create_client,
    },
};
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};

/// The client of the provider `name`. When the provider lists `fallback`
/// providers, requests move to them in order while it is unavailable.
/// Disabled fallbacks, and those whose own model is disabled, are left out;
/// one that cannot be set up (for example without a login) is skipped with a
/// warning so the primary still works.
pub fn connect_provider(config: &AppConfig, name: &str) -> Result<Arc<dyn ResponsesApi>> {
    let settings = config.provider_settings(name)?;
    let primary = create_client(&settings)?;
    let mut fallbacks = Vec::new();
    for next in &settings.fallback {
        if !config.provider_enabled(next) {
            continue;
        }
        let fallback = config.provider_settings(next)?;
        let filter = fallback.model_filter();
        // The provider's model, else the first registered one it enables.
        let serves: Vec<String> = config
            .provider_models(next)
            .into_iter()
            .map(str::to_string)
            .collect();
        let model = match config.provider_model(next) {
            Some(model) if !filter.is_enabled(model) => continue,
            Some(model) => Some(model.to_string()),
            None => serves
                .iter()
                .find(|model| filter.is_enabled(model))
                .cloned(),
        };
        match create_client(&fallback) {
            Ok(client) => fallbacks.push(FallbackTarget {
                name: next.clone(),
                client,
                model,
                models: filter,
                serves,
            }),
            Err(error) => {
                eprintln!("warning: skipped fallback provider '{next}' of '{name}': {error:#}")
            }
        }
    }
    Ok(if fallbacks.is_empty() {
        primary
    } else {
        Arc::new(FallbackClient::new(name, primary, fallbacks))
    })
}

/// Clients by provider name, so the main agent and its roles share the
/// client of a provider they have in common.
#[derive(Default, Clone)]
pub struct Connections {
    clients: HashMap<String, Arc<dyn ResponsesApi>>,
}

impl Connections {
    /// Use `client` for the provider `name`.
    pub fn insert(&mut self, name: &str, client: Arc<dyn ResponsesApi>) {
        self.clients.insert(name.to_string(), client);
    }

    /// The client of the provider `name`, connected on first use.
    pub fn get(&mut self, config: &AppConfig, name: &str) -> Result<Arc<dyn ResponsesApi>> {
        if let Some(client) = self.clients.get(name) {
            return Ok(Arc::clone(client));
        }
        let client = connect_provider(config, name)?;
        self.insert(name, Arc::clone(&client));
        Ok(client)
    }
}

/// Stands for a model that was not chosen, where nothing is known to need
/// it: a request fails, saying why.
struct Unusable(String);

#[async_trait]
impl ResponsesApi for Unusable {
    fn base_url(&self) -> &str {
        ""
    }

    async fn create_response(&self, _payload: &Value) -> Result<Value> {
        Err(anyhow!("{}", self.0))
    }

    async fn compact_response(&self, _payload: &Value) -> Result<Value> {
        Err(anyhow!("{}", self.0))
    }
}

impl ModelTarget {
    /// A model whose every request fails with `problem`.
    pub(crate) fn unusable(problem: String) -> Self {
        Self {
            client: Arc::new(Unusable(problem)),
            model: String::new(),
            reasoning_effort: None,
            context_window: None,
        }
    }
}

/// The models of one run: the main agent's, and those of its roles.
pub struct RunModels {
    pub main: ModelTarget,
    /// The reviewer of `approval_mode = "auto"`.
    pub approval: ModelTarget,
    /// The triage of automation events.
    pub triage: ModelTarget,
    pub subagents: SubagentModels,
}

impl RunModels {
    /// Resolve the models of a run whose main agent uses `selection`. Roles
    /// in `[agent.roles]` apply their preset over it; `base` is what the
    /// `default` preset stands for (such as the run's environment). A role
    /// whose model cannot be used is left without one, with a warning; only
    /// the main agent's model fails the run.
    pub fn resolve(
        config: &AppConfig,
        base: &[ModelRequest],
        selection: &ModelSelection,
        connections: &mut Connections,
    ) -> Result<Self> {
        let main = ModelTarget {
            client: connections.get(config, &selection.choice.provider)?,
            model: selection.choice.model.clone(),
            reasoning_effort: selection.choice.reasoning_effort.clone(),
            context_window: selection.api.context_window,
        };
        // One role's model must not stop every run: a role whose model cannot
        // be used (its provider is off, or has no login) is as one without a
        // model of its own.
        let mut role = |role: &str, preset: Option<&String>| -> Option<ModelTarget> {
            let preset = preset?;
            connect_role(config, base, selection, connections, preset)
                .inspect_err(|error| {
                    eprintln!(
                        "warning: ignored the model '{preset}' of agent.roles.{role}: {error:#}"
                    )
                })
                .ok()
        };
        let roles = &config.agent.roles;
        let mut subagents = SubagentModels::default();
        subagents.set(DELEGATE_ROLE, role("delegate", roles.delegate.as_ref()));
        subagents.set(REVIEW_ROLE, role("review", roles.review.as_ref()));
        // Without a model of its own, the reviewer is the main model, with
        // the model's default effort.
        let approval = match role("approval", roles.approval.as_ref()) {
            Some(target) => target,
            None => ModelTarget {
                client: Arc::clone(&main.client),
                model: selection.choice.model.clone(),
                reasoning_effort: None,
                context_window: None,
            },
        };
        // Without a preset, triage uses the approval reviewer's model.
        let triage = match role("triage", roles.triage.as_ref()) {
            Some(target) => target,
            None => approval.clone(),
        };
        Ok(Self {
            main,
            approval,
            triage,
            subagents,
        })
    }
}

/// The model of a role that uses `preset`, applied over `selection`.
fn connect_role(
    config: &AppConfig,
    base: &[ModelRequest],
    selection: &ModelSelection,
    connections: &mut Connections,
    preset: &str,
) -> Result<ModelTarget> {
    let chosen = config.select_role(base, &selection.choice, preset)?;
    let provider = &chosen.choice.provider;
    Ok(ModelTarget {
        client: connections
            .get(config, provider)
            .with_context(|| format!("failed to connect provider '{provider}'"))?,
        model: chosen.choice.model,
        reasoning_effort: chosen.choice.reasoning_effort,
        context_window: chosen.api.context_window,
    })
}

/// Continue the conversation of `agent` in `store` with the model `layers`
/// choose, and return that choice. The roles follow the new model; `base`
/// is what their `default` preset stands for. `approval` gives the approval
/// handler for the new reviewer. Nothing changes when any step fails.
pub fn switch_model(
    config: &AppConfig,
    layers: &[ModelRequest],
    base: &[ModelRequest],
    connections: &mut Connections,
    agent: &mut Agent,
    store: &mut dyn ConversationStore,
    approval: impl FnOnce(ModelTarget) -> Arc<dyn ApprovalHandler>,
) -> Result<ModelSelection> {
    let next = config.select_model(layers)?;
    let models = RunModels::resolve(config, base, &next, connections)?;
    store.switch_model(&next.choice, models.main.client.base_url())?;
    agent.replace_model(models.main, approval(models.approval), models.subagents);
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = "[agent]\nmodel = 'main'\n[providers.lan]\nbase_url = 'http://127.0.0.1:9/v1'\n[providers.off]\nbase_url = 'http://127.0.0.1:8/v1'\nenabled = false\n[models.main]\nprovider = 'lan'\n[models.small]\nprovider = 'lan'\n[models.gone]\nprovider = 'off'\n";

    fn resolve(roles: &str) -> Result<RunModels> {
        let config = AppConfig::parse(&format!("{CONFIG}[agent.roles]\n{roles}")).unwrap();
        let selection = config.select_model(&[]).unwrap();
        RunModels::resolve(&config, &[], &selection, &mut Connections::default())
    }

    #[test]
    fn a_role_whose_provider_is_off_runs_on_the_main_model() {
        let models =
            resolve("review = 'gone'\ndelegate = 'small'\napproval = 'gone'\ntriage = 'gone'")
                .unwrap();
        assert_eq!(models.main.model, "main");
        assert!(models.subagents.get(REVIEW_ROLE).is_none());
        assert_eq!(models.approval.model, "main");
        assert_eq!(models.triage.model, "main");
        // The other roles keep theirs.
        assert_eq!(models.subagents.get(DELEGATE_ROLE).unwrap().model, "small");
    }

    #[test]
    fn triage_falls_back_to_the_model_of_approval() {
        let models = resolve("approval = 'small'\ntriage = 'gone'").unwrap();
        assert_eq!(models.triage.model, "small");
    }
}
