//! Directly connected MCP servers (`stdio` and `streamable_http`).
//!
//! An [`McpPool`] owns the connections and shares them between runs, so a
//! stdio server process is started once rather than once per task. A server
//! is connected only when one of its tools is called: what it offers is kept
//! in an [`McpToolStore`] from the last connection. The application applies
//! each run's user policy to the borrowed servers.

use crate::{
    application::ports::{DirectMcpServer, DirectMcpTool, McpGateway, McpServerFailure},
    domain::{
        mcp::{McpServerConfig, McpToolCatalog, McpTransport},
        policy::UserPolicy,
        text::cut,
        tool::DIRECT_MCP_PREFIX,
    },
    infrastructure::{
        mcp_oauth::OAuthStore,
        mcp_tools::{McpTool, McpToolStore},
        tools::CAN_START_PROCESSES,
    },
};
use anyhow::{Context, Result};
use async_trait::async_trait;
use futures::{
    future::{BoxFuture, Shared},
    FutureExt,
};
use reqwest::header::{HeaderName, HeaderValue};
use rmcp::{
    model::{CallToolRequestParams, ClientConfig, ProtocolVersion},
    service::{Peer, RunningService},
    transport::{
        child_process::TokioChildProcess,
        streamable_http_client::StreamableHttpClientTransportConfig, StreamableHttpClientTransport,
    },
    RoleClient, ServiceExt,
};
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    process::Stdio,
    sync::{Arc, Mutex as StdMutex, MutexGuard},
    time::{Duration, Instant},
};
use tokio::{
    process::Command,
    sync::{watch, Mutex},
};

type McpClient = RunningService<RoleClient, ClientConfig>;

/// Longest connection error kept for progress output and events.
const MAX_FAILURE_CHARS: usize = 300;

/// `text` with every URL's credentials, query and fragment removed, since a
/// configured URL may carry an API key there (`?apiKey=${VAR}`). A URL runs to
/// the next whitespace, and each one is shown as [`redact_url`] shows it.
/// Text without URLs is returned unchanged.
pub(crate) fn redact_urls(text: &str) -> std::borrow::Cow<'_, str> {
    static URL: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"[a-zA-Z][a-zA-Z0-9+.-]*://\S*").unwrap());
    URL.replace_all(text, |captures: &regex::Captures| redact_url(&captures[0]))
}

/// `url` without its userinfo, query and fragment, for showing a URL. Only an
/// absolute HTTP or HTTPS URL with a host is shown: anything else, and any
/// value that does not parse, becomes a placeholder, since it may still carry
/// a key.
pub(crate) fn redact_url(url: &str) -> String {
    const INVALID: &str = "(invalid URL)";
    let Ok(mut parsed) = reqwest::Url::parse(url) else {
        return INVALID.to_string();
    };
    let is_http = matches!(parsed.scheme(), "http" | "https") && parsed.host().is_some();
    if !is_http || parsed.set_username("").is_err() || parsed.set_password(None).is_err() {
        return INVALID.to_string();
    }
    parsed.set_query(None);
    parsed.set_fragment(None);
    parsed.to_string()
}

/// A connection error made safe to show: URLs lose their credentials and
/// query (where API keys are often passed), and long text is cut, since the
/// error may carry text the server sent.
fn redact_error(error: &str) -> String {
    // Credentials a library may print in other forms, such as headers.
    static SECRET: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)\b((?:[a-z0-9]+[_-])*(?:bearer|basic|authorization|token|api[_-]?key|secret|password))(\s*[:=]\s*|\s+)(?:(?:bearer|basic)\s+)?[^\s,;)\]}]+").unwrap()
    });
    let redacted = redact_urls(error);
    let redacted = SECRET.replace_all(&redacted, "$1$2[redacted]");
    cut(&redacted, MAX_FAILURE_CHARS)
}

/// The client ano connects as, with the protocol version pinned to the
/// newest one that still has the `initialize` handshake. rmcp 3.5 made
/// `2026-07-28`, which has none, the default; a server that answers it with
/// an older version (such as GitHub's MCP server) then gets its connection
/// closed at the `initialized` notification.
fn client_config() -> ClientConfig {
    ClientConfig::default().with_protocol_version(ProtocolVersion::V_2025_11_25)
}

const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a server that could not tell its tools is left alone.
const ASK_AGAIN_AFTER: Duration = Duration::from_secs(60);

/// Shared connections to the directly connected MCP servers in a config.
///
/// A server is connected when one of its tools is first called, or at the
/// start of a run when its tools are not known yet. When that fails, the runs
/// that follow do not wait for the server again: it is asked once in a while
/// beside them, until it tells its tools. A connection whose
/// transport has closed (for example, a crashed stdio process) is replaced
/// at the next call. Servers with `reuse_connection = false` get a
/// connection of its own for every run that calls them instead.
pub struct McpPool {
    configs: Vec<McpServerConfig>,
    /// One slot per entry in `configs`.
    slots: Vec<Arc<Mutex<Slot>>>,
    /// One per entry in `configs`, also for servers whose connections are
    /// not shared.
    offers: Vec<Arc<StdMutex<Offer>>>,
    oauth: OAuthStore,
    tool_store: McpToolStore,
    shutdown_signal: watch::Sender<bool>,
}

/// What is known of the tools of one server, beside what is saved.
#[derive(Default)]
struct Offer {
    /// Whether the server told its tools since ano started.
    asked: bool,
    /// The tools it offers, when they could not be saved.
    unsaved: Option<Vec<McpTool>>,
    /// The question under way. Runs that start together wait for the same
    /// one, and it goes on when they are stopped.
    asking: Option<Attempt>,
    /// Why the last question failed.
    failure: Option<Failure>,
}

#[derive(Clone)]
struct Failure {
    error: String,
    ask_again_at: Instant,
}

/// The connection to one server.
#[derive(Default)]
struct Slot {
    client: Option<Arc<McpClient>>,
    /// The connection being made, or how the last one went. It is made in a
    /// task of its own: calls that wait for it together share its failure,
    /// and one that gives up waiting leaves it to the next.
    attempt: Option<Attempt>,
    /// Whether the tools were asked for over `client`.
    listing: Listing,
}

type Attempt = Shared<BoxFuture<'static, std::result::Result<(), String>>>;

/// Do `work` in a task of its own, for everyone who waits for the result.
fn attempt(work: impl Future<Output = Result<()>> + Send + 'static) -> Attempt {
    tokio::spawn(work)
        .map(|done| match done {
            Ok(result) => result.map_err(|error| format!("{error:#}")),
            Err(error) => Err(error.to_string()),
        })
        .boxed()
        .shared()
}

#[derive(Default, PartialEq)]
enum Listing {
    #[default]
    Needed,
    UnderWay,
    Done,
}

impl McpPool {
    /// The servers among `configs` that are enabled: the others are left out
    /// here, so that no run connects to them or offers their tools.
    pub fn new(mut configs: Vec<McpServerConfig>) -> Self {
        configs.retain(|config| config.enabled);
        let slots = configs.iter().map(|_| Default::default()).collect();
        let offers = configs.iter().map(|_| Default::default()).collect();
        let (shutdown_signal, _) = watch::channel(false);
        Self {
            configs,
            slots,
            offers,
            oauth: OAuthStore::default_location(),
            tool_store: McpToolStore::default_location(),
            shutdown_signal,
        }
    }

