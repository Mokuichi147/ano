//! Lazy tool discovery: `tool_search` selects the few tools whose schemas
//! are sent with the next request.

use super::{extension::RunInfo, mcp_runtime::McpRuntime, Agent};
use crate::domain::{
    mcp::{McpServerConfig, McpTransport},
    plan::TASK_PLAN_NAME,
    policy::UserPolicy,
    text::cut,
    tool::{ToolContext, ToolDefinition, DELEGATE_TASK_NAME, TOOL_SEARCH_NAME},
};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Upper bound on the list of loadable tools appended to one run's
/// instructions. Tools beyond it can still be found with `tool_search`.
const MAX_TOOL_CATALOG_BYTES: usize = 8 * 1024;
/// Tool descriptions in search results are cut to this many characters,
/// followed by '…'.
const MAX_DESCRIPTION_CHARS: usize = 240;

/// Tools loaded with `tool_search`. A search adds its results to what
/// earlier searches loaded, so a task can search for one capability after
/// another without losing the first; past a limit, the tools loaded longest
/// ago are dropped (`keep_newest`) to keep requests small.
#[derive(Default)]
pub(super) struct ActiveTools {
    local: BTreeSet<String>,
    /// Responses-managed MCP server label -> selected tool names.
    responses_mcp: BTreeMap<String, Vec<String>>,
    /// Function aliases of directly connected MCP tools.
    direct_mcp: BTreeSet<String>,
    /// The loaded tools from the oldest to the newest search.
    order: Vec<Loaded>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Loaded {
    Local(String),
    DirectMcp(String),
    /// Server label and tool name.
    ResponsesMcp(String, String),
}

impl ActiveTools {
    /// The loaded local tools. The fields change only through `add` and
    /// `keep_newest`, which keep them in step with `order`.
    pub(super) fn local(&self) -> &BTreeSet<String> {
        &self.local
    }

    /// Responses-managed MCP server label -> the loaded tool names.
    pub(super) fn responses_mcp(&self) -> &BTreeMap<String, Vec<String>> {
        &self.responses_mcp
    }

    /// Function aliases of the loaded directly connected MCP tools.
    pub(super) fn direct_mcp(&self) -> &BTreeSet<String> {
        &self.direct_mcp
    }

    /// Load `tool`, or mark it the newest when it is loaded already.
    fn add(&mut self, tool: Loaded) {
        self.order.retain(|loaded| loaded != &tool);
        match &tool {
            Loaded::Local(name) => {
                self.local.insert(name.clone());
            }
            Loaded::DirectMcp(name) => {
                self.direct_mcp.insert(name.clone());
            }
            Loaded::ResponsesMcp(label, name) => {
                let selected = self.responses_mcp.entry(label.clone()).or_default();
                if !selected.contains(name) {
                    selected.push(name.clone());
                }
            }
        }
        self.order.push(tool);
    }

    fn remove(&mut self, tool: &Loaded) {
        match tool {
            Loaded::Local(name) => {
                self.local.remove(name);
            }
            Loaded::DirectMcp(name) => {
                self.direct_mcp.remove(name);
            }
            Loaded::ResponsesMcp(label, name) => {
                if let Some(selected) = self.responses_mcp.get_mut(label) {
                    selected.retain(|selected| selected != name);
                    if selected.is_empty() {
                        self.responses_mcp.remove(label);
                    }
                }
            }
        }
    }

    /// Load the local tool `name`, as a search would.
    #[cfg(test)]
    pub(super) fn add_local(&mut self, name: &str) {
        self.add(Loaded::Local(name.to_string()));
    }

    /// Load the tool `name` of the Responses-managed MCP server `label`.
    #[cfg(test)]
    pub(super) fn add_responses_mcp(&mut self, label: &str, name: &str) {
        self.add(Loaded::ResponsesMcp(label.to_string(), name.to_string()));
    }

