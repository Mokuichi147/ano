//! The character kept as a `SOUL.md` file, and the `character_update` tool.
//!
//! Each user has one file under the platform's data directory (for example
//! `~/Library/Application Support/ano/character/<user>/SOUL.md` on macOS),
//! so the character is the same in every project, and webhook users never
//! share one. The file is Markdown with YAML frontmatter, so it can be
//! written by hand as well.

use crate::{
    application::registry::ToolRegistry,
    domain::{
        character::{Character, CharacterUpdate, CHARACTER_UPDATE_NAME},
        tool::ToolDefinition,
    },
    infrastructure::{
        frontmatter::split_frontmatter,
        fs::{atomic_write, backup_path, lock_in, user_directory},
    },
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{fs::File, io::ErrorKind, path::PathBuf, sync::Arc};

const SOUL_FILE: &str = "SOUL.md";
/// Where the characters after the first are kept, under the user's directory.
const OTHERS_DIR: &str = "characters";
/// The id of the user's first character.
pub const FIRST_CHARACTER: &str = "main";

/// `id` as the store keeps it: empty for the first character (`main`, or
/// empty), otherwise the id itself, which must be ASCII letters, digits,
/// `-`, and `_`, at most 32 of them.
pub fn canonical_id(id: &str) -> Result<&str> {
    if id.is_empty() || id == FIRST_CHARACTER {
        return Ok("");
    }
    if id.len() > 32
        || !id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
    {
        bail!("character id {id:?} must be ASCII letters, digits, '-', and '_', at most 32");
    }
    Ok(id)
}
const LOCK_FILE: &str = "SOUL.md.lock";

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CharacterSettings {
    pub enabled: bool,
    /// Where characters are kept. Defaults to `character` in the platform's
    /// data directory for ano.
    pub dir: Option<PathBuf>,
}

/// Enabled unless the config file turns it off.
impl Default for CharacterSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            dir: None,
        }
    }
}

impl CharacterSettings {
    pub fn directory(&self) -> Result<PathBuf> {
        match &self.dir {
            Some(dir) => Ok(dir.clone()),
            None => default_character_dir().context(
                "cannot determine the data directory for the character; set character.dir",
            ),
        }
    }
}

/// `character` in the platform's data directory: `$XDG_DATA_HOME/ano` (or
/// `~/.local/share/ano`) on Linux, `~/Library/Application Support/ano` on
/// macOS, and `%APPDATA%\ano\data` on Windows.
pub fn default_character_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "ano").map(|dirs| dirs.data_dir().join("character"))
}

#[derive(Debug)]
pub struct SavedCharacter {
    pub path: PathBuf,
    /// No character existed before.
    pub created: bool,
}

pub struct CharacterStore {
    root: PathBuf,
}

