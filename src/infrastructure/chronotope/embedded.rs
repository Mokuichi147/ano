//! chronotope, opened in this process (`history.mode = "embedded"`).
//!
//! The knowledge base in `history.store_dir` is opened here and asked
//! through chronotope's own agent API, handed the requests in memory: no
//! port is opened, so no other program can reach it. Other processes (ano
//! web, ano chat, the apps, a `chronotope serve`) may open the same
//! directory at the same time; chronotope takes their writes in before it
//! writes or answers.

use anyhow::{Context, Result};
use axum::{
    body::Body,
    http::{header::CONTENT_TYPE, Request, StatusCode},
    Router,
};
use chronotope_engine::{KbConfig, KnowledgeBase};
use chronotope_server::http;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
};
use tower::ServiceExt;

/// What `chronotope serve` takes by default.
const MATERIALIZE_INTERVAL_MS: u64 = 200;
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;

type Opening = Arc<tokio::sync::OnceCell<Router>>;

/// The knowledge bases this process has open, by directory: opened once,
/// however many times ano starts again in it (as the apps do when their
/// settings change), and kept for the life of the process.
static OPEN: LazyLock<Mutex<HashMap<PathBuf, Opening>>> = LazyLock::new(Default::default);

/// The agent API of the knowledge base in `dir`, opened on first use. A
/// failure to open is not kept: the next request tries again.
async fn router(dir: &Path) -> Result<Router> {
    let opening = Arc::clone(
        OPEN.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(dir.to_path_buf())
            .or_default(),
    );
    let router = opening
        .get_or_try_init(|| async {
            let dir = dir.to_path_buf();
            // Opening replays the whole revision log: not on the runtime's threads.
            let kb = tokio::task::spawn_blocking(move || -> Result<KnowledgeBase> {
                let mut kb = KnowledgeBase::open(&dir, KbConfig::default())
                    .with_context(|| format!("chronotope を開けません: {}", dir.display()))?;
                kb.materialize_all()?;
                Ok(kb)
            })
            .await??;
            let shared: http::Shared = Arc::new(parking_lot::RwLock::new(kb));
            http::spawn_materializer(Arc::clone(&shared), MATERIALIZE_INTERVAL_MS);
            anyhow::Ok(http::router(shared, MAX_BODY_BYTES))
        })
        .await?;
    Ok(router.clone())
}

/// POST `body` to `/v1/{path}` of the knowledge base in `dir`, with
/// `headers` as a client would send them. Returns the status and the body.
pub(super) async fn post(
    dir: &Path,
    path: &str,
    headers: &[(&str, &str)],
    body: Vec<u8>,
) -> Result<(StatusCode, Vec<u8>)> {
    let mut request = Request::post(format!("/v1/{path}")).header(CONTENT_TYPE, "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let request = request.body(Body::from(body))?;
    let response = router(dir).await?.oneshot(request).await?;
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), MAX_BODY_BYTES)
        .await
        .context("chronotope の応答を読めません")?;
    Ok((status, body.to_vec()))
}