    /// Add the tools of `other`, a later search, as the newest.
    pub(super) fn merge(&mut self, other: ActiveTools) {
        for tool in other.order {
            self.add(tool);
        }
    }

    /// Keep the `limit` tools loaded most recently, dropping the others.
    pub(super) fn keep_newest(&mut self, limit: usize) {
        let excess = self.order.len().saturating_sub(limit);
        for tool in self.order.drain(..excess).collect::<Vec<_>>() {
            self.remove(&tool);
        }
    }

    /// The selection that the `tool_search` calls in a conversation's
    /// history built, so a new turn can still call the tools that earlier
    /// turns loaded. Without it the model sees its past calls but not the
    /// tools, and may announce a capability it can no longer call. Policy and
    /// availability are checked again when the request's tools are built.
    pub(super) fn from_history(history: &[Value], limit: usize) -> Self {
        let searches: BTreeSet<&str> = history
            .iter()
            .filter(|item| item["type"] == "function_call" && item["name"] == TOOL_SEARCH_NAME)
            .filter_map(|item| item["call_id"].as_str())
            .collect();
        let mut active = Self::default();
        for item in history {
            if item["type"] != "function_call_output"
                || !item["call_id"]
                    .as_str()
                    .is_some_and(|id| searches.contains(id))
            {
                continue;
            }
            let Some(results) = item["output"]
                .as_str()
                .and_then(|output| serde_json::from_str::<Value>(output).ok())
                .and_then(|output| output["tools"].as_array().cloned())
            else {
                continue;
            };
            active.merge(Self::from_results(&results));
            active.keep_newest(limit);
        }
        active
    }

    /// The selection that the results of one search make.
    fn from_results(results: &[Value]) -> Self {
        let mut active = Self::default();
        for result in results {
            let Some(name) = result["name"].as_str() else {
                continue;
            };
            active.add(
                match (
                    result["server_label"].as_str(),
                    result["function_name"].as_str(),
                ) {
                    (Some(_), Some(function_name)) => Loaded::DirectMcp(function_name.to_string()),
                    (Some(label), None) => {
                        Loaded::ResponsesMcp(label.to_string(), name.to_string())
                    }
                    (None, _) => Loaded::Local(name.to_string()),
                },
            );
        }
        active
    }
}

/// How many tools searches keep loaded at once: two searches' worth, so a
/// task can use what it found for one step while it searches for the next.
pub(super) fn loaded_tools_limit(tool_discovery_limit: usize) -> usize {
    tool_discovery_limit.saturating_mul(2).max(1)
}

impl Agent {
    /// The Responses-managed MCP servers this run can offer to the model.
    fn responses_servers<'a>(
        &'a self,
        mcp_runtime: &'a McpRuntime,
    ) -> impl Iterator<Item = &'a McpServerConfig> + 'a {
        self.mcp.configs().iter().filter(|server| {
            server.transport() == McpTransport::Responses
                && !mcp_runtime.is_unavailable(&server.label)
        })
    }