impl CharacterStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The store when the character is enabled, with its tool registered.
    pub fn from_settings(
        settings: &CharacterSettings,
        registry: &ToolRegistry,
    ) -> Result<Option<Arc<Self>>> {
        if !settings.enabled {
            return Ok(None);
        }
        let store = Arc::new(Self::new(settings.directory()?));
        store.register_tools(registry)?;
        Ok(Some(store))
    }

    /// The file that holds `user`'s first character.
    pub fn path(&self, user: &str) -> Result<PathBuf> {
        self.path_of(user, "")
    }

    /// The file of `user`'s character `id`. The first character, `main`
    /// (or empty), is `<user>/SOUL.md`, where the earlier single character
    /// was kept; the others are `<user>/characters/<id>/SOUL.md`.
    pub fn path_of(&self, user: &str, id: &str) -> Result<PathBuf> {
        let directory = user_directory(&self.root, user)?;
        Ok(match canonical_id(id)? {
            "" => directory.join(SOUL_FILE),
            id => directory.join(OTHERS_DIR).join(id).join(SOUL_FILE),
        })
    }

    /// `user`'s first character, or `None` when there is none yet.
    pub fn read(&self, user: &str) -> Result<Option<Character>> {
        self.read_of(user, "")
    }

    /// `user`'s character `id`, or `None` when there is no such character.
    pub fn read_of(&self, user: &str, id: &str) -> Result<Option<Character>> {
        let path = self.path_of(user, id)?;
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("failed to read {}", path.display()))
            }
        };
        parse_soul_file(&text)
            .map(Some)
            .with_context(|| format!("invalid character file {}", path.display()))
    }

    /// `user`'s characters with their ids: the first one, then the others
    /// in the order they were made. A file that cannot be read is an error,
    /// so nothing offers to write over it.
    pub fn list(&self, user: &str) -> Result<Vec<(String, Character)>> {
        let mut characters = Vec::new();
        if let Some(first) = self.read(user)? {
            characters.push((FIRST_CHARACTER.to_string(), first));
        }
        let others = user_directory(&self.root, user)?.join(OTHERS_DIR);
        let entries = match std::fs::read_dir(&others) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(characters),
            Err(error) => {
                return Err(error).with_context(|| format!("failed to read {}", others.display()))
            }
        };
        let mut ids: Vec<String> = entries
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().is_dir())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|id| canonical_id(id).is_ok_and(|id| !id.is_empty()))
            .collect();
        // Ids start with the time they were made, in hexadecimal digits of
        // one length, so their order is the order they were made in.
        ids.sort();
        for id in ids {
            if let Some(character) = self.read_of(user, &id)? {
                characters.push((id, character));
            }
        }
        Ok(characters)
    }

    /// Save `character` as `user`'s first character, replacing the current
    /// one in one rename.
    pub fn save(&self, user: &str, character: &Character) -> Result<SavedCharacter> {
        let _lock = self.lock(user)?;
        self.save_locked(user, "", character)
    }

    /// Save `character` as `user`'s character `id`, whether or not there is
    /// one. With `backup`, the file of the one there was is kept beside it.
    pub fn put(&self, user: &str, id: &str, character: &Character, backup: bool) -> Result<()> {
        let _lock = self.lock(user)?;
        let path = self.path_of(user, id)?;
        if backup && path.exists() {
            let kept = backup_path(&path)?;
            std::fs::copy(&path, &kept)
                .with_context(|| format!("failed to write {}", kept.display()))?;
        }
        self.save_locked(user, id, character).map(|_| ())
    }

    /// Apply `update` to `user`'s first character and save the result.
    pub fn update(
        &self,
        user: &str,
        update: &CharacterUpdate,
    ) -> Result<(Character, SavedCharacter)> {
        self.update_of(user, "", update)
    }

    /// Apply `update` to `user`'s character `id` and save the result.
    /// Reading and saving hold the user's lock, so concurrent updates of
    /// different fields do not undo each other. Only the first character
    /// can be made by an update; the others are made with `create`.
    pub fn update_of(
        &self,
        user: &str,
        id: &str,
        update: &CharacterUpdate,
    ) -> Result<(Character, SavedCharacter)> {
        let _lock = self.lock(user)?;
        let current = self.read_of(user, id)?;
        if current.is_none() && !canonical_id(id)?.is_empty() {
            bail!("there is no character '{id}'");
        }
        let character = update.apply(current.as_ref())?;
        let saved = self.save_locked(user, id, &character)?;
        Ok((character, saved))
    }

    /// Make a character for `user` from `update`, and return its id: the
    /// first one when there is none yet, otherwise another one.
    pub fn create(&self, user: &str, update: &CharacterUpdate) -> Result<(String, Character)> {
        let _lock = self.lock(user)?;
        let character = update.apply(None)?;
        if self.read(user)?.is_none() {
            self.save_locked(user, "", &character)?;
            return Ok((FIRST_CHARACTER.to_string(), character));
        }
        let mut millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as u64)
            .unwrap_or_default();
        let id = loop {
            let id = format!("c{millis:012x}");
            if !self.path_of(user, &id)?.exists() {
                break id;
            }
            millis += 1;
        };
        self.save_locked(user, &id, &character)?;
        Ok((id, character))
    }

    /// Remove `user`'s character `id`. The first one stays: it is the one
    /// runs without a choice talk as.
    pub fn delete(&self, user: &str, id: &str) -> Result<bool> {
        if canonical_id(id)?.is_empty() {
            bail!("the first character cannot be removed; change it instead");
        }
        let _lock = self.lock(user)?;
        let path = self.path_of(user, id)?;
        let directory = path.parent().context("character file has no directory")?;
        match std::fs::remove_dir_all(directory) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => {
                Err(error).with_context(|| format!("failed to remove {}", directory.display()))
            }
        }
    }

    fn save_locked(&self, user: &str, id: &str, character: &Character) -> Result<SavedCharacter> {
        // Fields are public, so check the limits again before they persist.
        let character = Character::new(&character.name, &character.tagline, &character.soul)?
            .with_voice(&character.voice)?
            .with_model(&character.model)?;
        let path = self.path_of(user, id)?;
        let created = !path.exists();
        if let Some(directory) = path.parent() {
            std::fs::create_dir_all(directory)
                .with_context(|| format!("failed to create {}", directory.display()))?;
        }
        atomic_write(&path, render_soul_file(&character)?.as_bytes(), None)?;
        Ok(SavedCharacter { path, created })
    }

    /// Hold `user`'s lock (`SOUL.md.lock` beside the first character's
    /// file) until the returned file is dropped, creating the user's
    /// directory first. One lock covers all of the user's characters.
    fn lock(&self, user: &str) -> Result<File> {
        let path = self.path(user)?;
        let directory = path.parent().context("character file has no directory")?;
        lock_in(directory, LOCK_FILE).with_context(|| {
            format!(
                "the character is being changed by another process: {}",
                path.display()
            )
        })
    }

    pub fn register_tools(self: &Arc<Self>, registry: &ToolRegistry) -> Result<()> {
        if registry.is_registered(CHARACTER_UPDATE_NAME) {
            return Ok(());
        }
        let mut definition = ToolDefinition::new(
            CHARACTER_UPDATE_NAME,
            "Create your character or change part of it: your name, a one-line tagline, or your soul (personality, tone, and manner of speaking). Fields left out stay as they are. Requires approval.",
            json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": "The name you go by. Required when no character exists yet."},
                    "tagline": {"type": "string", "description": "One line that sums the character up. An empty string clears it."},
                    "soul": {"type": "string", "description": "The whole new soul in Markdown: personality, tone, and manner of speaking, at most 4 KiB. Rewrite the current one rather than appending: the latest character_update result in this conversation, otherwise the one in the instructions. An empty string clears it."}
                },
                "additionalProperties": false
            }),
        )
        .with_approval()
        .always_offered();
        // Every field is optional, which a strict Responses schema cannot
        // express; the handler checks the arguments.
        definition.strict = false;
        let store = Arc::clone(self);
        registry.register_contextual(definition, move |arguments, context| {
            let store = Arc::clone(&store);
            async move {
                tokio::task::spawn_blocking(move || {
                    store.update_tool(&context.user_id, &context.character, &arguments)
                })
                .await
                .context("character_update task failed")?
            }
        })
    }

    fn update_tool(&self, user: &str, id: &str, arguments: &Value) -> Result<Value> {
        let field = |key: &str| -> Result<Option<String>> {
            match &arguments[key] {
                Value::Null => Ok(None),
                Value::String(text) => Ok(Some(text.clone())),
                _ => bail!("{CHARACTER_UPDATE_NAME}.{key} must be a string"),
            }
        };
        // The voice is the device's, which the model cannot know: it stays.
        let update = CharacterUpdate {
            name: field("name")?,
            tagline: field("tagline")?,
            soul: field("soul")?,
            voice: None,
            model: None,
        };
        let (character, saved) = self.update_of(user, id, &update)?;
        Ok(json!({
            "status": if saved.created { "created" } else { "updated" },
            "character": character,
            "note": "Talk as this character from now on. The instructions of this conversation still show the earlier one until a new conversation starts with this one.",
        }))
    }
}

