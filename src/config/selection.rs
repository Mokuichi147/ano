//! The provider, model, and reasoning effort of a run: presets, the layers
//! that choose them, and their resolution.

use super::{validate_name, AppConfig, ENV_PROVIDER};
use crate::{
    application::settings::{validate_reasoning_effort, AgentSettings},
    domain::{run::RunSettings, session::ModelChoice},
    infrastructure::openai::ApiSettings,
};
use anyhow::{bail, Context, Result};
use serde::Deserialize;

/// The name of the preset that stands for the model of `[agent]` and, in an
/// unattended run, for its `run` settings.
pub const DEFAULT_PRESET: &str = "default";

/// A named set of a provider, a model, and a reasoning effort
/// (`[presets.NAME]`). Unset fields keep what lower layers chose.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PresetSettings {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    /// What the preset is for, shown in listings.
    pub description: Option<String>,
}

impl PresetSettings {
    /// The preset's settings in one line, such as `lan  model qwen  effort low`.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(provider) = &self.provider {
            parts.push(format!("provider {provider}"));
        }
        if let Some(model) = &self.model {
            parts.push(format!("model {model}"));
        }
        if let Some(effort) = &self.reasoning_effort {
            parts.push(format!("effort {effort}"));
        }
        parts.join("  ")
    }
}

/// What a model is used with unless a run says otherwise (`[models.NAME]`,
/// `NAME` being the model's name): the provider that serves it and its
/// reasoning effort. The model is chosen by its name wherever a preset is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelSettings {
    /// The provider that serves the model; without it, the one in use.
    pub provider: Option<String>,
    pub reasoning_effort: Option<String>,
}

/// One layer of a provider, model, and reasoning effort choice, such as the
/// `run` settings of an automation rule or the command line. Unset fields
/// leave the lower layers in effect; `preset` applies before the other
/// fields of the same layer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelRequest {
    pub preset: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
}

impl From<&RunSettings> for ModelRequest {
    /// The provider, model, and effort that `run` chooses.
    fn from(run: &RunSettings) -> Self {
        Self {
            preset: run.preset.clone(),
            provider: run.provider.clone(),
            model: run.model.clone(),
            reasoning_effort: run.reasoning_effort.clone(),
        }
    }
}

impl ModelRequest {
    pub fn preset(name: &str) -> Self {
        Self {
            preset: Some(name.to_string()),
            ..Self::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.preset.is_none()
            && self.provider.is_none()
            && self.model.is_none()
            && self.reasoning_effort.is_none()
    }

    /// Whether the layer chooses a model: a preset, a provider, or a model.
    /// A layer that only sets the effort keeps the model under it.
    pub fn chooses_model(&self) -> bool {
        self.preset.is_some() || self.provider.is_some() || self.model.is_some()
    }
}

impl From<&ModelChoice> for ModelRequest {
    fn from(choice: &ModelChoice) -> Self {
        Self {
            preset: None,
            provider: Some(choice.provider.clone()),
            model: Some(choice.model.clone()),
            reasoning_effort: choice.reasoning_effort.clone(),
        }
    }
}

/// The provider, model, and effort a run uses, with the provider's connection.
#[derive(Debug, Clone)]
pub struct ModelSelection {
    pub choice: ModelChoice,
    pub api: ApiSettings,
}

impl ModelSelection {
    /// Apply the model and effort to `settings` of a run.
    pub fn apply_to(&self, settings: &mut AgentSettings) {
        settings.model.clone_from(&self.choice.model);
        settings
            .reasoning_effort
            .clone_from(&self.choice.reasoning_effort);
    }

