//! Memory kept as a `MEMORY.md` file, and the `memory_save` /
//! `memory_forget` tools.
//!
//! Each user has one file under the platform's data directory (for example
//! `~/Library/Application Support/ano/memory/<user>/MEMORY.md` on macOS).
//! Each fact is a `- ` line, so the file can be read and edited by hand;
//! other lines are kept as they are but are not facts.

use crate::{
    application::registry::ToolRegistry,
    domain::{
        text::cut_within,
        tool::ToolDefinition,
        user_memory::{
            normalize_fact, MAX_FACTS, MAX_FACT_CHARS, MEMORY_FORGET_NAME, MEMORY_SAVE_NAME,
        },
    },
    infrastructure::{
        character::canonical_id,
        fs::{atomic_write, lock_in, user_directory},
    },
};
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{fs::File, io::ErrorKind, path::PathBuf, sync::Arc};

const MEMORY_FILE: &str = "MEMORY.md";
/// Where the memories of the characters after the first are kept, under the
/// user's directory, as the characters themselves are.
const OTHERS_DIR: &str = "characters";
const LOCK_FILE: &str = "MEMORY.md.lock";
/// The file as it was before the last consolidation.
const BACKUP_FILE: &str = "MEMORY.md.bak";
const HEADER: &str = "# Memory\n\nFacts about the user that ano keeps. One `- ` line per fact.\n\n";

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MemorySettings {
    pub enabled: bool,
    /// Where memory is kept. Defaults to `memory` in the platform's data
    /// directory for ano.
    pub dir: Option<PathBuf>,
}

/// Enabled unless the config file turns it off.
impl Default for MemorySettings {
    fn default() -> Self {
        Self {
            enabled: true,
            dir: None,
        }
    }
}

impl MemorySettings {
    pub fn directory(&self) -> Result<PathBuf> {
        match &self.dir {
            Some(dir) => Ok(dir.clone()),
            None => default_memory_dir()
                .context("cannot determine the data directory for memory; set memory.dir"),
        }
    }
}

/// `memory` in the platform's data directory: `$XDG_DATA_HOME/ano` (or
/// `~/.local/share/ano`) on Linux, `~/Library/Application Support/ano` on
/// macOS, and `%APPDATA%\ano\data` on Windows.
pub fn default_memory_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "ano").map(|dirs| dirs.data_dir().join("memory"))
}

/// What a save did.
#[derive(Debug, PartialEq, Eq)]
pub enum Saved {
    Added,
    /// The same fact was already kept.
    Unchanged,
}

pub struct MemoryBook {
    root: PathBuf,
}

/// Whose memory: one of a user's characters, each of which remembers its
/// own facts. A user's name alone is their first character, whose memory
/// is where the memory of a user with one character was kept.
#[derive(Debug, Clone, Copy)]
pub struct Owner<'a> {
    pub user: &'a str,
    /// The character's id; empty or `main` for the first.
    pub character: &'a str,
}

impl<'a> Owner<'a> {
    pub fn new(user: &'a str, character: &'a str) -> Self {
        Self { user, character }
    }
}

impl<'a> From<&'a str> for Owner<'a> {
    fn from(user: &'a str) -> Self {
        Self::new(user, "")
    }
}

impl<'a> From<&'a String> for Owner<'a> {
    fn from(user: &'a String) -> Self {
        Self::new(user, "")
    }
}

impl MemoryBook {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The book when memory is enabled, with its tools registered.
    pub fn from_settings(
        settings: &MemorySettings,
        registry: &ToolRegistry,
    ) -> Result<Option<Arc<Self>>> {
        if !settings.enabled {
            return Ok(None);
        }
        let book = Arc::new(Self::new(settings.directory()?));
        book.register_tools(registry)?;
        Ok(Some(book))
    }