    /// Use `store` for the credentials of servers with `oauth = true`.
    pub fn with_oauth_store(mut self, store: OAuthStore) -> Self {
        self.oauth = store;
        self
    }

    /// Keep what the servers offer in `store`.
    pub fn with_tool_store(mut self, store: McpToolStore) -> Self {
        self.tool_store = store;
        self
    }

    pub fn configs(&self) -> &[McpServerConfig] {
        &self.configs
    }

    /// Labels of servers that currently hold a live shared connection.
    pub async fn connected_servers(&self) -> Vec<String> {
        let mut labels = Vec::new();
        for (config, slot) in self.configs.iter().zip(&self.slots) {
            if slot.lock().await.client.as_deref().is_some_and(is_healthy) {
                labels.push(config.label.clone());
            }
        }
        labels
    }

    /// Close every shared connection and stop stdio server processes.
    /// Connections still used by a running task and pending connection attempts
    /// are cancelled. This pool cannot be used again after shutdown.
    pub async fn shutdown(&self) {
        // Wake connection attempts before locking their slots; otherwise an
        // unresponsive server could prevent shutdown from acquiring the lock.
        self.shutdown_signal.send_replace(true);
        for slot in &self.slots {
            let client = match tokio::time::timeout(CLOSE_TIMEOUT, slot.lock()).await {
                Ok(mut slot) => slot.client.take(),
                // A caller can retain a suspended connection future without
                // polling it. It will observe cancellation when polled again;
                // shutdown must not wait indefinitely for that caller.
                Err(_) => continue,
            };
            if let Some(client) = client {
                match Arc::try_unwrap(client) {
                    Ok(mut client) => {
                        client.close_with_timeout(CLOSE_TIMEOUT).await.ok();
                    }
                    Err(shared) => shared.cancellation_token().cancel(),
                }
            }
        }
    }

    /// The direct servers a run with `policy` may use. Only those whose tools
    /// are not known are connected, and none disabled for the policy.
    async fn connect_for(&self, policy: &UserPolicy) -> Result<Vec<Arc<LazyMcpServer>>> {
        if *self.shutdown_signal.borrow() {
            anyhow::bail!("MCP pool is shutting down");
        }
        let wanted = self
            .configs
            .iter()
            .enumerate()
            .filter(|(_, config)| {
                config.transport() != McpTransport::Responses
                    && !policy.is_mcp_server_disabled(&config.label)
            })
            .map(|(index, _)| self.server(index));
        futures::future::try_join_all(wanted).await
    }

    /// Like `connect_for`, but servers that cannot be used are reported by
    /// label instead of failing the rest. Responses-managed servers whose
    /// settings cannot be resolved are reported the same way.
    async fn connect_available_for(
        &self,
        policy: &UserPolicy,
    ) -> Result<(Vec<Arc<LazyMcpServer>>, Vec<McpServerFailure>)> {
        if *self.shutdown_signal.borrow() {
            anyhow::bail!("MCP pool is shutting down");
        }
        let wanted: Vec<usize> = self
            .configs
            .iter()
            .enumerate()
            .filter(|(_, config)| {
                config.transport() != McpTransport::Responses
                    && !policy.is_mcp_server_disabled(&config.label)
            })
            .map(|(index, _)| index)
            .collect();
        let results =
            futures::future::join_all(wanted.iter().map(|&index| self.server(index))).await;
        if *self.shutdown_signal.borrow() {
            anyhow::bail!("MCP pool is shutting down");
        }
        let mut servers = Vec::new();
        let mut failures = Vec::new();
        for (index, result) in wanted.into_iter().zip(results) {
            match result {
                Ok(server) => servers.push(server),
                Err(error) => failures.push(McpServerFailure {
                    label: self.configs[index].label.clone(),
                    error: redact_error(&format!("{error:#}")),
                    report: self.configs[index].given.by_editor
                        || check_ready(&self.configs[index], &self.oauth).is_err(),
                }),
            }
        }
        for config in self.configs.iter().filter(|config| {
            config.transport() == McpTransport::Responses
                && !policy.is_mcp_server_disabled(&config.label)
        }) {
            if let Err(error) = check_ready(config, &self.oauth) {
                failures.push(McpServerFailure {
                    label: config.label.clone(),
                    error: redact_error(&format!("{error:#}")),
                    report: true,
                });
            }
        }
        Ok((servers, failures))
    }

    async fn server(&self, index: usize) -> Result<Arc<LazyMcpServer>> {
        let config = &self.configs[index];
        let connector = Connector {
            config: config.clone(),
            oauth: self.oauth.clone(),
            tool_store: self.tool_store.clone(),
            shutdown: self.shutdown_signal.subscribe(),
            offer: Arc::clone(&self.offers[index]),
            slot: if config.reuse_connection {
                Arc::clone(&self.slots[index])
            } else {
                Default::default()
            },
        };
        let offered = connector.until_shutdown(connector.offered_tools()).await?;
        let tools = direct_tools(index, config, &offered);
        Ok(Arc::new(LazyMcpServer { connector, tools }))
    }
}

fn is_healthy(client: &McpClient) -> bool {
    !client.is_closed() && !client.peer().is_transport_closed()
}

/// A direct server as one run uses it: its tools are known from the start,
/// and it is connected when the first of them is called.
pub(crate) struct LazyMcpServer {
    connector: Connector,
    /// Tools permitted by the server config. User policy is applied per run.
    tools: Vec<DirectMcpTool>,
}

/// What it takes to reach a direct server.
#[derive(Clone)]
struct Connector {
    config: McpServerConfig,
    oauth: OAuthStore,
    tool_store: McpToolStore,
    shutdown: watch::Receiver<bool>,
    /// The pool's.
    offer: Arc<StdMutex<Offer>>,
    /// The pool's, or the run's own with `reuse_connection = false`.
    slot: Arc<Mutex<Slot>>,
}

impl Connector {
    /// `work`, given up once the pool shuts down.
    async fn until_shutdown<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        let mut shutdown = self.shutdown.clone();
        let stopped = async {
            // A pool that is gone was not shut down.
            if shutdown.wait_for(|stopped| *stopped).await.is_err() {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            biased;
            _ = stopped => anyhow::bail!("MCP pool is shutting down"),
            result = work => result,
        }
    }

    fn offer(&self) -> MutexGuard<'_, Offer> {
        self.offer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The tools the server told last, and whether it told them since ano
    /// started.
    fn known_tools(&self) -> (Option<Vec<McpTool>>, bool) {
        let (unsaved, asked) = {
            let offer = self.offer();
            (offer.unsaved.clone(), offer.asked)
        };
        (
            unsaved.or_else(|| self.tool_store.load(&self.config)),
            asked,
        )
    }

    /// Every tool the server offers: as it said last, or asked now when that
    /// is not known.
    async fn offered_tools(&self) -> Result<Vec<McpTool>> {
        check_ready(&self.config, &self.oauth)?;
        let (known, asked) = self.known_tools();
        // Without a tool to call the server would never be asked again, and
        // one the config names may have been added since.
        let complete = known.as_ref().is_some_and(|tools| {
            let mut named = self.config.allowed_tools.iter().flatten();
            !tools.is_empty() && named.all(|name| tools.iter().any(|tool| tool.name == *name))
        });
        if let Some(tools) = known.filter(|_| complete || asked) {
            return Ok(tools);
        }
        let error = match self.ask() {
            Ok(asking) => asking.await.err(),
            Err(error) => Some(error),
        };
        match (self.known_tools().0, error) {
            (Some(tools), None) => Ok(tools),
            // Calling one of them tells why, if the server is still away.
            (Some(tools), Some(_))
                if tools
                    .iter()
                    .any(|tool| self.config.is_tool_enabled(&tool.name)) =>
            {
                Ok(tools)
            }
            (_, Some(error)) => Err(anyhow::anyhow!(error)),
            (None, None) => anyhow::bail!("the saved tools of the server were lost"),
        }
    }

