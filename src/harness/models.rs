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
use anyhow::Result;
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
    /// `default` preset stands for (such as the run's environment).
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
        let mut role = |role: &str, preset: Option<&String>| -> Result<Option<ModelTarget>> {
            let Some(preset) = preset else {
                return Ok(None);
            };
            let chosen = config
                .select_role(base, &selection.choice, preset)
                .map_err(|error| error.context(format!("invalid preset of agent.roles.{role}")))?;
            let provider = &chosen.choice.provider;
            Ok(Some(ModelTarget {
                client: connections.get(config, provider).map_err(|error| {
                    error.context(format!(
                        "failed to connect provider '{provider}' of agent.roles.{role}"
                    ))
                })?,
                model: chosen.choice.model,
                reasoning_effort: chosen.choice.reasoning_effort,
                context_window: chosen.api.context_window,
            }))
        };
        let roles = &config.agent.roles;
        let mut subagents = SubagentModels::default();
        subagents.set(DELEGATE_ROLE, role("delegate", roles.delegate.as_ref())?);
        subagents.set(REVIEW_ROLE, role("review", roles.review.as_ref())?);
        // Without a model of its own, the reviewer is the main model, with
        // the model's default effort.
        let approval = match role("approval", roles.approval.as_ref())? {
            Some(target) => target,
            None => ModelTarget {
                client: Arc::clone(&main.client),
                model: selection.choice.model.clone(),
                reasoning_effort: None,
                context_window: None,
            },
        };
        // Without a preset, triage uses the approval reviewer's model.
        let triage = match role("triage", roles.triage.as_ref())? {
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