    /// `model on provider`, with the effort when one is set.
    pub fn describe(&self) -> String {
        let choice = &self.choice;
        match &choice.reasoning_effort {
            Some(effort) => format!(
                "model {} on {} (effort {effort})",
                choice.model, choice.provider
            ),
            None => format!("model {} on {}", choice.model, choice.provider),
        }
    }
}

/// The model and the provider a name of `[models]` says: `MODEL@PROVIDER`
/// is the model on that provider, so the same model can be there once per
/// provider. Without `@` the whole name is the model.
pub(super) fn model_key(name: &str) -> (&str, Option<&str>) {
    match name.rsplit_once('@') {
        Some((model, provider)) => (model, Some(provider)),
        None => (name, None),
    }
}

impl AppConfig {
    /// The models of `[models]` are chosen as presets are, by their names.
    pub(super) fn settle_models(&mut self) -> Result<()> {
        for name in self.models.keys() {
            if self.presets.contains_key(name) {
                bail!("[models] and [presets] both have '{name}'; a model is chosen by its name, so keep one of them");
            }
        }
        let settled: Vec<(String, PresetSettings)> = self
            .models
            .iter()
            .map(|(name, model)| {
                let (id, provider) = self.model_parts(name);
                let preset = PresetSettings {
                    provider: provider.map(str::to_string).or(model.provider.clone()),
                    model: Some(id.to_string()),
                    reasoning_effort: model.reasoning_effort.clone(),
                    description: None,
                };
                (name.clone(), preset)
            })
            .collect();
        self.presets.extend(settled);
        Ok(())
    }

    /// The model and the provider of a name of `[models]`. What follows the
    /// last `@` is the provider only when it names one: models have `@` in
    /// their own names too (`claude-sonnet@20240620`).
    fn model_parts<'a>(&self, name: &'a str) -> (&'a str, Option<&'a str>) {
        match model_key(name) {
            (model, Some(provider)) if self.provider_names().any(|known| known == provider) => {
                (model, Some(provider))
            }
            _ => (name, None),
        }
    }

    pub(super) fn validate_model(&self, name: &str, model: &ModelSettings) -> Result<()> {
        if name == DEFAULT_PRESET {
            bail!("'{DEFAULT_PRESET}' is reserved for the settings of [agent]");
        }
        let (id, provider) = self.model_parts(name);
        if id.trim().is_empty() || name.contains('*') {
            bail!("the name must be the model's name, or MODEL@PROVIDER for the model on one provider");
        }
        if let Some(provider) = provider {
            if model.provider.as_deref().is_some_and(|own| own != provider) {
                bail!("the name says provider '{provider}', so provider must say the same or be left out");
            }
        }
        if let Some(provider) = &model.provider {
            self.provider_settings(provider)?;
        }
        if let Some(effort) = &model.reasoning_effort {
            validate_reasoning_effort("reasoning_effort", effort)?;
        }
        Ok(())
    }

    /// The reasoning effort `[models]` gives `model` on `provider`: that of
    /// `MODEL@PROVIDER` where there is one, else that of the model's own
    /// entry when it is for this provider or for any.
    fn model_effort(&self, provider: &str, model: &str) -> Option<&str> {
        let on_provider = self.models.get(&format!("{model}@{provider}"));
        let settings = on_provider.or_else(|| {
            self.models.get(model).filter(|settings| {
                settings
                    .provider
                    .as_deref()
                    .is_none_or(|own| own == provider)
            })
        })?;
        settings.reasoning_effort.as_deref()
    }

    pub(super) fn validate_preset(&self, name: &str, preset: &PresetSettings) -> Result<()> {
        if name == DEFAULT_PRESET {
            bail!("'{DEFAULT_PRESET}' is reserved for the settings of [agent]");
        }
        validate_name(name).context("invalid preset name")?;
        if preset.provider.is_none() && preset.model.is_none() && preset.reasoning_effort.is_none()
        {
            bail!("a preset must set provider, model, or reasoning_effort");
        }
        for (field, value) in [("provider", &preset.provider), ("model", &preset.model)] {
            if value.as_ref().is_some_and(|value| value.trim().is_empty()) {
                bail!("{field} must not be empty");
            }
        }
        if let Some(provider) = &preset.provider {
            self.provider_settings(provider)?;
        }
        if let Some(effort) = &preset.reasoning_effort {
            validate_reasoning_effort("reasoning_effort", effort)?;
        }
        Ok(())
    }

