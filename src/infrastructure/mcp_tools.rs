//! The tools each MCP server offered when ano last connected to it.
//!
//! Runs offer tools from here, and connect to a server only to call one of
//! them, so a server that a conversation does not need is neither started
//! nor waited for.

use crate::{domain::mcp::McpServerConfig, infrastructure::fs::atomic_write};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

const KEPT_FOR: Duration = Duration::from_secs(90 * 24 * 60 * 60);

/// A tool as its server describes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpTool {
    pub name: String,
    pub description: Option<String>,
    pub input_schema: Value,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    tools: Vec<McpTool>,
}

/// Saved tool lists: one JSON file per way to reach a server.
#[derive(Clone)]
pub struct McpToolStore {
    /// `None` when the home directory is unknown: nothing is kept then.
    directory: Option<PathBuf>,
}

impl McpToolStore {
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: Some(directory.into()),
        }
    }

    /// `mcp-tools` in the OS data directory, beside the OAuth credentials.
    pub fn default_location() -> Self {
        Self {
            directory: directories::ProjectDirs::from("", "", "ano")
                .map(|dirs| dirs.data_dir().join("mcp-tools")),
        }
    }

    #[cfg(test)]
    pub(crate) fn nowhere() -> Self {
        Self { directory: None }
    }

    /// The name tells the server by what decides which one is reached and as
    /// whom, so that a label pointed at another server, or a server given
    /// another token, never offers the previous one's tools. Only a digest
    /// of it is written: it holds keys.
    fn path(&self, server: &McpServerConfig) -> Option<PathBuf> {
        // A process without a folder of its own is started in ano's.
        let folder = server.command.as_ref().and_then(|_| {
            let own = server.cwd.clone();
            own.or_else(|| std::env::current_dir().ok())
        });
        let variable = |name: &String| std::env::var(name).ok();
        let env: BTreeMap<_, _> = server
            .env_vars
            .iter()
            .map(|(name, source)| (name, variable(source)))
            .collect();
        let mut given = [server.given.env.clone(), server.given.headers.clone()];
        given.iter_mut().for_each(|values| values.sort());
        let reached = json!({
            "url": server.url,
            "command": server.command,
            "args": server.args,
            "folder": folder,
            "env": env,
            "token": server.authorization_env.as_ref().map(variable),
            // Its credentials are saved under the label.
            "login": server.oauth.then_some(&server.label),
            "given": given,
        });
        let digest = hex::encode(&Sha256::digest(reached.to_string().as_bytes())[..16]);
        let directory = self.directory.as_ref()?;
        Some(directory.join(format!("{digest}.json")))
    }

    /// Every tool `server` offered last, or `None` when it is not known. A
    /// file that cannot be read is as good as none: the server is asked again.
    pub fn load(&self, server: &McpServerConfig) -> Option<Vec<McpTool>> {
        let bytes = std::fs::read(self.path(server)?).ok()?;
        let saved: Saved = serde_json::from_slice(&bytes).ok()?;
        Some(saved.tools)
    }

    /// Save the `tools` that `server` offers. Returns whether they are kept:
    /// not so without a place to keep them.
    pub fn save(&self, server: &McpServerConfig, tools: &[McpTool]) -> Result<bool> {
        let Some(path) = self.path(server) else {
            return Ok(false);
        };
        if self.load(server).as_deref() == Some(tools) {
            return Ok(true);
        }
        let directory = path.parent().context("file has no parent directory")?;
        std::fs::create_dir_all(directory)
            .with_context(|| format!("failed to create {}", directory.display()))?;
        let saved = Saved {
            tools: tools.to_vec(),
        };
        atomic_write(&path, &serde_json::to_vec_pretty(&saved)?, None)?;
        remove_old(directory);
        Ok(true)
    }

    /// Forget the tools of `server`, so that it is asked again.
    pub fn remove(&self, server: &McpServerConfig) {
        if let Some(path) = self.path(server) {
            std::fs::remove_file(path).ok();
        }
    }
}

/// Delete the lists saved long ago: those of servers that are reached
/// otherwise by now, such as with a new token, are never read again. One
/// still in use is only asked for once more.
fn remove_old(directory: &Path) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let age = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok());
        if age.is_some_and(|age| age > KEPT_FOR) {
            std::fs::remove_file(entry.path()).ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(text: &str) -> McpServerConfig {
        toml::from_str(&format!("label = 'docs'\n{text}")).unwrap()
    }

    #[test]
    fn tools_are_kept_until_the_server_is_reached_otherwise() {
        let directory = tempfile::tempdir().unwrap();
        let store = McpToolStore::new(directory.path().join("tools"));
        let docs = server("url = 'https://a.test/mcp?key=secret'");
        assert_eq!(store.load(&docs), None);
        let tools = vec![McpTool {
            name: "search".into(),
            description: None,
            input_schema: json!({"type": "object"}),
        }];
        store.save(&docs, &tools).unwrap();
        assert_eq!(store.load(&docs).as_deref(), Some(&tools[..]));

        // What is chosen among the tools does not make them others.
        let chosen =
            server("url = 'https://a.test/mcp?key=secret'\ndisabled_tools = ['search']\nrequire_approval = 'never'");
        assert_eq!(store.load(&chosen).as_deref(), Some(&tools[..]));
        for other in [
            "url = 'https://b.test/mcp'",
            "url = 'https://a.test/mcp?key=secret'\noauth = true",
            "command = 'docs'",
        ] {
            assert_eq!(store.load(&server(other)), None, "{other}");
        }

        for entry in std::fs::read_dir(directory.path().join("tools")).unwrap() {
            let path = entry.unwrap().path();
            assert!(!path.display().to_string().contains("secret"));
            assert!(!std::fs::read_to_string(&path).unwrap().contains("secret"));
        }

        store.remove(&docs);
        assert_eq!(store.load(&docs), None);
    }

    #[test]
    fn servers_reached_as_someone_else_have_tools_of_their_own() {
        let store = McpToolStore::new("tools");
        let path = |server: &McpServerConfig| store.path(server).unwrap();
        let mut plain = server("url = 'https://a.test/mcp'");
        let mut login = server("url = 'https://a.test/mcp'\noauth = true");
        let before = (path(&plain), path(&login));
        plain.label = "renamed".into();
        login.label = "personal".into();
        assert_eq!(path(&plain), before.0);
        assert_ne!(path(&login), before.1);

        plain.given.headers = vec![("X-Toolsets".into(), "repos".into())];
        let repos = path(&plain);
        plain.given.headers = vec![("X-Toolsets".into(), "issues".into())];
        assert_ne!(path(&plain), repos);

        // A relative command is another one in another project.
        let mut local = server("command = 'node'\nargs = ['server.js']");
        let here = path(&local);
        local.cwd = Some(std::env::current_dir().unwrap());
        assert_eq!(path(&local), here);
        local.cwd = Some("/elsewhere".into());
        assert_ne!(path(&local), here);
    }

    #[test]
    fn a_broken_file_is_as_good_as_none() {
        let directory = tempfile::tempdir().unwrap();
        let store = McpToolStore::new(directory.path());
        let docs = server("command = 'docs'");
        std::fs::write(store.path(&docs).unwrap(), "{").unwrap();
        assert_eq!(store.load(&docs), None);
        store.save(&docs, &[]).unwrap();
        assert_eq!(store.load(&docs), Some(vec![]));
    }
}
