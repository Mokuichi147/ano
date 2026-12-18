//! ano as a desktop app on macOS, Windows, and Linux. It shows `ano web`'s
//! screens (web-ui) in a window of the OS's own widgets through naui, with
//! ano running inside the app: no server, no browser, and no port.
//!
//! It reads the same config file and API keys as the `ano` command, and
//! keeps its sessions apart from `ano web`'s, so both may run at once.

use ano::config::{default_config_path, user_env_path};
use ano_bridge::{app, StartOptions};
use anyhow::{Context, Result};
use clap::Parser;
use std::{collections::BTreeMap, path::PathBuf, process::ExitCode};

#[derive(Debug, Parser)]
#[command(name = "ano-app", about = "Run ano as a desktop app")]
struct Args {
    /// The config file; by default the one the `ano` command reads.
    #[arg(long)]
    config: Option<PathBuf>,
    /// The folder whose subfolders sessions may work in; by default the
    /// home folder.
    #[arg(long)]
    workspace: Option<PathBuf>,
}

fn main() -> ExitCode {
    match options().map(app::run) {
        Ok(Ok(())) => ExitCode::SUCCESS,
        Ok(Err(error)) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn options() -> Result<StartOptions> {
    let args = Args::parse();
    load_environment();
    let dirs = directories::ProjectDirs::from("", "", "ano")
        .context("the home folder is not known")?;
    let container = dirs.data_dir().to_path_buf();
    std::fs::create_dir_all(&container)
        .with_context(|| format!("failed to create {}", container.display()))?;
    let workspace = match args.workspace {
        Some(workspace) => workspace,
        None => directories::BaseDirs::new()
            .context("the home folder is not known")?
            .home_dir()
            .to_path_buf(),
    };
    let config = args.config.unwrap_or_else(default_config_path);
    Ok(StartOptions {
        sessions: container.join("app-sessions"),
        container,
        workspace: std::path::absolute(&workspace)?,
        config: std::path::absolute(&config)?,
        // The process's own environment carries the API keys.
        environment: BTreeMap::new(),
    })
}

/// Read the API keys as the `ano` command does: from the environment, then
/// the current folder's `.env`, then the one in the config folder. An app
/// started from the Dock, the Start menu, or a launcher does not get what
/// the shell's startup files export, so on Unix those are read from the
/// login shell too.
fn load_environment() {
    dotenvy::dotenv().ok();
    if let Some(path) = user_env_path().filter(|path| path.exists()) {
        if let Err(error) = dotenvy::from_path(&path) {
            eprintln!("warning: failed to read {}: {error}", path.display());
        }
    }
    #[cfg(unix)]
    {
        let missing = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(anyhow::Error::from)
            .and_then(|runtime| {
                runtime.block_on(ano::infrastructure::login_shell::missing_variables())
            });
        match missing {
            // Nothing else runs yet, so setting them is safe.
            Ok(variables) => {
                for (name, value) in variables {
                    std::env::set_var(name, value);
                }
            }
            Err(error) => {
                eprintln!("warning: could not read the login shell's environment: {error:#}")
            }
        }
    }
}