    /// The tools of the next request. `depth` is the nesting of the run;
    /// only the top-level run may delegate to a sub-agent.
    pub(super) fn response_tools(
        &self,
        active: &ActiveTools,
        mcp_runtime: &McpRuntime,
        depth: usize,
        context: &ToolContext,
    ) -> Result<Vec<Value>> {
        let mut tools = Vec::new();
        if !self.policy.is_disabled(TOOL_SEARCH_NAME) {
            tools.push(tool_search_definition().as_response_tool());
        }
        if !self.policy.is_disabled(TASK_PLAN_NAME) {
            tools.push(task_plan_definition().as_response_tool());
        }
        if depth == 0 && !self.policy.is_disabled(DELEGATE_TASK_NAME) {
            tools.push(delegate_task_definition().as_response_tool());
        }
        let run = RunInfo {
            depth,
            context,
            registry: &self.registry,
        };
        for extension in &self.extensions {
            tools.extend(
                extension
                    .tools()
                    .into_iter()
                    .filter(|definition| {
                        !self.policy.is_disabled(&definition.name)
                            && extension.offers(&definition.name, &run)
                            && definition.can_run(context)
                    })
                    .map(|definition| definition.as_response_tool()),
            );
        }

        tools.extend(
            self.registry
                .definitions(&self.policy)
                .into_iter()
                .filter(|definition| {
                    (definition.always_offered || active.local.contains(&definition.name))
                        && definition.can_run(context)
                })
                .map(|definition| definition.as_response_tool()),
        );

        for server in self.responses_servers(mcp_runtime) {
            let Some(selected_tools) = active.responses_mcp.get(&server.label) else {
                continue;
            };
            if let Some(tool) = responses_mcp_tool(server, &self.policy, selected_tools)? {
                tools.push(tool);
            }
        }

        for (server, tool) in mcp_runtime.tools() {
            if !active.direct_mcp.contains(&tool.function_name) {
                continue;
            }
            let description = format!(
                "MCP tool '{}' on server '{}'. {}",
                tool.name,
                server.config().label,
                tool.description
            );
            tools.push(json!({
                "type": "function",
                "name": tool.function_name,
                "description": description,
                "parameters": tool.input_schema,
                "strict": false,
            }));
        }
        Ok(tools)
    }

