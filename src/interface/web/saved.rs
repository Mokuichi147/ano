//! Sessions of the web UI kept across restarts: each in a folder of its
//! own, with `meta.json` (what the page asked for, the title, and times)
//! and `conversation.json` (the conversation, as `--session` files keep it).

use super::{events::UiEvent, session::NewSession};
use crate::{
    domain::session::SessionData,
    infrastructure::fs::{atomic_write, user_directory},
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

const META_FILE: &str = "meta.json";
/// Marks a folder whose session was deleted but whose files could not all
/// be removed yet (Windows keeps files open while they are in use).
const DELETED_FILE: &str = "deleted";
const CONVERSATION_FILE: &str = "conversation.json";
/// What was said, one [`Line`] as JSON per line. The conversation file holds
/// more, such as internal notices, that the page never showed.
const TIMELINE_FILE: &str = "timeline.jsonl";
/// Longest title, in characters.
pub(super) const MAX_TITLE_CHARS: usize = 60;

/// `web-sessions` in the platform's data directory.
pub fn default_sessions_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "ano").map(|dirs| dirs.data_dir().join("web-sessions"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Role {
    User,
    Assistant,
}

/// Something said in a session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Line {
    pub(super) role: Role,
    pub(super) text: String,
    /// The title of the session whose agent sent it, when it was not typed
    /// by the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) from: Option<String>,
    /// The id of the turn it started; `None` for what joined a turn, for
    /// replies, and before turns had ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) turn: Option<String>,
}

impl Line {
    /// What the page shows of it. The page can go back to before the turns
    /// that `data`, the conversation, knows the beginnings of.
    pub(super) fn event(&self, data: &SessionData) -> UiEvent {
        let text = self.text.clone();
        match self.role {
            Role::User => UiEvent::UserMessage {
                text,
                queued: None,
                from: self.from.clone(),
                turn: self.turn.clone().filter(|turn| data.has_checkpoint(turn)),
            },
            Role::Assistant => UiEvent::message(text),
        }
    }
}

/// What is kept about a session besides its conversation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct SavedMeta {
    pub(super) id: String,
    #[serde(default)]
    pub(super) title: String,
    pub(super) created_at_unix: u64,
    pub(super) updated_at_unix: u64,
    /// The request the session was made from, with its workspace resolved,
    /// so restoring checks its permissions again.
    pub(super) request: NewSession,
}

/// The saved sessions of one user.
pub(super) struct SavedSessions {
    root: PathBuf,
}

impl SavedSessions {
    /// The sessions of `user` under `dir`.
    pub(super) fn new(dir: &Path, user: &str) -> Result<Self> {
        Ok(Self {
            root: user_directory(dir, user)?,
        })
    }