    /// Ask the server for its tools: the question to wait for, or why the
    /// last one failed. The server is then asked again without anyone
    /// waiting, unless that was only just.
    fn ask(&self) -> std::result::Result<Attempt, String> {
        let mut offer = self.offer();
        let failure = offer.failure.clone();
        let asking = match (offer.asking.clone(), &failure) {
            (Some(asking), _) => asking,
            (None, Some(failure)) if Instant::now() < failure.ask_again_at => {
                return Err(failure.error.clone());
            }
            (None, _) => {
                let connector = self.clone();
                let asking = attempt(async move {
                    let asked = connector.until_shutdown(connector.fetch()).await;
                    let mut offer = connector.offer();
                    offer.asking = None;
                    if let Err(error) = &asked {
                        offer.failure = Some(Failure {
                            error: format!("{error:#}"),
                            ask_again_at: Instant::now() + ASK_AGAIN_AFTER,
                        });
                    }
                    asked
                });
                offer.asking.insert(asking).clone()
            }
        };
        match failure {
            Some(failure) => Err(failure.error),
            None => Ok(asking),
        }
    }

    /// Connect to the server for its tools, and keep them.
    async fn fetch(&self) -> Result<()> {
        let client = self.client().await?;
        let fetching = fetch_tools(client.peer(), &self.config);
        let tools = within(CONNECTION_TIMEOUT, &self.config, fetching).await?;
        self.keep_tools(&client, tools).await;
        Ok(())
    }

    /// Keep `tools`, which the server offers over `client`, for the runs
    /// that follow.
    async fn keep_tools(&self, client: &Arc<McpClient>, tools: Vec<McpTool>) {
        let saved = save_tools(&self.tool_store, &self.config, &tools);
        {
            let mut offer = self.offer();
            offer.asked = true;
            offer.unsaved = (!saved).then_some(tools);
            offer.failure = None;
        }
        let mut slot = self.slot.lock().await;
        if slot
            .client
            .as_ref()
            .is_some_and(|own| Arc::ptr_eq(own, client))
        {
            slot.listing = Listing::Done;
        }
    }

    /// The live connection, made now when there is none.
    async fn client(&self) -> Result<Arc<McpClient>> {
        let attempt = {
            let mut slot = self.slot.lock().await;
            if let Some(client) = &slot.client {
                if is_healthy(client) {
                    return Ok(Arc::clone(client));
                }
                // A new connection would not have the state this one is kept
                // for.
                if !self.config.reuse_connection {
                    anyhow::bail!("its connection was lost; a new one is made for the next task");
                }
            }
            match &slot.attempt {
                Some(attempt) if attempt.peek().is_none() => attempt.clone(),
                _ => {
                    let connector = self.clone();
                    let connecting =
                        attempt(async move { connector.until_shutdown(connector.connect()).await });
                    slot.attempt.insert(connecting).clone()
                }
            }
        };
        attempt.await.map_err(|error| anyhow::anyhow!(error))?;
        let slot = self.slot.lock().await;
        slot.client
            .clone()
            .context("the connection was closed as it was made")
    }

    async fn connect(&self) -> Result<()> {
        let opening = open_service(&self.config, &self.oauth);
        let client = within(CONNECTION_TIMEOUT, &self.config, opening).await?;
        let mut slot = self.slot.lock().await;
        // The pool closes what is in the slot after it says that it stops.
        if *self.shutdown.borrow() {
            anyhow::bail!("MCP pool is shutting down");
        }
        slot.client = Some(Arc::new(client));
        slot.listing = Listing::Needed;
        Ok(())
    }

    /// Have the next runs offer what the server offers now, without making
    /// the call that uses `client` wait for it. Once for a connection, or
    /// again at the next call when it failed.
    async fn refresh_tools(&self, client: &Arc<McpClient>) {
        {
            let mut slot = self.slot.lock().await;
            if slot.listing != Listing::Needed {
                return;
            }
            slot.listing = Listing::UnderWay;
        }
        let connector = self.clone();
        // Not the connection itself, which closes with the run or the pool.
        let peer = client.peer().clone();
        let client = Arc::downgrade(client);
        tokio::spawn(async move {
            let config = &connector.config;
            let fetched = within(CONNECTION_TIMEOUT, config, fetch_tools(&peer, config)).await;
            // Closed meanwhile: the next connection asks again.
            let Some(client) = client.upgrade() else {
                return;
            };
            match fetched {
                Ok(tools) => connector.keep_tools(&client, tools).await,
                Err(error) => {
                    eprintln!(
                        "warning: the tools of MCP server '{}' may be out of date: {}",
                        config.label,
                        redact_error(&format!("{error:#}"))
                    );
                    let mut slot = connector.slot.lock().await;
                    if slot.listing == Listing::UnderWay {
                        slot.listing = Listing::Needed;
                    }
                }
            }
        });
    }
}

/// `work` on the server `config`, given up after `timeout`.
async fn within<T>(
    timeout: Duration,
    config: &McpServerConfig,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::time::timeout(timeout, work).await.with_context(|| {
        format!(
            "connecting to MCP server '{}' timed out after {} seconds",
            config.label,
            timeout.as_secs_f64()
        )
    })?
}

/// Every tool the server behind `peer` offers.
async fn fetch_tools(peer: &Peer<RoleClient>, config: &McpServerConfig) -> Result<Vec<McpTool>> {
    let listed = peer
        .list_all_tools()
        .await
        .with_context(|| format!("failed to list tools from MCP server '{}'", config.label))?;
    Ok(listed
        .into_iter()
        .map(|tool| {
            let mut input_schema = tool.schema_as_json_value();
            if !input_schema.is_object() {
                input_schema = json!({
                    "type": "object",
                    "properties": {},
                });
            }
            McpTool {
                name: tool.name.to_string(),
                description: tool.description.map(|description| description.to_string()),
                input_schema,
            }
        })
        .collect())
}

/// Whether `tools` could be saved. Without them ano only connects earlier,
/// so a failure is no more than a warning.
fn save_tools(store: &McpToolStore, config: &McpServerConfig, tools: &[McpTool]) -> bool {
    match store.save(config, tools) {
        Ok(saved) => saved,
        Err(error) => {
            eprintln!(
                "warning: failed to save the tools of MCP server '{}': {error:#}",
                config.label
            );
            false
        }
    }
}

/// The tools among `offered` that `config` permits, as runs offer them.
fn direct_tools(
    server_index: usize,
    config: &McpServerConfig,
    offered: &[McpTool],
) -> Vec<DirectMcpTool> {
    let mut function_names = HashSet::new();
    offered
        .iter()
        .enumerate()
        .filter(|(_, tool)| config.is_tool_enabled(&tool.name))
        .map(|(tool_index, tool)| DirectMcpTool {
            function_name: function_name(
                &config.label,
                &tool.name,
                server_index,
                tool_index,
                &mut function_names,
            ),
            name: tool.name.clone(),
            description: tool
                .description
                .clone()
                .unwrap_or_else(|| "No description provided by the MCP server.".into()),
            input_schema: tool.input_schema.clone(),
        })
        .collect()
}