    /// Instructions naming the tools that `tool_search` can load. Only a few
    /// tools are offered before a search, so without this list the model
    /// cannot tell that a capability exists and answers from memory or says
    /// it cannot help. Names are enough to pick search words, so schemas and
    /// descriptions stay out; the list is cut at `MAX_TOOL_CATALOG_BYTES`.
    /// `None` when `tool_search` is disabled or nothing can be loaded.
    pub(super) fn tool_catalog(
        &self,
        mcp_runtime: &McpRuntime,
        context: &ToolContext,
    ) -> Option<String> {
        if self.policy.is_disabled(TOOL_SEARCH_NAME) {
            return None;
        }
        let mut local = self
            .registry
            .definitions(&self.policy)
            .into_iter()
            .filter(|definition| !definition.always_offered && definition.can_run(context))
            .map(|definition| definition.name)
            .collect::<Vec<_>>();
        local.sort();

        // Label, description, and tool names of each MCP server, in the
        // order they are configured.
        let mut servers: Vec<(String, Option<String>, Vec<String>)> = Vec::new();
        for server in self.responses_servers(mcp_runtime) {
            let names = server
                .discoverable_tools(&self.policy)
                .into_iter()
                .map(|tool| tool.name)
                .collect::<Vec<_>>();
            servers.push((server.label.clone(), server.description.clone(), names));
        }
        for (server, tool) in mcp_runtime.tools() {
            let config = server.config();
            match servers
                .iter_mut()
                .find(|(label, ..)| *label == config.label)
            {
                Some((_, _, names)) => names.push(tool.name.clone()),
                None => servers.push((
                    config.label.clone(),
                    config.description.clone(),
                    vec![tool.name.clone()],
                )),
            }
        }
        servers.retain(|(_, _, names)| !names.is_empty());
        if local.is_empty() && servers.is_empty() {
            return None;
        }

        let mut lines = Vec::new();
        if !local.is_empty() {
            lines.push(("- Local tools".to_string(), local));
        }
        for (label, description, names) in servers {
            let heading = match description {
                Some(description) => format!(
                    "- MCP server {label} ({})",
                    description.split_whitespace().collect::<Vec<_>>().join(" ")
                ),
                None => format!("- MCP server {label}"),
            };
            lines.push((heading, names));
        }

        let mut list = String::new();
        let mut omitted = false;
        'lines: for (heading, names) in lines {
            if list.len() + heading.len() + 2 > MAX_TOOL_CATALOG_BYTES {
                omitted = true;
                break;
            }
            list.push('\n');
            list.push_str(&heading);
            for (index, name) in names.iter().enumerate() {
                let separator = if index == 0 { ": " } else { ", " };
                if list.len() + separator.len() + name.len() > MAX_TOOL_CATALOG_BYTES {
                    omitted = true;
                    break 'lines;
                }
                list.push_str(separator);
                list.push_str(name);
            }
        }
        let mut text = format!(
            "# Tools you can load\nBesides the tools offered in this request, {TOOL_SEARCH_NAME} can load the tools listed below. Check this list before answering from memory or saying you cannot do something: when a listed tool can look up, fetch, or act on what the user asks about (for example current events, the user's accounts and devices, or files in the workspace), load it with {TOOL_SEARCH_NAME}, searching with words from its name, and use it instead of guessing. Answer directly only when no listed tool fits.\n{list}"
        );
        if omitted {
            text.push_str(&format!(
                "\n(More tools are not listed; {TOOL_SEARCH_NAME} finds them too.)"
            ));
        }
        Some(text)
    }

    /// Local tools named like `name` (the same prefix before `_`, such as
    /// `workspace_`) that can run in `context` but are not loaded.
    pub(super) fn unloaded_local_siblings(
        &self,
        name: &str,
        active: &ActiveTools,
        context: &ToolContext,
    ) -> Vec<String> {
        let Some((prefix, _)) = name.split_once('_') else {
            return Vec::new();
        };
        let prefix = format!("{prefix}_");
        self.registry
            .definitions(&self.policy)
            .into_iter()
            .filter(|definition| {
                definition.name != name
                    && definition.name.starts_with(&prefix)
                    && !definition.always_offered
                    && definition.can_run(context)
                    && !active.local.contains(&definition.name)
            })
            .map(|definition| definition.name)
            .collect()
    }

    /// Tools that cannot run in `context` (see `ToolDefinition::can_run`)
    /// are left out of the results.
    pub(super) fn search_tools(
        &self,
        arguments: &Value,
        mcp_runtime: &McpRuntime,
        context: &ToolContext,
    ) -> Result<ToolSearchSelection> {
        let query = arguments["query"]
            .as_str()
            .context("tool_search.query must be a string")?
            .trim()
            .to_string();
        let limit = self.settings.tool_discovery_limit.clamp(1, 64);
        let terms = query
            .split_whitespace()
            .map(|term| term.to_lowercase())
            .collect::<Vec<_>>();

        let mut candidates = Vec::new();
        for definition in self.registry.definitions(&self.policy) {
            if !definition.can_run(context) {
                continue;
            }
            if let Some(score) = score_candidate(
                &terms,
                &[definition.name.clone(), definition.description.clone()],
            ) {
                candidates.push(SearchCandidate {
                    kind: "function",
                    server_label: None,
                    name: definition.name,
                    description: definition.description,
                    score,
                    function_name: None,
                    always_offered: definition.always_offered,
                });
            }
        }

        for server in self.responses_servers(mcp_runtime) {
            for catalog in server.discoverable_tools(&self.policy) {
                let description = catalog.description.unwrap_or_else(|| {
                    format!("MCP tool '{}' on server '{}'.", catalog.name, server.label)
                });
                if let Some(score) = score_mcp_candidate(
                    &terms,
                    &[catalog.name.clone(), description.clone()],
                    server,
                ) {
                    candidates.push(SearchCandidate {
                        kind: "mcp",
                        server_label: Some(server.label.clone()),
                        name: catalog.name,
                        description,
                        score,
                        function_name: None,
                        always_offered: false,
                    });
                }
            }
        }

        for (server, tool) in mcp_runtime.tools() {
            if let Some(score) = score_mcp_candidate(
                &terms,
                &[tool.name.clone(), tool.description.clone()],
                server.config(),
            ) {
                candidates.push(SearchCandidate {
                    kind: "mcp",
                    server_label: Some(server.config().label.clone()),
                    name: tool.name.clone(),
                    description: tool.description.clone(),
                    score,
                    function_name: Some(tool.function_name.clone()),
                    always_offered: false,
                });
            }
        }

        candidates.sort_by(|left, right| {
            right
                .score
                .cmp(&left.score)
                .then_with(|| left.kind.cmp(right.kind))
                .then_with(|| left.name.cmp(&right.name))
        });
        candidates.truncate(limit);

        let mut active = ActiveTools::default();
        let mut results = Vec::new();
        for candidate in candidates {
            let mut result = json!({
                "kind": candidate.kind,
                "name": candidate.name,
                "description": cut(&candidate.description, MAX_DESCRIPTION_CHARS),
            });
            if candidate.always_offered {
                // Offered with every request already; the search loads
                // nothing new for it.
                result["always_offered"] = json!(true);
            }
            if let Some(server_label) = candidate.server_label {
                result["server_label"] = json!(server_label.clone());
                if let Some(function_name) = candidate.function_name {
                    result["function_name"] = json!(function_name.clone());
                    active.add(Loaded::DirectMcp(function_name));
                } else {
                    active.add(Loaded::ResponsesMcp(server_label, candidate.name.clone()));
                }
            } else {
                active.add(Loaded::Local(candidate.name.clone()));
            }
            results.push(result);
        }

        Ok(ToolSearchSelection {
            query,
            results,
            active,
        })
    }
}