    fn folder(&self, id: &str) -> Result<PathBuf> {
        // Ids are UUIDs the server made; anything else is not a folder here.
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
            bail!("invalid session id {id:?}");
        }
        Ok(self.root.join(id))
    }

    pub(super) fn conversation_path(&self, id: &str) -> Result<PathBuf> {
        Ok(self.folder(id)?.join(CONVERSATION_FILE))
    }

    pub(super) fn write_meta(&self, meta: &SavedMeta) -> Result<()> {
        let folder = self.folder(&meta.id)?;
        std::fs::create_dir_all(&folder)
            .with_context(|| format!("failed to create {}", folder.display()))?;
        let mut bytes = serde_json::to_vec_pretty(meta)?;
        bytes.push(b'\n');
        atomic_write(&folder.join(META_FILE), &bytes, None)
    }

    /// Follow a data directory that moved from `from` to `to`, as an iOS
    /// app's does when the app is updated: the workspaces kept under `from`
    /// are the same folders under `to`. A session that cannot be rewritten
    /// is reported and left as it is; then this returns false.
    pub(super) fn relocate(&self, from: &Path, to: &Path) -> bool {
        let mut moved = true;
        for meta in self.list() {
            if let Err(error) = self.relocate_session(meta, from, to) {
                eprintln!("warning: cannot move a saved session: {error:#}");
                moved = false;
            }
        }
        moved
    }

    fn relocate_session(&self, mut meta: SavedMeta, from: &Path, to: &Path) -> Result<()> {
        let moved = |path: &str| {
            let inside = Path::new(path).strip_prefix(from).ok()?;
            Some(to.join(inside).display().to_string())
        };
        let path = self.conversation_path(&meta.id)?;
        match std::fs::read(&path) {
            Ok(bytes) => {
                let mut data: serde_json::Value = serde_json::from_slice(&bytes)
                    .with_context(|| format!("invalid session file {}", path.display()))?;
                let workspace = data["binding"]["workspace"].as_str().and_then(moved);
                if let Some(workspace) = workspace {
                    data["binding"]["workspace"] = workspace.into();
                    atomic_write(&path, &serde_json::to_vec(&data)?, None)?;
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("failed to read {}", path.display()))
            }
        }
        if let Some(workspace) = meta.request.workspace.as_deref().and_then(moved) {
            meta.request.workspace = Some(workspace);
            self.write_meta(&meta)?;
        }
        Ok(())
    }

    /// Every saved session, most recently used first. Folders whose
    /// `meta.json` cannot be read are reported and left out.
    pub(super) fn list(&self) -> Vec<SavedMeta> {
        let entries = match std::fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Vec::new(),
            Err(error) => {
                eprintln!(
                    "warning: cannot read saved sessions in {}: {error}",
                    self.root.display()
                );
                return Vec::new();
            }
        };
        let mut sessions: Vec<SavedMeta> = entries
            .flatten()
            .filter(|entry| entry.path().is_dir())
            .filter(|entry| {
                // Finish a deletion an earlier run could not complete.
                if entry.path().join(DELETED_FILE).exists() {
                    std::fs::remove_dir_all(entry.path()).ok();
                    return false;
                }
                true
            })
            .filter_map(|entry| {
                let path = entry.path().join(META_FILE);
                let read = std::fs::read(&path)
                    .map_err(anyhow::Error::from)
                    .and_then(|bytes| Ok(serde_json::from_slice::<SavedMeta>(&bytes)?));
                match read {
                    Ok(meta) if entry.file_name().to_str() == Some(meta.id.as_str()) => Some(meta),
                    Ok(_) => {
                        eprintln!(
                            "warning: skipped {}: its id does not match its folder",
                            path.display()
                        );
                        None
                    }
                    Err(error) => {
                        eprintln!("warning: skipped {}: {error:#}", path.display());
                        None
                    }
                }
            })
            .collect();
        sessions.sort_by_key(|meta| std::cmp::Reverse(meta.updated_at_unix));
        sessions
    }

    /// Add `line` to the session's timeline.
    pub(super) fn append_line(&self, id: &str, line: &Line) -> Result<()> {
        let path = self.folder(id)?.join(TIMELINE_FILE);
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .and_then(|mut file| file.write_all(json_lines(std::slice::from_ref(line)).as_bytes()))
            .with_context(|| format!("failed to write {}", path.display()))
    }

    /// Replace the session's timeline with `lines`.
    pub(super) fn write_timeline(&self, id: &str, lines: &[Line]) -> Result<()> {
        let path = self.folder(id)?.join(TIMELINE_FILE);
        atomic_write(&path, json_lines(lines).as_bytes(), None)
    }

    /// What was said in the session `id`. Lines that cannot be read are
    /// skipped.
    pub(super) fn timeline(&self, id: &str) -> Result<Vec<Line>> {
        let path = self.folder(id)?.join(TIMELINE_FILE);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(error).with_context(|| format!("failed to read {}", path.display()))
            }
        };
        Ok(text
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect())
    }

    /// Write the conversation `data` and its `timeline`, copied from the
    /// session `source`, as those of the new session `id`, with the archives
    /// that going back past a compaction needs.
    pub(super) fn write_copy(
        &self,
        source: &str,
        id: &str,
        data: &SessionData,
        timeline: &[Line],
    ) -> Result<()> {
        let (from, to) = (self.folder(source)?, self.folder(id)?);
        std::fs::create_dir_all(&to)
            .with_context(|| format!("failed to create {}", to.display()))?;
        for archive in data
            .compactions
            .iter()
            .filter_map(|record| record.archive_file.as_deref())
            // Only names of files in the session's folder.
            .filter(|name| Path::new(name).file_name() == Some(name.as_ref()))
        {
            match std::fs::copy(from.join(archive), to.join(archive)) {
                Ok(_) => {}
                // The copy only cannot go back past it, as the original.
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).with_context(|| format!("failed to copy {archive}"))
                }
            }
        }
        atomic_write(
            &self.conversation_path(id)?,
            &serde_json::to_vec_pretty(data)?,
            None,
        )?;
        self.write_timeline(id, timeline)
    }

    /// Delete the files of the session `id`. The folder is marked deleted
    /// first, so a folder that cannot be removed now is never opened again,
    /// and is removed at the next start.
    pub(super) fn remove(&self, id: &str) -> Result<()> {
        let folder = self.folder(id)?;
        if folder.is_dir() {
            std::fs::write(folder.join(DELETED_FILE), b"")
                .with_context(|| format!("failed to mark {} deleted", folder.display()))?;
        }
        match std::fs::remove_dir_all(&folder) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => {
                Err(error).with_context(|| format!("failed to delete {}", folder.display()))
            }
        }
    }
}

