//! chronotope, run inside the app, so that ano keeps the raw history of
//! the conversations (`[history]`) and the events of articles (`[events]`)
//! on the device, where no chronotope server is at hand.
//!
//! It listens at 127.0.0.1, which the other apps of the device reach too;
//! it answers only requests with a token made at each launch, which only
//! ano is given.

use ano::infrastructure::chronotope::HistorySettings;
use anyhow::{Context, Result};
use axum::{
    extract::Request,
    http::{header::AUTHORIZATION, StatusCode},
    middleware::Next,
    response::IntoResponse,
};
use chronotope_engine::{KbConfig, KnowledgeBase};
use chronotope_server::http;
use std::{
    net::SocketAddr,
    path::Path,
    sync::{Arc, LazyLock},
};

/// What `chronotope serve` takes by default.
const MATERIALIZE_INTERVAL_MS: u64 = 200;
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;

/// The variable ano reads the token from (`history.token_env`).
pub const TOKEN_ENV: &str = "ANO_APP_CHRONOTOPE_TOKEN";

/// What the app's chronotope asks of every request, new at each launch.
pub static TOKEN: LazyLock<String> = LazyLock::new(|| {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
});

/// Turn on `[history]` in the config file at `path`, unless it says either
/// way: the app has chronotope, so the history works as it is. Turned off
/// in the settings, it stays off. A file that does not parse is left to
/// ano to report.
pub fn turn_on(path: &Path) -> Result<()> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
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

/// Whether ano sends the history to where the app's chronotope listens:
/// a `base_url` of its own is another chronotope.
pub fn wanted(settings: &HistorySettings) -> bool {
    settings.enabled && settings.base_url == HistorySettings::default().base_url
}

/// Where the app's chronotope listens: the address ano sends to by default.
pub fn address() -> Result<SocketAddr> {
    let url = HistorySettings::default().base_url;
    let address = url.trim_start_matches("http://");
    address
        .parse()
        .with_context(|| format!("the default history address {url} is not an address"))
}

/// Start chronotope once for the app's life, keeping its data in `data`.
/// Later calls wait for the first and return what it did.
pub async fn start_once(data: &Path, token: &str) -> Result<(), String> {
    static STARTED: LazyLock<tokio::sync::OnceCell<Result<SocketAddr, String>>> =
        LazyLock::new(tokio::sync::OnceCell::new);
    let (data, token) = (data.to_path_buf(), token.to_string());
    STARTED
        .get_or_init(|| async move {
            let address = address().map_err(|error| format!("{error:#}"))?;
            serve(&data, address, &token)
                .await
                .map_err(|error| format!("{error:#}"))
        })
        .await
        .clone()
        .map(drop)
}

/// Open the knowledge base in `data` and answer chronotope's agent API at
/// `address`, on the runtime this runs on, for as long as it runs, to
/// requests that carry `token`. Returns the address it listens at.
pub async fn serve(data: &Path, address: SocketAddr, token: &str) -> Result<SocketAddr> {
    let data = data.to_path_buf();
    let kb = tokio::task::spawn_blocking(move || -> Result<KnowledgeBase> {
        let mut kb = KnowledgeBase::open(&data, KbConfig::default())
            .with_context(|| format!("failed to open chronotope at {}", data.display()))?;
        kb.materialize_all()?;
        Ok(kb)
    })
    .await??;
    let shared: http::Shared = Arc::new(parking_lot::RwLock::new(kb));
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .with_context(|| format!("failed to listen at {address}"))?;
    let address = listener.local_addr()?;
    http::spawn_materializer(Arc::clone(&shared), MATERIALIZE_INTERVAL_MS);
    let expected = format!("Bearer {token}");
    let router = http::router(shared, MAX_BODY_BYTES).layer(axum::middleware::from_fn(
        move |request: Request, next: Next| {
            let allowed = request
                .headers()
                .get(AUTHORIZATION)
                .is_some_and(|given| same(given.as_bytes(), expected.as_bytes()));
            async move {
                if allowed {
                    next.run(request).await
                } else {
                    StatusCode::UNAUTHORIZED.into_response()
                }
            }
        },
    ));
    tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, router).await {
            eprintln!("warning: chronotope stopped: {error}");
        }
    });
    Ok(address)
}

/// Whether `a` and `b` are equal, taking as long whichever bytes differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |differ, (x, y)| differ | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use ano::infrastructure::chronotope::Chronotope;
    use serde_json::json;

    #[test]
    fn the_history_is_turned_on_once_and_left_as_the_file_says() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config.toml");
        // No file yet: one with the history on.
        turn_on(&config).unwrap();
        assert_eq!(
            std::fs::read_to_string(&config).unwrap(),
            "[history]\nenabled = true\n"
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
    fn only_the_default_address_is_the_apps_chronotope() {
        let mut settings = HistorySettings {
            enabled: true,
            ..Default::default()
        };
        assert!(wanted(&settings));
        assert_eq!(address().unwrap().to_string(), "127.0.0.1:7878");
        settings.base_url = "http://192.0.2.1:7878".into();
        assert!(!wanted(&settings));
        settings = HistorySettings::default();
        assert!(!wanted(&settings));
    }

    /// ano's own client finds what it asks for in the chronotope the app
    /// runs.
    #[tokio::test(flavor = "multi_thread")]
    async fn ano_asks_the_chronotope_the_app_runs() {
        let root = tempfile::tempdir().unwrap();
        let address = serve(
            &root.path().join("chronotope"),
            "127.0.0.1:0".parse().unwrap(),
            "secret",
        )
        .await
        .unwrap();
        let client = |token_env: Option<&str>| {
            Chronotope::new(HistorySettings {
                enabled: true,
                base_url: format!("http://{address}"),
                data_dir: Some(root.path().join("queue")),
                token_env: token_env.map(Into::into),
                ..Default::default()
            })
            .unwrap()
        };
        // Another app of the device, which has no token, reads nothing.
        let refused = client(None)
            .query("default", "history_search", json!({"text": "お茶"}))
            .await;
        assert!(refused.is_err(), "{refused:?}");
        std::env::set_var("ANO_BRIDGE_TEST_CHRONOTOPE_TOKEN", "secret");
        let history = client(Some("ANO_BRIDGE_TEST_CHRONOTOPE_TOKEN"));
        let found = history
            .query("default", "history_search", json!({"text": "お茶"}))
            .await
            .unwrap();
        assert_eq!(found["local_sync"]["synchronized"], true, "{found}");
        assert!(found["results"].is_object(), "{found}");
    }
}