struct SearchCandidate {
    kind: &'static str,
    server_label: Option<String>,
    name: String,
    description: String,
    score: usize,
    function_name: Option<String>,
    /// Sent with every request, loaded or not.
    always_offered: bool,
}

pub(super) struct ToolSearchSelection {
    pub query: String,
    pub results: Vec<Value>,
    pub active: ActiveTools,
}

fn tool_search_definition() -> ToolDefinition {
    ToolDefinition::new(
        TOOL_SEARCH_NAME,
        "Search the registered local tools and MCP tools by capability. Use this before attempting a tool that is not currently available; only the returned tools are loaded for the next step. Use short keywords; tool names and descriptions are usually in English.",
        json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "Capability, action, or data to search for"}
            },
            "required": ["query"],
            "additionalProperties": false
        }),
    )
}

fn score_candidate(terms: &[String], fields: &[String]) -> Option<usize> {
    if terms.is_empty() {
        return Some(0);
    }
    let haystack = fields
        .iter()
        .map(|field| field.to_lowercase())
        .collect::<Vec<_>>();
    let score = terms
        .iter()
        .map(|term| {
            haystack
                .iter()
                .enumerate()
                .filter(|(_, field)| field.contains(term.as_str()))
                .map(|(index, _)| if index == 0 { 3 } else { 1 })
                .sum::<usize>()
        })
        .sum::<usize>();
    (score > 0).then_some(score)
}

/// Score an MCP tool by its own name and description. The server's label
/// and description describe every tool on the server, so they only add to
/// the score of a tool that matches by itself, unless every term matches the
/// server (a query that names the server). Otherwise a word shared with the
/// server description would fill the results with all of its tools.
fn score_mcp_candidate(
    terms: &[String],
    tool_fields: &[String],
    server: &McpServerConfig,
) -> Option<usize> {
    let server_fields = [
        server.label.to_lowercase(),
        server
            .description
            .clone()
            .unwrap_or_default()
            .to_lowercase(),
    ];
    let server_matches = |term: &String| {
        server_fields
            .iter()
            .filter(|field| field.contains(term.as_str()))
            .count()
    };
    let server_score = terms.iter().map(server_matches).sum::<usize>();
    match score_candidate(terms, tool_fields) {
        Some(score) => Some(score + server_score),
        None if terms.iter().all(|term| server_matches(term) > 0) => Some(server_score),
        None => None,
    }
}

pub fn delegate_task_definition() -> ToolDefinition {
    ToolDefinition::new(
        DELEGATE_TASK_NAME,
        "Hand a self-contained task to a sub-agent that works in a fresh conversation with the same tools and permissions, and get back its final report. Use it for broad investigation (such as surveying many files) or independent parts of the work, so your own context stays focused. The sub-agent cannot see this conversation: state the goal, the relevant context, and what the report should contain. Several calls in one response run in parallel; do not give parallel sub-agents overlapping file edits. Sub-agents cannot delegate further.",
        json!({
            "type": "object",
            "properties": {
                "task": {"type": "string", "description": "Complete instructions for the sub-agent"}
            },
            "required": ["task"],
            "additionalProperties": false
        }),
    )
}