fn json_lines(lines: &[Line]) -> String {
    lines
        .iter()
        .map(|line| format!("{}\n", serde_json::json!(line)))
        .collect()
}

/// A title from the first message of a session: its first line, cut.
pub(super) fn title_from(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    crate::domain::text::cut_within(line, MAX_TITLE_CHARS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(id: &str, updated: u64) -> SavedMeta {
        SavedMeta {
            id: id.into(),
            title: String::new(),
            created_at_unix: 1,
            updated_at_unix: updated,
            request: NewSession::default(),
        }
    }

    #[test]
    fn sessions_are_listed_most_recent_first_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let saved = SavedSessions::new(dir.path(), "default").unwrap();
        assert!(saved.list().is_empty());
        saved.write_meta(&meta("0a-1", 5)).unwrap();
        saved.write_meta(&meta("0b-2", 9)).unwrap();
        std::fs::create_dir_all(dir.path().join("default/0c-3")).unwrap();
        std::fs::write(dir.path().join("default/0c-3/meta.json"), "{").unwrap();
        let ids: Vec<String> = saved.list().into_iter().map(|meta| meta.id).collect();
        assert_eq!(ids, ["0b-2", "0a-1"]);
        saved.remove("0b-2").unwrap();
        saved.remove("0b-2").unwrap();
        assert_eq!(saved.list().len(), 1);
        // A folder marked deleted, whose files could not all be removed,
        // is never listed and is removed when the list is read.
        saved.write_meta(&meta("0d-4", 1)).unwrap();
        std::fs::write(dir.path().join("default/0d-4/deleted"), "").unwrap();
        assert_eq!(saved.list().len(), 1);
        assert!(!dir.path().join("default/0d-4").exists());
        assert!(saved.conversation_path("../x").is_err());
        assert!(SavedSessions::new(dir.path(), "../x").is_err());
    }

    #[test]
    fn titles_come_from_the_first_line() {
        assert_eq!(
            title_from("\n  明日の予定を立てて \n詳細"),
            "明日の予定を立てて"
        );
        assert_eq!(
            title_from(&"x".repeat(100)).chars().count(),
            MAX_TITLE_CHARS
        );
        assert_eq!(title_from(" "), "");
    }
}
