//! The history in the iOS app, where no chronotope server is at hand: it
//! is on unless the settings say otherwise, and chronotope is opened in the
//! app (`history.mode = "embedded"`) unless they name a server.

use ano::infrastructure::chronotope::{HistoryMode, HistorySettings};
use anyhow::{Context, Result};
use std::path::Path;

/// Turn on `[history]` in the config file at `path`, unless it says either
/// way: the app has chronotope, so the history works as it is. Turned off
/// in the settings, it stays off. A file that does not parse is left to
/// ano to report. No file is made: without one the app starts on the page
/// of the connection, and the history is turned on once it is saved.
pub fn turn_on(path: &Path) -> Result<()> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to read {}", path.display()))
        }
    };
    let Ok(mut document) = text.parse::<toml_edit::DocumentMut>() else {
        return Ok(());
    };
    let history = document.entry("history").or_insert_with(toml_edit::table);
    let Some(history) = history.as_table_like_mut() else {
        return Ok(());
    };
    if history.contains_key("enabled") {
        return Ok(());
    }
    history.insert("enabled", toml_edit::value(true));
    std::fs::write(path, document.to_string())
        .with_context(|| format!("failed to write {}", path.display()))
}

/// Open chronotope in the app when the settings leave `mode` out and keep
/// the default `base_url`, keeping its data in `store` unless they name a
/// place. A `base_url` of their own is a chronotope server.
pub fn resolve(settings: &mut HistorySettings, store: &Path) {
    if settings.mode.is_none() && settings.base_url == HistorySettings::default().base_url {
        settings.mode = Some(HistoryMode::Embedded);
    }
    if settings.embedded() && settings.store_dir.is_none() {
        settings.store_dir = Some(store.to_path_buf());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_history_is_turned_on_once_and_left_as_the_file_says() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config.toml");
        // No file yet: none is made, so the app starts on the first page.
        turn_on(&config).unwrap();
        assert!(!config.exists());
        // The file the first page saves: the history is turned on in it.
        std::fs::write(&config, "[agent]\nmodel = 'm'\n").unwrap();
        turn_on(&config).unwrap();
        assert_eq!(
            std::fs::read_to_string(&config).unwrap(),
            "[agent]\nmodel = 'm'\n\n[history]\nenabled = true\n"
        );
        // A file of the user's keeps what it has.
        let kept = "# mine\n[api]\nbase_url = 'http://x/v1'\n\n[history]\nprincipal = 'me'\n";
        std::fs::write(&config, kept).unwrap();
        turn_on(&config).unwrap();
        let turned = std::fs::read_to_string(&config).unwrap();
        assert!(
            turned.starts_with("# mine\n[api]\nbase_url = 'http://x/v1'\n"),
            "{turned}"
        );
        assert!(
            turned.contains("principal = 'me'\nenabled = true"),
            "{turned}"
        );
        // Turned off, it stays off.
        let off = "[history]\nenabled = false\n";
        std::fs::write(&config, off).unwrap();
        turn_on(&config).unwrap();
        assert_eq!(std::fs::read_to_string(&config).unwrap(), off);
        // A broken file is ano's to report.
        std::fs::write(&config, "[").unwrap();
        turn_on(&config).unwrap();
        assert_eq!(std::fs::read_to_string(&config).unwrap(), "[");
    }

    #[test]
    fn the_app_opens_chronotope_unless_the_settings_name_a_server() {
        let store = Path::new("/app/chronotope");
        let mut settings = HistorySettings::default();
        resolve(&mut settings, store);
        assert_eq!(settings.mode, Some(HistoryMode::Embedded));
        assert_eq!(settings.store_dir.as_deref(), Some(store));
        // A place of their own is kept.
        let mut settings = HistorySettings {
            store_dir: Some("/mine".into()),
            ..Default::default()
        };
        resolve(&mut settings, store);
        assert_eq!(settings.store_dir.as_deref(), Some(Path::new("/mine")));
        // A server of their own, or a mode they chose, is theirs.
        let mut settings = HistorySettings {
            base_url: "http://192.0.2.1:7878".into(),
            ..Default::default()
        };
        resolve(&mut settings, store);
        assert_eq!((settings.mode, settings.store_dir), (None, None));
        let mut settings = HistorySettings {
            mode: Some(HistoryMode::Server),
            ..Default::default()
        };
        resolve(&mut settings, store);
        assert_eq!(
            (settings.mode, settings.store_dir),
            (Some(HistoryMode::Server), None)
        );
    }
}