pub fn task_plan_definition() -> ToolDefinition {
    ToolDefinition::new(TASK_PLAN_NAME,
        "Read or update this task's plan and goal. Use steps=null and goal=null to read. To update, send the current expected_revision (initially 0) with all steps and/or the whole goal; a null field keeps its current value. Use stable ids, at most one in_progress step, and detail for blocked reasons or completion evidence. Only the user sets a goal (its objective); do not create one yourself, and send goal=null unless the plan already has a goal. For a goal the user set, define concrete, checkable acceptance criteria that cover every condition its objective states; send objective=null, as the user's objective is always kept. Mark a criterion met only after verifying it (for example by running a check or reading the result), with the evidence; mark it blocked with the reason if it cannot be met. Changing or dropping steps or criteria requires an explanation. Plans persist with a session. Plan state is not proof that verification passed.",
        json!({"type":"object","properties":{
            "expected_revision":{"type":["integer","null"],"minimum":0},
            "explanation":{"type":["string","null"]},
            "steps":{"type":["array","null"],"minItems":1,"maxItems":50,"items":{
                "type":"object","properties":{
                    "id":{"type":"string"},"description":{"type":"string"},
                    "status":{"type":"string","enum":["pending","in_progress","completed","blocked"]},
                    "detail":{"type":["string","null"]}
                },"required":["id","description","status","detail"],"additionalProperties":false}},
            "goal":{"type":["object","null"],"properties":{
                "objective":{"type":["string","null"]},
                "acceptance":{"type":"array","minItems":1,"maxItems":20,"items":{
                    "type":"object","properties":{
                        "id":{"type":"string"},"description":{"type":"string"},
                        "status":{"type":"string","enum":["pending","met","blocked"]},
                        "evidence":{"type":["string","null"]}
                    },"required":["id","description","status","evidence"],"additionalProperties":false}}
            },"required":["objective","acceptance"],"additionalProperties":false}
        },"required":["expected_revision","explanation","steps","goal"],"additionalProperties":false}))
}

/// Build the Responses API `mcp` tool that exposes only `selected_tools`.
///
/// Returns `None` when nothing selected is allowed for the policy, so a
/// server is never delegated to the provider without a function filter.
pub(super) fn responses_mcp_tool(
    server: &McpServerConfig,
    policy: &UserPolicy,
    selected_tools: &[String],
) -> Result<Option<Value>> {
    if server.transport() != McpTransport::Responses {
        bail!(
            "MCP server '{}' uses a direct transport and cannot be delegated to the Responses API",
            server.label
        );
    }
    server.validate()?;

    let filtered: Vec<&String> = selected_tools
        .iter()
        .filter(|name| server.is_tool_allowed(policy, name))
        .collect();
    if filtered.is_empty() {
        return Ok(None);
    }

    let mut tool = json!({
        "type": "mcp",
        "server_label": server.label,
        "require_approval": server.require_approval.as_str(),
        "allowed_tools": filtered,
    });

    if let Some(url) = &server.url {
        tool["server_url"] = json!(url);
    }
    if let Some(tunnel_id) = &server.tunnel_id {
        tool["tunnel_id"] = json!(tunnel_id);
    }
    if let Some(description) = &server.description {
        tool["server_description"] = json!(description);
    }

    if let Some(authorization_env) = &server.authorization_env {
        let authorization = std::env::var(authorization_env).with_context(|| {
            format!(
                "MCP server '{}' requires environment variable '{}'",
                server.label, authorization_env
            )
        })?;
        tool["authorization"] = json!(authorization);
    }

    Ok(Some(tool))
}