    /// Fail unless `name` is a preset or `default`.
    pub fn check_preset(&self, name: &str) -> Result<()> {
        if name != DEFAULT_PRESET {
            self.preset(name)?;
        }
        Ok(())
    }

    /// The preset `name` from `[presets]`.
    pub fn preset(&self, name: &str) -> Result<&PresetSettings> {
        self.presets.get(name).with_context(|| {
            let names: Vec<&str> = std::iter::once(DEFAULT_PRESET)
                .chain(self.presets.keys().map(String::as_str))
                .collect();
            format!(
                "unknown preset '{name}'; choose one of: {}",
                names.join(", ")
            )
        })
    }

    /// The registered model or preset `[agent].model` names, if it names one.
    pub fn agent_preset(&self) -> Option<&PresetSettings> {
        self.presets.get(&self.agent.settings.model)
    }

    /// What `[agent].model` chooses: the registered model (or preset) of
    /// that name, else that model, on a provider still to be chosen.
    /// Nothing when it is not set.
    fn agent_request(&self) -> ModelRequest {
        let model = &self.agent.settings.model;
        if model.is_empty() {
            ModelRequest::default()
        } else if self.presets.contains_key(model) {
            ModelRequest::preset(model)
        } else {
            ModelRequest {
                model: Some(model.clone()),
                ..ModelRequest::default()
            }
        }
    }

    /// The provider runs use unless one is chosen: that of the model of
    /// `[agent]`. `None` until `[agent]` names a model that has one; while
    /// the file has no provider, any model runs on [`ENV_PROVIDER`].
    pub fn default_provider(&self) -> Option<&str> {
        if self.agent.settings.model.is_empty() {
            return None;
        }
        self.agent_preset()
            .and_then(|preset| preset.provider.as_deref())
            .or_else(|| self.providers.is_empty().then_some(ENV_PROVIDER))
    }

    /// The provider there is only one of: that of the file, or
    /// [`ENV_PROVIDER`] while the file has none.
    fn only_provider(&self) -> Option<&str> {
        let mut names = self.provider_names();
        match (names.next(), names.next()) {
            (None, _) => Some(ENV_PROVIDER),
            (only, None) => only,
            _ => None,
        }
    }

    /// `choice`, saved with a session, as a request for the next run.
    pub fn saved_request(&self, choice: &ModelChoice) -> ModelRequest {
        let provider = super::migrate::saved_provider(&choice.provider, self.providers.is_empty());
        ModelRequest {
            provider: Some(provider.to_string()),
            ..ModelRequest::from(choice)
        }
    }

    /// `name`, or the default provider without one, or the only one there
    /// is; fails when there are several and none is the default.
    pub fn provider_or_default<'a>(&'a self, name: Option<&'a str>) -> Result<&'a str> {
        name.or_else(|| self.default_provider())
            .or_else(|| self.only_provider())
            .context("no provider is chosen: name one, or set [agent].model to a model of [models]")
    }

    /// The model a layer that chooses the provider `name` alone runs, after
    /// `current`, a model on the provider `from`: `current` when it is
    /// registered for the provider (see `provider_models`), else the
    /// provider's model (see `provider_model`). Fails when several are
    /// registered and none of them comes first. When none is, `current`
    /// stays, unless it is registered for another provider: that provider's
    /// names mean nothing to this one.
    fn switched_model(
        &self,
        name: &str,
        from: Option<&str>,
        current: &str,
    ) -> Result<Option<String>> {
        let models = self.provider_models(name);
        if models.contains(&current) {
            return Ok(None);
        }
        if models.is_empty() {
            return match from.filter(|from| self.provider_models(from).contains(&current)) {
                Some(from) => bail!(
                    "provider '{name}' has no registered model, and '{current}' is one of '{from}'; choose a model of '{name}' as well"
                ),
                None => Ok(None),
            };
        }
        match self.provider_model(name) {
            Some(model) => Ok(Some(model.to_string())),
            None => bail!(
                "provider '{name}' has several registered models ({}); choose one of them as well",
                models.join(", ")
            ),
        }
    }

