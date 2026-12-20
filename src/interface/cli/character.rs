//! `ano character`: show or change the user's characters without the model.

use crate::{
    config::AppConfig,
    domain::character::CharacterUpdate,
    infrastructure::{character::CharacterStore, fs::display_path},
};
use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use std::path::PathBuf;

#[derive(Debug, Args)]
pub(super) struct CharacterArgs {
    /// The id of the character to show or change, as `ano character list`
    /// shows it; the first one (`main`) when left out.
    #[arg(long, global = true, default_value = "main")]
    character: String,
    #[command(subcommand)]
    command: Option<CharacterCommand>,
}

#[derive(Debug, Subcommand)]
enum CharacterCommand {
    /// Show the character and where it is kept (the default).
    Show,
    /// List the characters with their ids. Make another one on the
    /// characters' page of ano web or the app.
    List,
    /// Create the character, or change the parts given.
    Set {
        /// The name the agent goes by.
        #[arg(long)]
        name: Option<String>,
        /// One line that sums the character up; "" clears it.
        #[arg(long)]
        tagline: Option<String>,
        /// The personality and tone in Markdown; "" clears it.
        #[arg(long, conflicts_with = "soul_file")]
        soul: Option<String>,
        /// Read the soul from this file instead.
        #[arg(long, value_name = "PATH")]
        soul_file: Option<PathBuf>,
        /// The voice the iOS app reads replies aloud in: the name of one of
        /// its voices; "" leaves it to the app's own setting.
        #[arg(long)]
        voice: Option<String>,
        /// The model the conversations with the character use in ano web and
        /// the app, by the name it is chosen by; "" for the default.
        #[arg(long)]
        model: Option<String>,
    },
}

pub(super) fn run(config: &AppConfig, user: &str, args: CharacterArgs) -> Result<()> {
    let store = CharacterStore::new(config.character.directory()?);
    let id = args.character.as_str();
    let path = store.path_of(user, id)?;
    match args.command.unwrap_or(CharacterCommand::Show) {
        CharacterCommand::List => {
            let list = store.list(user)?;
            if list.is_empty() {
                println!("No character yet. Create one with `ano character set --name NAME`.");
            }
            for (id, character) in list {
                println!("{id}\t{}", character.name);
            }
        }
        CharacterCommand::Show => {
            if !config.character.enabled {
                eprintln!(
                    "(the character is disabled; set [character] enabled = true to use it in runs)"
                );
            }
            match store.read_of(user, id)? {
                Some(character) => {
                    println!("{}", character.name);
                    if !character.tagline.is_empty() {
                        println!("{}", character.tagline);
                    }
                    if !character.voice.is_empty() {
                        println!("voice: {}", character.voice);
                    }
                    if !character.model.is_empty() {
                        println!("model: {}", character.model);
                    }
                    if !character.soul.is_empty() {
                        println!("\n{}", character.soul);
                    }
                    println!("\n({})", display_path(&path));
                }
                None => println!(
                    "No character yet. Create one with `ano character set --name NAME`, or write {}",
                    display_path(&path)
                ),
            }
        }
        CharacterCommand::Set {
            name,
            tagline,
            soul,
            soul_file,
            voice,
            model,
        } => {
            let soul = match soul_file {
                Some(file) => {
                    let text = std::fs::read_to_string(&file)
                        .with_context(|| format!("failed to read {}", file.display()))?;
                    // Editors on Windows may start the file with a byte order mark.
                    Some(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
                }
                None => soul,
            };
            // `default` is the default's own name.
            let model = model.map(|name| {
                if name.trim() == crate::config::DEFAULT_PRESET {
                    String::new()
                } else {
                    name
                }
            });
            if let Some(name) = model.as_deref().map(str::trim) {
                if !name.is_empty() && config.preset(name).is_err() {
                    anyhow::bail!(
                        "no model or preset is named '{name}'; register it under [models]"
                    );
                }
            }
            let (character, saved) = store.update_of(
                user,
                id,
                &CharacterUpdate {
                    name,
                    tagline,
                    soul,
                    voice,
                    model,
                },
            )?;
            println!(
                "{} {} ({})",
                if saved.created { "Created" } else { "Updated" },
                character.name,
                display_path(&saved.path)
            );
        }
    }
    Ok(())
}