    /// The file that holds `owner`'s memory: `<user>/MEMORY.md` for the
    /// first character, `<user>/characters/<id>/MEMORY.md` for the others.
    pub fn path<'a>(&self, owner: impl Into<Owner<'a>>) -> Result<PathBuf> {
        let owner = owner.into();
        let directory = user_directory(&self.root, owner.user)?;
        Ok(match canonical_id(owner.character)? {
            "" => directory.join(MEMORY_FILE),
            id => directory.join(OTHERS_DIR).join(id).join(MEMORY_FILE),
        })
    }

    /// `user`'s facts in saved order, oldest first. No file means none.
    pub fn facts<'a>(&self, owner: impl Into<Owner<'a>>) -> Result<Vec<String>> {
        Ok(parse_facts(&self.read_text(owner.into())?))
    }

    /// Keep `fact` for `user`, after the facts kept before.
    pub fn save<'a>(&self, owner: impl Into<Owner<'a>>, fact: &str) -> Result<Saved> {
        let user = owner.into();
        let fact = normalize_fact(fact)?;
        let _lock = self.lock(user)?;
        let text = self.read_text(user)?;
        let facts = parse_facts(&text);
        if facts.iter().any(|kept| kept.eq_ignore_ascii_case(&fact)) {
            return Ok(Saved::Unchanged);
        }
        if facts.len() >= MAX_FACTS {
            bail!("memory already keeps {MAX_FACTS} facts; forget outdated or merge related ones before saving more");
        }
        let mut text = if text.trim().is_empty() {
            HEADER.to_string()
        } else {
            text
        };
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&format!("- {fact}\n"));
        self.write_text(user, &text)?;
        Ok(Saved::Added)
    }

    /// Remove the facts of `user` that match one of `facts` (ignoring
    /// surrounding whitespace and ASCII case). Returns those not found.
    pub fn forget<'a>(&self, owner: impl Into<Owner<'a>>, facts: &[String]) -> Result<Vec<String>> {
        let user = owner.into();
        let wanted: Vec<String> = facts
            .iter()
            .map(|fact| fact_of(&format!("- {fact}")).unwrap_or_default())
            .collect();
        let _lock = self.lock(user)?;
        let text = self.read_text(user)?;
        let mut found = vec![false; wanted.len()];
        let mut kept = String::with_capacity(text.len());
        for line in text.split_inclusive('\n') {
            if let Some(fact) = fact_of(line) {
                if let Some(index) = wanted
                    .iter()
                    .position(|wanted| wanted.eq_ignore_ascii_case(&fact))
                {
                    found[index] = true;
                    continue;
                }
            }
            kept.push_str(line);
        }
        if found.iter().any(|found| *found) {
            self.write_text(user, &kept)?;
        }
        Ok(wanted
            .into_iter()
            .zip(found)
            .filter(|(_, found)| !found)
            .map(|(fact, _)| fact)
            .collect())
    }

    /// Replace `user`'s facts with the outcome of a consolidation: `facts`
    /// gives, for each of `expected` in order, its text afterwards or `None`
    /// to remove it. Fails without a change when the facts are no longer
    /// `expected`, as when a conversation saved one meanwhile. The file as
    /// it was is kept beside it, and its path returned. Lines that are not
    /// facts, and the lines of unchanged facts, stay as they are.
    pub fn replace<'a>(
        &self,
        owner: impl Into<Owner<'a>>,
        expected: &[String],
        facts: &[Option<String>],
    ) -> Result<PathBuf> {
        let user = owner.into();
        if expected.len() != facts.len() {
            bail!("a replacement must cover every fact");
        }
        let facts = facts
            .iter()
            .map(|fact| fact.as_deref().map(normalize_fact).transpose())
            .collect::<Result<Vec<_>>>()?;
        let _lock = self.lock(user)?;
        let text = self.read_text(user)?;
        if parse_facts(&text) != expected {
            bail!("the memory changed in the meantime; nothing was replaced");
        }
        let (mark, body) = match text.strip_prefix('\u{feff}') {
            Some(body) => ("\u{feff}", body),
            None => ("", text.as_str()),
        };
        let mut replaced = String::with_capacity(text.len());
        replaced.push_str(mark);
        let mut next = facts.iter().zip(expected);
        for line in body.split_inclusive('\n') {
            if fact_of(line).is_none() {
                replaced.push_str(line);
                continue;
            }
            match next.next() {
                Some((Some(fact), before)) if fact == before => replaced.push_str(line),
                Some((Some(fact), _)) => {
                    let ending = if line.ends_with("\r\n") { "\r\n" } else { "\n" };
                    replaced.push_str(&format!("- {fact}{ending}"));
                }
                Some((None, _)) => {}
                None => bail!("the memory changed in the meantime; nothing was replaced"),
            }
        }
        let backup = self.path(user)?.with_file_name(BACKUP_FILE);
        atomic_write(&backup, text.as_bytes(), None)?;
        self.write_text(user, &replaced)?;
        Ok(backup)
    }

    fn read_text(&self, user: Owner<'_>) -> Result<String> {
        let path = self.path(user)?;
        match std::fs::read_to_string(&path) {
            Ok(text) => Ok(text),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(String::new()),
            Err(error) => Err(error).with_context(|| format!("failed to read {}", path.display())),
        }
    }

    fn write_text(&self, user: Owner<'_>, text: &str) -> Result<()> {
        let path = self.path(user)?;
        if let Some(directory) = path.parent() {
            std::fs::create_dir_all(directory)
                .with_context(|| format!("failed to create {}", directory.display()))?;
        }
        atomic_write(&path, text.as_bytes(), None)
    }

    /// Hold the lock of `user`'s memory, beside its file.
    fn lock(&self, user: Owner<'_>) -> Result<File> {
        let path = self.path(user)?;
        let directory = path.parent().context("memory file has no directory")?;
        lock_in(directory, LOCK_FILE).with_context(|| {
            format!(
                "memory is being changed by another process: {}",
                path.display()
            )
        })
    }

    pub fn register_tools(self: &Arc<Self>, registry: &ToolRegistry) -> Result<()> {
        if !registry.is_registered(MEMORY_SAVE_NAME) {
            let book = Arc::clone(self);
            registry.register_contextual(
                ToolDefinition::new(
                    MEMORY_SAVE_NAME,
                    "Remember one short fact about the user for later conversations. Requires approval.",
                    json!({
                        "type": "object",
                        "properties": {"fact": {"type": "string", "description": "One fact in one sentence, at most 300 characters, such as \"Prefers concise answers in Japanese.\""}},
                        "required": ["fact"],
                        "additionalProperties": false
                    }),
                )
                .with_approval()
                .always_offered(),
                move |arguments, context| {
                    let book = Arc::clone(&book);
                    async move {
                        tokio::task::spawn_blocking(move || {
                            let fact = arguments["fact"]
                                .as_str()
                                .context("memory_save.fact must be a string")?;
                            let saved =
                                book.save(Owner::new(&context.user_id, &context.character), fact)?;
                            Ok(json!({"status": match saved {
                                Saved::Added => "saved",
                                Saved::Unchanged => "already saved",
                            }}))
                        })
                        .await
                        .context("memory_save task failed")?
                    }
                },
            )?;
        }
        if !registry.is_registered(MEMORY_FORGET_NAME) {
            let book = Arc::clone(self);
            registry.register_contextual(
                ToolDefinition::new(
                    MEMORY_FORGET_NAME,
                    "Forget remembered facts about the user, given exactly as they appear in the memory list. Requires approval.",
                    json!({
                        "type": "object",
                        "properties": {"facts": {"type": "array", "items": {"type": "string"}, "description": "The facts to forget, copied from the memory list."}},
                        "required": ["facts"],
                        "additionalProperties": false
                    }),
                )
                .with_approval()
                .always_offered(),
                move |arguments, context| {
                    let book = Arc::clone(&book);
                    async move {
                        tokio::task::spawn_blocking(move || {
                            book.forget_tool(
                                Owner::new(&context.user_id, &context.character),
                                &arguments,
                            )
                        })
                            .await
                            .context("memory_forget task failed")?
                    }
                },
            )?;
        }
        Ok(())
    }

    fn forget_tool(&self, user: Owner<'_>, arguments: &Value) -> Result<Value> {
        let facts = arguments["facts"]
            .as_array()
            .context("memory_forget.facts must be an array of strings")?
            .iter()
            .map(|fact| {
                fact.as_str()
                    .map(str::to_string)
                    .context("memory_forget.facts must be an array of strings")
            })
            .collect::<Result<Vec<_>>>()?;
        if facts.is_empty() {
            bail!("give at least one fact to forget");
        }
        let missing = self.forget(user, &facts)?;
        if missing.len() == facts.len() {
            bail!("none of these facts is remembered; copy them exactly from the memory list");
        }
        Ok(json!({"forgotten": facts.len() - missing.len(), "not_found": missing}))
    }
}