/// The value of the environment variable `name`, which `config` refers to.
fn variable(config: &McpServerConfig, name: &str) -> Result<String> {
    std::env::var(name).with_context(|| {
        format!(
            "MCP server '{}' requires environment variable '{name}'",
            config.label
        )
    })
}

/// Check what can be told without connecting, so that a run does not offer
/// tools it could never call: that the settings are complete, that the
/// variables they refer to are set, and that the user has logged in.
fn check_ready(config: &McpServerConfig, oauth: &OAuthStore) -> Result<()> {
    config.validate()?;
    config.ensure_usable()?;
    if config.transport() == McpTransport::Stdio && !CAN_START_PROCESSES {
        anyhow::bail!(
            "MCP server '{}' cannot be started on this device; use one with transport = \"streamable_http\"",
            config.label
        );
    }
    for name in config
        .authorization_env
        .iter()
        .chain(config.env_vars.values())
    {
        variable(config, name)?;
    }
    if config.oauth {
        oauth.ensure_logged_in(config)?;
    }
    Ok(())
}

/// The headers the editor gave for `config`, checked as HTTP headers.
fn given_headers(config: &McpServerConfig) -> Result<HashMap<HeaderName, HeaderValue>> {
    config
        .given
        .headers
        .iter()
        .map(|(name, value)| {
            let invalid = || {
                format!(
                    "MCP server '{}' has an invalid header '{name}'",
                    config.label
                )
            };
            Ok((
                HeaderName::try_from(name.as_str()).with_context(invalid)?,
                HeaderValue::try_from(value.as_str()).with_context(invalid)?,
            ))
        })
        .collect()
}

/// Start and initialize an MCP session with a directly connected server.
async fn open_service(config: &McpServerConfig, oauth: &OAuthStore) -> Result<McpClient> {
    check_ready(config, oauth)?;
    let service = match config.transport() {
        McpTransport::Responses => {
            anyhow::bail!(
                "MCP server '{}' is managed by the Responses API",
                config.label
            )
        }
        McpTransport::Stdio => {
            let command_name = config.command.as_deref().unwrap_or_default();
            let mut command = Command::new(command_name);
            command
                .args(&config.args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped());
            if let Some(cwd) = &config.cwd {
                command.current_dir(cwd);
            }
            for (child_name, source_name) in &config.env_vars {
                let value = variable(config, source_name)?;
                command.env(child_name, value);
            }
            command.envs(config.given.env.iter().map(|(name, value)| (name, value)));
            let transport = TokioChildProcess::new(command)
                .with_context(|| format!("failed to start stdio MCP server '{}'", config.label))?;
            client_config()
                .serve(transport)
                .await
                .with_context(|| format!("failed to initialize MCP server '{}'", config.label))?
        }
        McpTransport::StreamableHttp => {
            let url = config.url.as_deref().unwrap_or_default();
            let mut transport_config =
                StreamableHttpClientTransportConfig::with_uri(url.to_string());
            if let Some(authorization_env) = &config.authorization_env {
                let token = variable(config, authorization_env)?;
                transport_config = transport_config.auth_header(token);
            }
            if !config.given.headers.is_empty() {
                transport_config = transport_config.custom_headers(given_headers(config)?);
            }
            let initialized = if config.oauth {
                let client = oauth.authorized_client(config).await?;
                client_config()
                    .serve(StreamableHttpClientTransport::with_client(
                        client,
                        transport_config,
                    ))
                    .await
            } else {
                client_config()
                    .serve(StreamableHttpClientTransport::from_config(transport_config))
                    .await
            };
            initialized.with_context(|| {
                    let label = &config.label;
                    if config.oauth {
                        format!("failed to initialize MCP server '{label}' (if its authorization expired, run `ano mcp login {label}` or log in from the settings page)")
                    } else {
                        format!("failed to initialize MCP server '{label}'")
                    }
                })?
        }
    };
    Ok(service)
}

/// Connect to `config` once and list every tool the server offers, including
/// tools that `allowed_tools` or `disabled_tools` turn off. A Responses-managed
/// server with a `url` is reached over Streamable HTTP, as the provider would.
/// The list is kept in `store` for the runs that follow.
pub async fn list_server_tools(
    config: &McpServerConfig,
    oauth: &OAuthStore,
    store: &McpToolStore,
) -> Result<Vec<McpToolCatalog>> {
    let mut config = config.clone();
    if config.transport() == McpTransport::Responses {
        if config.url.is_none() {
            anyhow::bail!(
                "MCP server '{}' is reached through a tunnel that only the Responses API can use",
                config.label
            );
        }
        config.transport = Some(McpTransport::StreamableHttp);
    }
    let tools = within(CONNECTION_TIMEOUT, &config, async {
        let mut service = open_service(&config, oauth).await?;
        let tools = fetch_tools(service.peer(), &config).await;
        service.close_with_timeout(CLOSE_TIMEOUT).await.ok();
        tools
    })
    .await?;
    save_tools(store, &config, &tools);
    Ok(catalog(&tools))
}

/// The tools `config` offered when ano last connected to it, if it has.
pub fn saved_server_tools(
    config: &McpServerConfig,
    store: &McpToolStore,
) -> Option<Vec<McpToolCatalog>> {
    store.load(config).map(|tools| catalog(&tools))
}

fn catalog(tools: &[McpTool]) -> Vec<McpToolCatalog> {
    tools
        .iter()
        .map(|tool| McpToolCatalog {
            name: tool.name.clone(),
            description: tool.description.clone(),
        })
        .collect()
}

/// The function name the model calls a tool by: `mcp__<label>__<tool>`, so
/// that the model can tell tools apart by name. Characters that function
/// names cannot contain become `_`. A name that is too long or already taken
/// falls back to one made of the server and tool positions.
fn function_name(
    label: &str,
    tool_name: &str,
    server_index: usize,
    tool_index: usize,
    used: &mut HashSet<String>,
) -> String {
    let tool_name: String = tool_name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
                character
            } else {
                '_'
            }
        })
        .collect();
    let readable = format!("{DIRECT_MCP_PREFIX}{label}__{tool_name}");
    let name = if readable.len() <= 64 && !used.contains(&readable) {
        readable
    } else {
        format!("{DIRECT_MCP_PREFIX}server_{server_index}__tool_{tool_index}")
    };
    used.insert(name.clone());
    name
}

#[async_trait]
impl DirectMcpServer for LazyMcpServer {
    fn config(&self) -> &McpServerConfig {
        &self.connector.config
    }

    fn tools(&self) -> &[DirectMcpTool] {
        &self.tools
    }

    async fn call_tool(&self, tool_name: &str, arguments: Map<String, Value>) -> Result<Value> {
        // The model reads why it failed, which may name a URL with a key.
        let connector = &self.connector;
        let client = connector
            .until_shutdown(connector.client())
            .await
            .map_err(|error| anyhow::anyhow!("{}", redact_error(&format!("{error:#}"))))
            .context("cannot connect to the server")?;
        connector.refresh_tools(&client).await;
        let result = client
            .call_tool(CallToolRequestParams::new(tool_name.to_string()).with_arguments(arguments))
            .await?;
        serde_json::to_value(result).context("failed to serialize MCP tool result")
    }
}