    /// Resolve the provider, model, and reasoning effort of a run from
    /// `requests`, lowest precedence first (for example an automation
    /// rule's `run`, then the command line).
    ///
    /// The model of `[agent]` comes first. In each request, its preset
    /// applies first and its own fields over it. A request that names a
    /// model uses it. A request that names only a provider switches to the
    /// model registered for it (see `switched_model`), and otherwise keeps
    /// the model from lower layers. The effort is kept until a layer sets
    /// one, or changes to a model that `[models]` gives an effort, which that
    /// model then starts with.
    pub fn select_model(&self, requests: &[ModelRequest]) -> Result<ModelSelection> {
        let base = self.agent_request();
        let mut provider: Option<String> =
            self.providers.is_empty().then(|| ENV_PROVIDER.to_string());
        let mut model = self.agent.settings.model.clone();
        let mut reasoning_effort = None;
        let mut named = false;
        for (index, request) in std::iter::once(&base).chain(requests).enumerate() {
            let preset = match request.preset.as_deref() {
                None | Some(DEFAULT_PRESET) => None,
                Some(name) => Some(self.preset(name)?),
            };
            let layers = preset
                .map(|preset| (&preset.provider, &preset.model, &preset.reasoning_effort))
                .into_iter()
                .chain([(&request.provider, &request.model, &request.reasoning_effort)]);
            // Once the request says an effort (its preset's too), a model
            // it also names does not bring its own.
            let mut asked = false;
            for (layer_provider, layer_model, layer_effort) in layers {
                let before = model.clone();
                asked |= layer_effort.is_some();
                if let Some(name) = layer_provider {
                    self.provider_settings(name)?;
                    if layer_model.is_none() {
                        if let Some(switched) =
                            self.switched_model(name, provider.as_deref(), &model)?
                        {
                            model = switched;
                        }
                    }
                    provider = Some(name.clone());
                }
                if let Some(name) = layer_model {
                    if name.trim().is_empty() {
                        bail!("model must not be empty");
                    }
                    model.clone_from(name);
                    named = index > 0;
                }
                if let Some(effort) = layer_effort {
                    validate_reasoning_effort("reasoning effort", effort)?;
                    reasoning_effort = Some(effort.clone());
                }
                if (!asked && model != before) || index == 0 {
                    if let Some(effort) =
                        self.model_effort(provider.as_deref().unwrap_or_default(), &model)
                    {
                        reasoning_effort = Some(effort.to_string());
                    }
                }
            }
        }
        if model.is_empty() {
            bail!("no model is chosen: register one under [models] and set [agent].model to its name, or choose one for this run");
        }
        // A model chosen for this run can only mean the one provider. That of
        // [agent] may be from before the provider was added, so it does not.
        let provider = provider.or_else(|| {
            named
                .then(|| self.only_provider())
                .flatten()
                .map(str::to_string)
        });
        let Some(provider) = provider else {
            bail!("no provider is chosen for the model '{model}': register the model under [models] with its provider, or choose a provider for this run");
        };
        if !self.provider_enabled(&provider) {
            bail!("provider '{provider}' is disabled; enable it with `ano provider enable {provider}`");
        }
        let api = self.provider_settings(&provider)?;
        if !api.model_filter().is_enabled(&model) {
            bail!("model '{model}' is disabled for provider '{provider}'; enable it with `ano model enable {model} --provider {provider}` or choose another model");
        }
        Ok(ModelSelection {
            api,
            choice: ModelChoice {
                provider,
                model,
                reasoning_effort,
            },
        })
    }

    /// The selection of a role that uses `preset`, applied over `current`,
    /// the main agent's selection. `default` is the selection of `base`,
    /// the layers under any choice made during the run (such as an
    /// automation rule's `run`).
    pub fn select_role(
        &self,
        base: &[ModelRequest],
        current: &ModelChoice,
        preset: &str,
    ) -> Result<ModelSelection> {
        if preset == DEFAULT_PRESET {
            return self.select_model(base);
        }
        self.select_model(&[ModelRequest::from(current), ModelRequest::preset(preset)])
    }
}