#[derive(Deserialize)]
struct Frontmatter {
    name: String,
    #[serde(default)]
    tagline: String,
    #[serde(default)]
    voice: String,
    #[serde(default)]
    model: String,
}

#[derive(Serialize)]
struct FrontmatterOut<'a> {
    name: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    tagline: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    voice: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    model: &'a str,
}

/// Read a `SOUL.md`: YAML frontmatter with `name`, and an optional
/// `tagline`, `voice`, and `model` between `---` lines, then the soul in Markdown.
/// Other frontmatter fields are accepted and ignored.
fn parse_soul_file(text: &str) -> Result<Character> {
    let (frontmatter, soul) = split_frontmatter(text, SOUL_FILE)?;
    let frontmatter: Frontmatter = serde_yaml_ng::from_str(&frontmatter)
        .context("the frontmatter needs a string field name (and optionally tagline and voice)")?;
    Character::new(&frontmatter.name, &frontmatter.tagline, &soul)?
        .with_voice(&frontmatter.voice)?
        .with_model(&frontmatter.model)
}

fn render_soul_file(character: &Character) -> Result<String> {
    let frontmatter = serde_yaml_ng::to_string(&FrontmatterOut {
        name: &character.name,
        tagline: &character.tagline,
        voice: &character.voice,
        model: &character.model,
    })?;
    Ok(format!("---\n{frontmatter}---\n\n{}\n", character.soul))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::character::MAX_CHARACTER_SOUL_BYTES;
    use std::path::Path;

    #[test]
    fn characters_round_trip_through_soul_md() {
        let root = tempfile::tempdir().unwrap();
        let store = CharacterStore::new(root.path());
        assert_eq!(store.read("default").unwrap(), None);

        let character = Character::new("ミラ", "好奇心旺盛な相棒", "# 口調\n明るく話す。").unwrap();
        let saved = store.save("default", &character).unwrap();
        assert!(saved.created);
        assert_eq!(saved.path, root.path().join("default/SOUL.md"));
        let text = std::fs::read_to_string(&saved.path).unwrap();
        assert!(
            text.starts_with("---\nname: ミラ\ntagline: 好奇心旺盛な相棒\n---\n"),
            "{text}"
        );
        assert_eq!(store.read("default").unwrap(), Some(character));
        assert_eq!(store.read("other").unwrap(), None);

        let plain = Character::new("Mira", "", "").unwrap();
        assert!(!store.save("default", &plain).unwrap().created);
        let text = std::fs::read_to_string(&saved.path).unwrap();
        assert_eq!(text, "---\nname: Mira\n---\n\n\n");
        assert_eq!(store.read("default").unwrap(), Some(plain));
    }

    #[test]
    fn hand_written_files_may_carry_other_fields() {
        let parsed = parse_soul_file(
            "\u{feff}---\r\nname: Mira\r\navatar: hippo\r\n---\r\nCalm and brief.\r\n",
        )
        .unwrap();
        assert_eq!(
            parsed,
            Character::new("Mira", "", "Calm and brief.").unwrap()
        );
        for broken in [
            "name: Mira\n",
            "---\nname: Mira\n",
            "---\ntagline: no name\n---\n",
            "---\nname: \"\"\n---\n",
        ] {
            assert!(parse_soul_file(broken).is_err(), "{broken:?}");
        }
    }

    #[test]
    fn the_tool_merges_changes_and_needs_a_name_first() {
        let root = tempfile::tempdir().unwrap();
        let store = CharacterStore::new(root.path());
        assert!(store
            .update_tool("default", "", &json!({"soul": "Calm."}))
            .is_err());
        assert!(store
            .update_tool("default", "", &json!({"name": 3}))
            .is_err());

        let created = store
            .update_tool("default", "", &json!({"name": "Mira", "soul": "Calm."}))
            .unwrap();
        assert_eq!(created["status"], "created");
        let updated = store
            .update_tool("default", "", &json!({"tagline": "A partner."}))
            .unwrap();
        assert_eq!(updated["status"], "updated");
        assert_eq!(
            store.read("default").unwrap(),
            Some(Character::new("Mira", "A partner.", "Calm.").unwrap())
        );

        // The tool takes no voice, and leaves the one chosen in the app.
        store
            .update(
                "default",
                &CharacterUpdate {
                    voice: Some("mira-voice".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(store
            .update_tool("default", "", &json!({"voice": "other"}))
            .is_err());
        store
            .update_tool("default", "", &json!({"name": "Luna"}))
            .unwrap();
        let text = std::fs::read_to_string(store.path("default").unwrap()).unwrap();
        assert!(
            text.starts_with("---\nname: Luna\ntagline: A partner.\nvoice: mira-voice\n---\n"),
            "{text}"
        );
        assert_eq!(store.read("default").unwrap().unwrap().voice, "mira-voice");
    }

    #[test]
    fn a_user_keeps_several_characters_beside_the_first() {
        let root = tempfile::tempdir().unwrap();
        let store = CharacterStore::new(root.path());
        let named = |name: &str| CharacterUpdate {
            name: Some(name.into()),
            ..Default::default()
        };
        assert!(store.list("default").unwrap().is_empty());
        // The first is kept where the single character was.
        let (first, _) = store.create("default", &named("Mira")).unwrap();
        assert_eq!(first, FIRST_CHARACTER);
        assert!(root.path().join("default/SOUL.md").is_file());
        let (second, _) = store.create("default", &named("Luna")).unwrap();
        let (third, _) = store.create("default", &named("Sol")).unwrap();
        assert_ne!(second, third);
        assert!(second.starts_with('c'));
        let names: Vec<_> = store
            .list("default")
            .unwrap()
            .into_iter()
            .map(|(id, character)| (id, character.name))
            .collect();
        assert_eq!(
            names,
            [
                (first.clone(), "Mira".to_string()),
                (second.clone(), "Luna".to_string()),
                (third.clone(), "Sol".to_string())
            ]
        );

        // The tool changes the character the run talks as.
        store
            .update_tool("default", &second, &json!({"soul": "Quiet."}))
            .unwrap();
        assert_eq!(
            store.read_of("default", &second).unwrap().unwrap().soul,
            "Quiet."
        );
        assert_eq!(store.read("default").unwrap().unwrap().soul, "");
        assert_eq!(
            store.read_of("default", "main").unwrap(),
            store.read("default").unwrap()
        );

        assert!(store
            .update_of("default", "c-missing", &named("X"))
            .is_err());
        assert!(store.delete("default", "main").is_err());
        assert!(store.delete("default", &second).unwrap());
        assert!(!store.delete("default", &second).unwrap());
        assert_eq!(store.list("default").unwrap().len(), 2);
        for invalid in ["../x", "a/b", "a b", &"x".repeat(33)] {
            assert!(store.path_of("default", invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn concurrent_updates_of_different_fields_all_persist() {
        let root = tempfile::tempdir().unwrap();
        let store = Arc::new(CharacterStore::new(root.path()));
        store
            .save("default", &Character::new("Mira", "", "").unwrap())
            .unwrap();
        let updates = [
            CharacterUpdate {
                tagline: Some("A partner.".into()),
                ..Default::default()
            },
            CharacterUpdate {
                soul: Some("Calm.".into()),
                ..Default::default()
            },
            CharacterUpdate {
                name: Some("Luna".into()),
                ..Default::default()
            },
        ];
        let threads: Vec<_> = updates
            .into_iter()
            .map(|update| {
                let store = Arc::clone(&store);
                std::thread::spawn(move || store.update("default", &update).unwrap())
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(
            store.read("default").unwrap(),
            Some(Character::new("Luna", "A partner.", "Calm.").unwrap())
        );
    }

    #[test]
    fn saving_checks_the_limits_of_a_character_built_by_hand() {
        let root = tempfile::tempdir().unwrap();
        let store = CharacterStore::new(root.path());
        let oversized = Character {
            name: "Mira".into(),
            tagline: String::new(),
            soul: "s".repeat(MAX_CHARACTER_SOUL_BYTES + 1),
            voice: String::new(),
            model: String::new(),
        };
        assert!(store.save("default", &oversized).is_err());
        assert_eq!(store.read("default").unwrap(), None);
    }

    #[test]
    fn user_ids_cannot_leave_the_character_directory() {
        let store = CharacterStore::new("/character");
        assert_eq!(
            store.path("alice@example.com").unwrap(),
            Path::new("/character/alice@example.com/SOUL.md")
        );
        for user in ["", ".", "..", "a/b", "a\\b", "c:", "a\nb"] {
            assert!(store.path(user).is_err(), "{user:?}");
        }
    }
}