/// The fact of a `- ` line, normalized as saved facts are. A line written
/// by hand gets the same limits: control characters are dropped and a long
/// line is cut, so one line cannot crowd out the others.
fn fact_of(line: &str) -> Option<String> {
    let fact = line.trim_start().strip_prefix("- ")?;
    let fact: String = fact
        .chars()
        .filter(|c| !c.is_control() || c.is_whitespace())
        .collect();
    let fact = fact.split_whitespace().collect::<Vec<_>>().join(" ");
    (!fact.is_empty()).then(|| cut_within(&fact, MAX_FACT_CHARS))
}

fn parse_facts(text: &str) -> Vec<String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    text.lines().filter_map(fact_of).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_character_keeps_its_own_facts() {
        let root = tempfile::tempdir().unwrap();
        let book = MemoryBook::new(root.path());
        let sol = Owner::new("default", "c0001");
        book.save("default", "Likes tea.").unwrap();
        book.save(sol, "Likes the sea.").unwrap();
        assert_eq!(book.facts("default").unwrap(), ["Likes tea."]);
        assert_eq!(
            book.facts(Owner::new("default", "main")).unwrap(),
            ["Likes tea."]
        );
        assert_eq!(book.facts(sol).unwrap(), ["Likes the sea."]);
        assert!(root.path().join("default/MEMORY.md").is_file());
        assert!(root
            .path()
            .join("default/characters/c0001/MEMORY.md")
            .is_file());
        assert_eq!(book.forget(sol, &["Likes tea.".into()]).unwrap().len(), 1);
        assert!(book.path(Owner::new("default", "../x")).is_err());
    }

    #[test]
    fn facts_are_appended_kept_once_and_forgotten_by_text() {
        let root = tempfile::tempdir().unwrap();
        let book = MemoryBook::new(root.path());
        assert!(book.facts("default").unwrap().is_empty());

        assert_eq!(
            book.save("default", "Likes green tea.").unwrap(),
            Saved::Added
        );
        assert_eq!(
            book.save("default", " likes  GREEN tea. ").unwrap(),
            Saved::Unchanged
        );
        book.save("default", "Has a cat named Mochi.").unwrap();
        let text = std::fs::read_to_string(book.path("default").unwrap()).unwrap();
        assert!(text.starts_with("# Memory\n"), "{text}");
        assert_eq!(
            book.facts("default").unwrap(),
            ["Likes green tea.", "Has a cat named Mochi."]
        );

        let missing = book
            .forget(
                "default",
                &["likes green tea.".into(), "Never said this.".into()],
            )
            .unwrap();
        assert_eq!(missing, ["Never said this."]);
        assert_eq!(book.facts("default").unwrap(), ["Has a cat named Mochi."]);
        assert!(book.facts("other").unwrap().is_empty());
    }

    #[test]
    fn hand_written_lines_survive_and_only_dash_lines_are_facts() {
        let root = tempfile::tempdir().unwrap();
        let book = MemoryBook::new(root.path());
        let path = book.path("default").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "\u{feff}# My notes\nFree text.\n  - Works  remotely\n-not a fact\n- Early riser",
        )
        .unwrap();
        assert_eq!(
            book.facts("default").unwrap(),
            ["Works remotely", "Early riser"]
        );
        book.save("default", "Plays the piano.").unwrap();
        book.forget("default", &["Works remotely".into()]).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            "\u{feff}# My notes\nFree text.\n-not a fact\n- Early riser\n- Plays the piano.\n"
        );
    }

    #[test]
    fn long_hand_written_lines_are_cut_and_can_still_be_forgotten() {
        let root = tempfile::tempdir().unwrap();
        let book = MemoryBook::new(root.path());
        let path = book.path("default").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("- Short.\n- {}\u{7}\n", "x".repeat(5000))).unwrap();
        let facts = book.facts("default").unwrap();
        assert_eq!(facts[0], "Short.");
        assert_eq!(facts[1].chars().count(), MAX_FACT_CHARS);
        assert!(facts[1].ends_with('…'));
        let missing = book.forget("default", &[facts[1].clone()]).unwrap();
        assert!(missing.is_empty());
        assert_eq!(book.facts("default").unwrap(), ["Short."]);
    }

    #[test]
    fn replacing_keeps_other_lines_and_the_file_as_it_was() {
        let root = tempfile::tempdir().unwrap();
        let book = MemoryBook::new(root.path());
        let path = book.path("default").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let before = "\u{feff}# My notes\n- Likes tea\nFree text.\n  - Likes  green tea\n- Has a cat\n- Early riser";
        std::fs::write(&path, before).unwrap();
        let expected = book.facts("default").unwrap();
        assert_eq!(expected.len(), 4);

        let backup = book
            .replace(
                "default",
                &expected,
                &[
                    None,
                    Some("Likes tea, green tea most".into()),
                    Some("Has a cat".into()),
                    Some("Early riser".into()),
                ],
            )
            .unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), before);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "\u{feff}# My notes\nFree text.\n- Likes tea, green tea most\n- Has a cat\n- Early riser"
        );
        assert_eq!(
            book.facts("default").unwrap(),
            ["Likes tea, green tea most", "Has a cat", "Early riser"]
        );
    }

    #[test]
    fn replacing_fails_when_the_memory_changed_meanwhile() {
        let root = tempfile::tempdir().unwrap();
        let book = MemoryBook::new(root.path());
        book.save("default", "Likes tea.").unwrap();
        book.save("default", "Likes green tea.").unwrap();
        let expected = book.facts("default").unwrap();
        book.save("default", "Has a cat.").unwrap();
        let merged = [None, Some("Likes tea, green tea most.".into())];
        assert!(book.replace("default", &expected, &merged).is_err());
        assert_eq!(book.facts("default").unwrap().len(), 3);
        // A replacement must cover every fact and hold valid facts.
        let now = book.facts("default").unwrap();
        assert!(book.replace("default", &now, &merged).is_err());
        let invalid = [None, None, Some("x".repeat(MAX_FACT_CHARS + 1))];
        assert!(book.replace("default", &now, &invalid).is_err());
        assert_eq!(book.facts("default").unwrap(), now);
    }

    #[test]
    fn saving_stops_at_the_limit() {
        let root = tempfile::tempdir().unwrap();
        let book = MemoryBook::new(root.path());
        let path = book.path("default").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let full: String = (0..MAX_FACTS).map(|n| format!("- fact {n}\n")).collect();
        std::fs::write(&path, full).unwrap();
        assert!(book.save("default", "one more").is_err());
        assert_eq!(book.save("default", "fact 3").unwrap(), Saved::Unchanged);
    }

    #[test]
    fn the_forget_tool_reports_what_it_could_not_find() {
        let root = tempfile::tempdir().unwrap();
        let book = MemoryBook::new(root.path());
        book.save("default", "Likes tea.").unwrap();
        assert!(book
            .forget_tool("default".into(), &json!({"facts": ["Unknown."]}))
            .is_err());
        assert!(book
            .forget_tool("default".into(), &json!({"facts": []}))
            .is_err());
        let result = book
            .forget_tool(
                "default".into(),
                &json!({"facts": ["Likes tea.", "Unknown."]}),
            )
            .unwrap();
        assert_eq!(result, json!({"forgotten": 1, "not_found": ["Unknown."]}));
    }
}