#[async_trait]
impl McpGateway for McpPool {
    fn configs(&self) -> &[McpServerConfig] {
        &self.configs
    }

    async fn connect(&self, policy: &UserPolicy) -> Result<Vec<Arc<dyn DirectMcpServer>>> {
        Ok(self
            .connect_for(policy)
            .await?
            .into_iter()
            .map(|server| server as Arc<dyn DirectMcpServer>)
            .collect())
    }

    async fn connect_available(
        &self,
        policy: &UserPolicy,
    ) -> Result<(Vec<Arc<dyn DirectMcpServer>>, Vec<McpServerFailure>)> {
        let (servers, failures) = self.connect_available_for(policy).await?;
        Ok((
            servers
                .into_iter()
                .map(|server| server as Arc<dyn DirectMcpServer>)
                .collect(),
            failures,
        ))
    }

    async fn shutdown(&self) {
        McpPool::shutdown(self).await
    }
}

#[cfg(test)]
mod tests {
    use super::{function_name, list_server_tools, open_service, within, LazyMcpServer, McpPool};
    use crate::{
        application::ports::DirectMcpServer,
        domain::{
            mcp::{McpApprovalMode, McpServerConfig, McpTransport},
            policy::UserPolicy,
        },
        infrastructure::{
            mcp_oauth::OAuthStore,
            mcp_tools::{McpTool, McpToolStore},
        },
    };
    use std::{
        collections::HashSet,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        },
        time::{Duration, Instant},
    };
    use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};

    fn stdio_server(label: &str) -> McpServerConfig {
        McpServerConfig {
            label: label.into(),
            enabled: true,
            transport: Some(McpTransport::Stdio),
            url: None,
            tunnel_id: None,
            command: Some("ano-test-command-that-does-not-exist".into()),
            args: vec![],
            cwd: None,
            env_vars: Default::default(),
            description: None,
            authorization_env: None,
            oauth: false,
            oauth_scopes: None,
            allowed_tools: None,
            disabled_tools: vec![],
            tool_catalog: None,
            require_approval: McpApprovalMode::Always,
            reuse_connection: true,
            unavailable: None,
            given: Default::default(),
        }
    }

    #[test]
    fn function_names_are_readable_and_unique() {
        let mut used = HashSet::new();
        let mut name = |tool: &str, index| function_name("annict", tool, 2, index, &mut used);
        assert_eq!(
            name("annict_update_status", 0),
            "mcp__annict__annict_update_status"
        );
        assert_eq!(name("search.works", 1), "mcp__annict__search_works");
        assert_eq!(name("search_works", 2), "mcp__server_2__tool_2");
        assert_eq!(name(&"x".repeat(60), 3), "mcp__server_2__tool_3");
    }

    #[tokio::test]
    async fn does_not_connect_servers_disabled_for_the_policy() {
        let pool = McpPool::new(vec![stdio_server("files")]);
        let policy = UserPolicy::new(vec!["mcp:files".into()], None);

        let servers = pool.connect_for(&policy).await.unwrap();
        assert!(servers.is_empty());
        assert!(pool.connected_servers().await.is_empty());
    }

    #[tokio::test]
    async fn failed_connection_is_not_cached() {
        let pool = McpPool::new(vec![stdio_server("files")]);

        assert!(pool.connect_for(&UserPolicy::default()).await.is_err());
        assert!(pool.slots[0].lock().await.client.is_none());
    }

    #[tokio::test]
    async fn servers_that_fail_to_connect_are_reported_not_fatal() {
        let pool = McpPool::new(vec![stdio_server("files"), stdio_server("disabled")]);
        let policy = UserPolicy::new(vec!["mcp:disabled:*".into()], None);

        let (servers, failures) = pool.connect_available_for(&policy).await.unwrap();
        assert!(servers.is_empty());
        assert_eq!(failures.len(), 1, "disabled servers are not connected");
        assert_eq!(failures[0].label, "files");
        assert!(failures[0].error.contains("files"), "{}", failures[0].error);
        assert!(pool.slots[0].lock().await.client.is_none());

        pool.shutdown().await;
        assert!(pool.connect_available_for(&policy).await.is_err());
    }

    #[tokio::test]
    async fn servers_turned_off_are_neither_connected_nor_reported() {
        let mut direct = stdio_server("files");
        direct.enabled = false;
        let mut responses = stdio_server("github");
        responses.enabled = false;
        responses.transport = Some(McpTransport::Responses);
        responses.unavailable = Some("invalid url".into());
        let pool = McpPool::new(vec![direct, responses, stdio_server("docs")]);

        let labels: Vec<_> = pool.configs().iter().map(|config| &config.label).collect();
        assert_eq!(labels, ["docs"]);
        let (servers, failures) = pool
            .connect_available_for(&UserPolicy::default())
            .await
            .unwrap();
        assert!(servers.is_empty());
        let failed: Vec<_> = failures.iter().map(|failure| &failure.label).collect();
        assert_eq!(failed, ["docs"]);
    }

    #[tokio::test]
    async fn servers_with_unresolved_settings_are_reported_without_connecting() {
        let mut direct = stdio_server("files");
        direct.unavailable = Some("invalid url: environment variable 'X' is not set".into());
        let mut responses = stdio_server("github");
        responses.transport = Some(McpTransport::Responses);
        responses.command = None;
        responses.url = Some("https://example.test/mcp".into());
        responses.authorization_env = Some("ANO_TEST_UNSET_RESPONSES_TOKEN".into());
        std::env::remove_var("ANO_TEST_UNSET_RESPONSES_TOKEN");
        let mut usable = responses.clone();
        usable.label = "docs".into();
        usable.authorization_env = None;
        let pool = McpPool::new(vec![direct, responses, usable]);

        let (servers, failures) = pool
            .connect_available_for(&UserPolicy::default())
            .await
            .unwrap();
        assert!(servers.is_empty());
        let labels: Vec<&str> = failures
            .iter()
            .map(|failure| failure.label.as_str())
            .collect();
        assert_eq!(labels, ["files", "github"]);
        assert!(
            failures[0].error.contains("is unavailable"),
            "{}",
            failures[0].error
        );
        assert!(
            failures[1].error.contains("ANO_TEST_UNSET_RESPONSES_TOKEN"),
            "{}",
            failures[1].error
        );
    }

    #[tokio::test]
    async fn clients_ask_for_a_protocol_version_with_a_handshake() {
        use axum::{extract::State, http::StatusCode, response::IntoResponse, routing::post};
        use serde_json::{json, Value};

        // Answers like a server that supports 2025-11-25 at most.
        async fn handle(
            State(seen): State<Arc<std::sync::Mutex<Vec<Value>>>>,
            axum::Json(body): axum::Json<Value>,
        ) -> axum::response::Response {
            seen.lock().unwrap().push(body.clone());
            let result = match body["method"].as_str() {
                Some("initialize") => json!({
                    "protocolVersion": "2025-11-25",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "mock", "version": "1"}
                }),
                Some("tools/list") => json!({"tools": []}),
                _ => return StatusCode::ACCEPTED.into_response(),
            };
            axum::Json(json!({"jsonrpc": "2.0", "id": body["id"], "result": result}))
                .into_response()
        }
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let app = axum::Router::new()
            .route("/mcp", post(handle))
            .with_state(Arc::clone(&seen));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut config = stdio_server("mock");
        config.transport = Some(McpTransport::StreamableHttp);
        config.command = None;
        config.url = Some(format!("http://{}/mcp", listener.local_addr().unwrap()));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let saved = tempfile::tempdir().unwrap();
        let pool = McpPool::new(vec![config]).with_tool_store(McpToolStore::new(saved.path()));
        let servers = pool.connect_for(&UserPolicy::default()).await.unwrap();
        assert_eq!(servers.len(), 1);
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen[0]["method"], "initialize");
        assert_eq!(seen[0]["params"]["protocolVersion"], "2025-11-25");
        assert!(seen
            .iter()
            .any(|message| message["method"] == "notifications/initialized"));
        pool.shutdown().await;
        server.abort();
    }

    /// An MCP server that offers the tools in `offered` and answers a call
    /// with the tool's name, and the methods it was asked for.
    struct CountingServer {
        url: String,
        offered: Arc<std::sync::Mutex<Vec<&'static str>>>,
        seen: Arc<std::sync::Mutex<Vec<String>>>,
        /// Whether it refuses every request.
        refuses: Arc<AtomicBool>,
        task: JoinHandle<()>,
    }

    impl CountingServer {
        async fn start(offered: &[&'static str]) -> Self {
            use axum::{http::StatusCode, response::IntoResponse, routing::post, Json};
            use serde_json::{json, Value};
            let offered = Arc::new(std::sync::Mutex::new(offered.to_vec()));
            let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
            let refuses = Arc::new(AtomicBool::new(false));
            let handle = {
                let (offered, seen) = (Arc::clone(&offered), Arc::clone(&seen));
                let refuses = Arc::clone(&refuses);
                move |Json(body): Json<Value>| async move {
                    let method = body["method"].as_str().unwrap_or_default().to_string();
                    seen.lock().unwrap().push(method.clone());
                    if refuses.load(Ordering::SeqCst) {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    let result = match method.as_str() {
                        "initialize" => json!({
                            "protocolVersion": "2025-11-25",
                            "capabilities": {"tools": {}},
                            "serverInfo": {"name": "mock", "version": "1"}
                        }),
                        "tools/list" => {
                            let offered = offered.lock().unwrap();
                            let tools: Vec<_> = offered
                                .iter()
                                .map(
                                    |name| json!({"name": name, "inputSchema": {"type": "object"}}),
                                )
                                .collect();
                            json!({"tools": tools})
                        }
                        "tools/call" => json!({
                            "content": [{"type": "text", "text": body["params"]["name"]}]
                        }),
                        _ => return StatusCode::ACCEPTED.into_response(),
                    };
                    Json(json!({"jsonrpc": "2.0", "id": body["id"], "result": result}))
                        .into_response()
                }
            };
            let app = axum::Router::new().route("/mcp", post(handle));
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/mcp?key=secret", listener.local_addr().unwrap());
            let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            Self {
                url,
                offered,
                seen,
                refuses,
                task,
            }
        }

        fn config(&self) -> McpServerConfig {
            let mut config = stdio_server("mock");
            config.transport = None;
            config.command = None;
            config.url = Some(self.url.clone());
            config
        }

        fn count(&self, method: &str) -> usize {
            let seen = self.seen.lock().unwrap();
            seen.iter().filter(|seen| *seen == method).count()
        }
    }

    fn names(server: &LazyMcpServer) -> Vec<&str> {
        server.tools.iter().map(|tool| tool.name.as_str()).collect()
    }

    #[tokio::test]
    async fn a_known_server_is_connected_only_when_a_tool_is_called() {
        let mock = CountingServer::start(&["read", "write"]).await;
        let saved = tempfile::tempdir().unwrap();
        let store = McpToolStore::new(saved.path());
        let policy = UserPolicy::default();
        let mut config = mock.config();
        // Its tools are not known yet, so the first run has to ask.
        let first = McpPool::new(vec![config.clone()]).with_tool_store(store.clone());
        assert_eq!(
            names(&first.connect_for(&policy).await.unwrap()[0]),
            ["read", "write"]
        );
        assert_eq!(mock.count("initialize"), 1);
        first.shutdown().await;

        // Later ones offer the same, less what is turned off since.
        config.disabled_tools = vec!["write".into()];
        let pool = McpPool::new(vec![config.clone()]).with_tool_store(store.clone());
        let servers = pool.connect_for(&policy).await.unwrap();
        assert_eq!(names(&servers[0]), ["read"]);
        assert!(pool.connected_servers().await.is_empty());
        assert_eq!(mock.count("initialize"), 1);

        // The first call connects, and those after it use that connection.
        *mock.offered.lock().unwrap() = vec!["read", "search"];
        for _ in 0..2 {
            let result = servers[0]
                .call_tool("read", Default::default())
                .await
                .unwrap();
            assert_eq!(result["content"][0]["text"], "read");
        }
        assert_eq!(pool.connected_servers().await, ["mock"]);
        assert_eq!(mock.count("initialize"), 2);

        // It also told what the server offers by now, for the next run.
        tokio::time::timeout(Duration::from_secs(5), async {
            while names(&pool.connect_for(&policy).await.unwrap()[0]) != ["read", "search"] {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(mock.count("initialize"), 2);
        pool.shutdown().await;
        assert!(servers[0]
            .call_tool("read", Default::default())
            .await
            .is_err());
        mock.task.abort();
    }

    #[tokio::test]
    async fn a_server_not_shared_is_connected_once_by_each_run_that_calls_it() {
        let mock = CountingServer::start(&["read"]).await;
        let saved = tempfile::tempdir().unwrap();
        let mut config = mock.config();
        config.reuse_connection = false;
        let pool = McpPool::new(vec![config]).with_tool_store(McpToolStore::new(saved.path()));
        // Asking for the tools made the connection of the first run.
        for (run, connected) in [(1, 1), (2, 2), (3, 3)] {
            let servers = pool.connect_for(&UserPolicy::default()).await.unwrap();
            for _ in 0..2 {
                servers[0]
                    .call_tool("read", Default::default())
                    .await
                    .unwrap();
            }
            assert_eq!(mock.count("initialize"), connected, "run {run}");
        }
        assert!(pool.connected_servers().await.is_empty());
        mock.task.abort();
    }

    #[tokio::test]
    async fn a_known_server_that_cannot_be_reached_fails_the_call_without_its_key() {
        let mock = CountingServer::start(&["read"]).await;
        let saved = tempfile::tempdir().unwrap();
        let store = McpToolStore::new(saved.path());
        let config = mock.config();
        list_server_tools(&config, &OAuthStore::default_location(), &store)
            .await
            .unwrap();
        mock.task.abort();
        mock.task.await.ok();

        let pool = McpPool::new(vec![config]).with_tool_store(store);
        let (servers, failures) = pool
            .connect_available_for(&UserPolicy::default())
            .await
            .unwrap();
        assert!(failures.is_empty(), "{failures:?}");
        let error = servers[0]
            .call_tool("read", Default::default())
            .await
            .unwrap_err();
        let error = format!("{error:#}");
        assert!(error.contains("cannot connect"), "{error}");
        assert!(!error.contains("secret"), "{error}");
        assert!(pool.slots[0].lock().await.client.is_none());
    }

    /// What was saved is not enough to never ask the server again.
    #[tokio::test]
    async fn a_known_server_is_asked_again_for_a_tool_the_config_names() {
        let mock = CountingServer::start(&["read"]).await;
        let saved = tempfile::tempdir().unwrap();
        let store = McpToolStore::new(saved.path());
        let oauth = OAuthStore::default_location();
        let policy = UserPolicy::default();
        let mut config = mock.config();
        list_server_tools(&config, &oauth, &store).await.unwrap();

        *mock.offered.lock().unwrap() = vec!["read", "search"];
        config.allowed_tools = Some(vec!["search".into(), "misspelled".into()]);
        let pool = McpPool::new(vec![config.clone()]).with_tool_store(store.clone());
        assert_eq!(
            names(&pool.connect_for(&policy).await.unwrap()[0]),
            ["search"]
        );
        // Once: the other name may be wrong.
        pool.connect_for(&policy).await.unwrap();
        assert_eq!(mock.count("initialize"), 2);
        assert_eq!(mock.count("tools/list"), 2);

        config.allowed_tools = None;
        store.save(&config, &[]).unwrap();
        let pool = McpPool::new(vec![config]).with_tool_store(store);
        let servers = pool.connect_for(&policy).await.unwrap();
        assert_eq!(names(&servers[0]), ["read", "search"]);
        mock.task.abort();
    }

    /// Each run would wait for it, although it only fails once more.
    #[tokio::test]
    async fn a_server_that_did_not_tell_its_tools_is_not_waited_for_by_every_run() {
        let mock = CountingServer::start(&["read"]).await;
        mock.refuses.store(true, Ordering::SeqCst);
        let saved = tempfile::tempdir().unwrap();
        let store = McpToolStore::new(saved.path());
        let policy = UserPolicy::default();
        let pool = McpPool::new(vec![mock.config()]).with_tool_store(store.clone());
        for run in 1..=3 {
            let (servers, failures) = pool.connect_available_for(&policy).await.unwrap();
            assert!(servers.is_empty());
            assert_eq!(failures.len(), 1, "run {run}");
            assert!(!failures[0].report, "run {run}");
            assert!(!failures[0].error.contains("secret"), "{failures:?}");
            assert_eq!(mock.count("initialize"), 1, "run {run}");
        }

        // The settings page does not have one that the editor gave.
        let mut given = mock.config();
        given.given.by_editor = true;
        let editor = McpPool::new(vec![given]).with_tool_store(store.clone());
        let (_, failures) = editor.connect_available_for(&policy).await.unwrap();
        assert!(failures[0].report);
        let asked = mock.count("initialize");

        // Updating the list in the settings page is enough to use it.
        mock.refuses.store(false, Ordering::SeqCst);
        list_server_tools(&mock.config(), &OAuthStore::default_location(), &store)
            .await
            .unwrap();
        let servers = pool.connect_for(&policy).await.unwrap();
        assert_eq!(names(&servers[0]), ["read"]);
        assert_eq!(mock.count("initialize"), asked + 1);
        mock.task.abort();
    }

    #[tokio::test]
    async fn a_server_that_failed_is_asked_again_beside_the_runs() {
        let mock = CountingServer::start(&["read"]).await;
        mock.refuses.store(true, Ordering::SeqCst);
        let saved = tempfile::tempdir().unwrap();
        let policy = UserPolicy::default();
        let pool =
            McpPool::new(vec![mock.config()]).with_tool_store(McpToolStore::new(saved.path()));
        assert!(pool.connect_for(&policy).await.is_err());

        // Whether it fails once more or not, the run that has it asked again
        // does not wait for the answer.
        for (asked, refuses) in [(2, true), (3, false)] {
            mock.refuses.store(refuses, Ordering::SeqCst);
            pool.offers[0]
                .lock()
                .unwrap()
                .failure
                .as_mut()
                .unwrap()
                .ask_again_at = Instant::now();
            assert!(pool.connect_for(&policy).await.is_err());
            tokio::time::timeout(Duration::from_secs(30), async {
                while pool.offers[0].lock().unwrap().asking.is_some() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(mock.count("initialize"), asked);
        }
        let servers = pool.connect_for(&policy).await.unwrap();
        assert_eq!(names(&servers[0]), ["read"]);
        assert_eq!(mock.count("initialize"), 3);
        mock.task.abort();
    }

    /// What was learned outlives the connection, which is the run's own.
    #[tokio::test]
    async fn a_server_not_shared_is_asked_for_its_tools_once() {
        let mock = CountingServer::start(&[]).await;
        let saved = tempfile::tempdir().unwrap();
        let mut config = mock.config();
        config.reuse_connection = false;
        let pool = McpPool::new(vec![config]).with_tool_store(McpToolStore::new(saved.path()));
        for _ in 0..3 {
            pool.connect_for(&UserPolicy::default()).await.unwrap();
        }
        assert_eq!(mock.count("initialize"), 1);
        mock.task.abort();
    }

    #[tokio::test]
    async fn without_a_place_to_save_them_tools_are_asked_for_once() {
        let mock = CountingServer::start(&["read"]).await;
        let mut config = mock.config();
        config.reuse_connection = false;
        let pool = McpPool::new(vec![config]).with_tool_store(McpToolStore::nowhere());
        for _ in 0..3 {
            let servers = pool.connect_for(&UserPolicy::default()).await.unwrap();
            assert_eq!(names(&servers[0]), ["read"]);
        }
        assert_eq!(mock.count("initialize"), 1);
        mock.task.abort();
    }

    /// Where nothing can be saved, a new connection still tells the runs
    /// that follow what the server offers.
    #[tokio::test]
    async fn tools_that_cannot_be_saved_are_kept_in_memory() {
        let mock = CountingServer::start(&["read"]).await;
        let saved = tempfile::NamedTempFile::new().unwrap();
        let policy = UserPolicy::default();
        let pool = McpPool::new(vec![mock.config()])
            .with_tool_store(McpToolStore::new(saved.path().join("tools")));
        let servers = pool.connect_for(&policy).await.unwrap();
        assert_eq!(names(&servers[0]), ["read"]);
        pool.connect_for(&policy).await.unwrap();
        assert_eq!(mock.count("tools/list"), 1);

        *mock.offered.lock().unwrap() = vec!["search"];
        pool.slots[0].lock().await.client = None;
        servers[0]
            .call_tool("read", Default::default())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while names(&pool.connect_for(&policy).await.unwrap()[0]) != ["search"] {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        mock.task.abort();
    }

    /// Calls together wait for one connection, which goes on when they give
    /// up, so that a slow server is of use to the next call.
    #[tokio::test]
    async fn calls_share_the_connection_being_made() {
        let (config, server, ready) = stalled_http_server().await;
        let saved = tempfile::tempdir().unwrap();
        let store = McpToolStore::new(saved.path());
        let tool = McpTool {
            name: "read".into(),
            description: None,
            input_schema: serde_json::json!({"type": "object"}),
        };
        store.save(&config, &[tool]).unwrap();
        let pool = McpPool::new(vec![config]).with_tool_store(store);
        let servers = pool.connect_for(&UserPolicy::default()).await.unwrap();
        let call = || {
            tokio::time::timeout(
                Duration::from_millis(50),
                servers[0].call_tool("read", Default::default()),
            )
        };
        let (first, second) = tokio::join!(call(), call());
        assert!(first.is_err() && second.is_err());
        ready.await.unwrap();
        let attempt = pool.slots[0].lock().await.attempt.clone().unwrap();
        assert!(attempt.peek().is_none(), "it goes on");

        pool.shutdown().await;
        let ended = tokio::time::timeout(Duration::from_secs(1), attempt).await;
        assert!(ended.unwrap().unwrap_err().contains("shutting down"));
        server.abort();
    }

    /// Its tools would be offered in vain.
    #[tokio::test]
    async fn a_known_server_with_a_missing_variable_is_reported() {
        let saved = tempfile::tempdir().unwrap();
        let store = McpToolStore::new(saved.path());
        let mut variable = stdio_server("variable");
        variable
            .env_vars
            .insert("KEY".into(), "ANO_TEST_UNSET_STDIO_KEY".into());
        let mut login = stdio_server("login");
        login.transport = None;
        login.command = None;
        login.url = Some("https://example.test/mcp".into());
        login.oauth = true;
        for config in [&variable, &login] {
            store.save(config, &[]).unwrap();
        }
        let pool = McpPool::new(vec![variable, login])
            .with_oauth_store(OAuthStore::new(saved.path().join("oauth")))
            .with_tool_store(store);
        let (servers, failures) = pool
            .connect_available_for(&UserPolicy::default())
            .await
            .unwrap();
        assert!(servers.is_empty());
        assert!(failures.iter().all(|failure| failure.report));
        assert!(failures[0].error.contains("ANO_TEST_UNSET_STDIO_KEY"));
        assert!(failures[1].error.contains("ano mcp login login"));
    }

    #[test]
    fn configured_urls_lose_credentials_query_and_fragment() {
        assert_eq!(
            super::redact_url("https://user:pw@mcp.example/mcp?apiKey=tvly-secret#frag"),
            "https://mcp.example/mcp"
        );
        // Parentheses in the query must not let the key through.
        assert_eq!(
            super::redact_url("https://mcp.example/mcp(foo)?filter=(x)&apiKey=secret"),
            "https://mcp.example/mcp(foo)"
        );
        assert_eq!(
            super::redact_url("https://mcp.example?apiKey=secret"),
            "https://mcp.example/"
        );
        assert_eq!(
            super::redact_url("mailto:user:secret@example.com?apiKey=query"),
            "(invalid URL)"
        );
        assert_eq!(
            super::redact_url("https://user:secret/part@host/mcp?apiKey=query"),
            "(invalid URL)"
        );
        assert_eq!(
            super::redact_url("http://127.0.0.1:8080/mcp/"),
            "http://127.0.0.1:8080/mcp/"
        );
    }

    #[test]
    fn urls_lose_credentials_query_and_fragment() {
        assert_eq!(
            super::redact_urls("https://user:pw@mcp.example/mcp?apiKey=tvly-secret#frag"),
            "https://mcp.example/mcp"
        );
        assert_eq!(
            super::redact_urls("streamable_http: http://localhost:8080/mcp?token=t (OAuth)"),
            "streamable_http: http://localhost:8080/mcp (OAuth)"
        );
        let plain = "streamable_http: https://mcp.example/mcp/ (OAuth)";
        assert_eq!(super::redact_urls(plain), plain);
        // Parentheses inside the URL must not let the key through.
        assert_eq!(
            super::redact_urls("https://mcp.example/mcp(foo)?apiKey=secret"),
            "https://mcp.example/mcp(foo)"
        );
        assert_eq!(
            super::redact_urls("https://mcp.example/mcp?filter=((x))&apiKey=secret"),
            "https://mcp.example/mcp"
        );
        assert_eq!(
            super::redact_urls("https://mcp.example/mcp)?apiKey=secret"),
            "https://mcp.example/mcp)"
        );
        // A URL with misplaced credentials cannot be shown safely.
        assert_eq!(
            super::redact_urls("https://user:secret/part@host/mcp?apiKey=query"),
            "(invalid URL)"
        );
        assert_eq!(
            super::redact_urls("https://public@SECRET@mcp.example/mcp?apiKey=query"),
            "https://mcp.example/mcp"
        );
        // Wrapping parentheses end up in the output, but never a key.
        assert_eq!(
            super::redact_urls(
                "error sending request for url (https://mcp.example/mcp?filter=(x)&apiKey=secret): refused"
            ),
            "error sending request for url (https://mcp.example/mcp refused"
        );
    }

    #[test]
    fn connection_errors_lose_credentials_and_length() {
        let error = "error sending request for url (https://user:secret@mcp.example.com/mcp/?apiKey=tvly-secret#frag): refused";
        let redacted = super::redact_error(error);
        assert_eq!(
            redacted,
            "error sending request for url (https://mcp.example.com/mcp/ refused"
        );
        assert_eq!(
            super::redact_error(
                "rejected Authorization: Bearer ghp_abc123, token=xyz; api_key: k1"
            ),
            "rejected Authorization: [redacted], token=[redacted]; api_key: [redacted]"
        );
        assert_eq!(
            super::redact_error("failed: access_token=gho_1 client-secret: cs2 refresh_token x3"),
            "failed: access_token=[redacted] client-secret: [redacted] refresh_token [redacted]"
        );
        assert_eq!(
            super::redact_error("HTTP 401: invalid bearer abc.def"),
            "HTTP 401: invalid bearer [redacted]"
        );
        let long = super::redact_error(&"x".repeat(1000));
        assert_eq!(long.chars().count(), super::MAX_FAILURE_CHARS + 1);
    }

    async fn stalled_http_server() -> (McpServerConfig, JoinHandle<()>, oneshot::Receiver<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut config = stdio_server("stalled");
        config.transport = Some(McpTransport::StreamableHttp);
        config.command = None;
        config.url = Some(format!("http://{}/mcp", listener.local_addr().unwrap()));
        let (accepted, ready) = oneshot::channel();
        let server = tokio::spawn(async move {
            let (_connection, _) = listener.accept().await.unwrap();
            let _ = accepted.send(());
            std::future::pending::<()>().await;
        });
        (config, server, ready)
    }

    #[tokio::test]
    async fn connection_to_an_unresponsive_server_times_out() {
        let (config, server, _) = stalled_http_server().await;
        let oauth = OAuthStore::default_location();
        let opening = open_service(&config, &oauth);
        let result = within(Duration::from_millis(20), &config, opening).await;
        server.abort();

        let error = result.expect_err("connection should time out");
        assert!(error.to_string().contains("timed out"), "{error}");
    }

    #[tokio::test]
    async fn shutdown_cancels_connection_attempts_without_waiting_for_their_slot() {
        let (config, server, ready) = stalled_http_server().await;
        let pool = Arc::new(McpPool::new(vec![config]));
        let task_pool = Arc::clone(&pool);
        let task = tokio::spawn(async move {
            task_pool
                .connect_for(&UserPolicy::default())
                .await
                .map(|_| ())
        });
        tokio::time::timeout(Duration::from_secs(2), ready)
            .await
            .unwrap()
            .unwrap();

        tokio::time::timeout(Duration::from_secs(1), pool.shutdown())
            .await
            .unwrap();
        let error = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        server.abort();
        assert!(error.to_string().contains("shutting down"));
        assert!(pool.connected_servers().await.is_empty());
        assert!(pool.connect_for(&UserPolicy::default()).await.is_err());
    }
}
