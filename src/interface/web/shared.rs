//! The settings the user's devices have in common: the config file's, but
//! for what is a device's own (`config::shared`), and the characters.
//!
//! The device that registered another does the work, as only it can reach
//! the other: it reads what both share, and sends each the changes of the
//! other. A device registered here never asks for anything itself.
//!
//! The server reads its config at startup, so a device whose file changed
//! starts again, once nothing runs on it.

use super::{devices, error_response, settings, WebState};
use crate::{
    config::shared::{self, Changes, Items, Prefer, Shared, CHARACTERS},
    domain::character::Character,
    infrastructure::character::{CharacterStore, FIRST_CHARACTER},
};
use anyhow::{Context, Result};
use axum::{
    extract::{Path, State},
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    sync::{atomic::Ordering, Arc},
    time::Duration,
};

/// How often to look whether anything still runs before a restart.
const IDLE_CHECK: Duration = Duration::from_secs(3);
/// Time for the answer to go out before the server stops for a restart.
const ANSWER_TIME: Duration = Duration::from_millis(500);
const SOUL_FIELDS: &[&str] = &["name", "tagline", "soul", "voice", "model"];

/// What a device answers about its share of the settings.
#[derive(Debug, Serialize, Deserialize)]
struct Answer {
    revision: String,
    #[serde(flatten)]
    shared: Shared,
    /// Variables the config names for keys and tokens that are not set there.
    #[serde(default)]
    unset: BTreeSet<String>,
    /// The file changed, and the server starts again with it.
    #[serde(default)]
    restarts: bool,
}

/// What came of changes to this device's files.
struct Applied {
    /// The config file is another now, which takes a restart, even when the
    /// rest failed.
    changed: bool,
    rest: Result<Answer>,
}

/// What this device shares, in files.
struct Files {
    state: Arc<WebState>,
}

impl Files {
    fn characters(&self) -> Option<&Arc<CharacterStore>> {
        self.state.harness.character.as_ref()
    }

    fn read(&self) -> Result<Shared> {
        let mut shared = shared::read_shared(&self.state.config_path)?;
        let Some(store) = self.characters() else {
            shared.held.insert(shared::key(&[CHARACTERS]));
            return Ok(shared);
        };
        for (id, character) in store.list(&self.state.user)? {
            let character = json!(character);
            for field in SOUL_FIELDS {
                shared.items.insert(
                    shared::key(&[CHARACTERS, &id, field]),
                    character[*field].clone(),
                );
            }
            shared
                .items
                .insert(shared::key(&[CHARACTERS, &id]), json!({}));
        }
        Ok(shared)
    }

    fn answer(&self, restarts: bool) -> Result<Answer> {
        let shared = self.read()?;
        let unset = shared::named_variables(&self.state.config_path)?
            .into_iter()
            .filter(|name| std::env::var_os(name).is_none_or(|value| value.is_empty()))
            .collect();
        Ok(Answer {
            revision: shared.revision(),
            shared,
            unset,
            restarts,
        })
    }

    /// Make `changes`, unless the settings are no longer those of
    /// `revision`: then `None`.
    fn apply(&self, revision: &str, changes: &Changes, backup: bool) -> Result<Option<Applied>> {
        let _writing = self
            .state
            .writing_shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.read()?.revision() != revision {
            return Ok(None);
        }
        let (characters, settings): (Changes, Changes) = changes
            .clone()
            .into_iter()
            .partition(|(key, _)| shared::split(key).first().is_some_and(|t| t == CHARACTERS));
        // First, since it is what may be refused.
        let user = &self.state.user;
        let changed = shared::apply_shared(&self.state.config_path, &settings, user, backup)?;
        let rest = self
            .apply_characters(&characters, backup)
            .and_then(|()| self.answer(changed));
        Ok(Some(Applied { changed, rest }))
    }

    fn apply_characters(&self, changes: &Changes, backup: bool) -> Result<()> {
        let Some(store) = self.characters() else {
            return Ok(());
        };
        let user = &self.state.user;
        let ids: BTreeSet<String> = changes
            .keys()
            .filter_map(|key| shared::split(key).into_iter().nth(1))
            .collect();
        for id in ids {
            let change = |field: &str| changes.get(&shared::key(&[CHARACTERS, &id, field]));
            if changes.get(&shared::key(&[CHARACTERS, &id])) == Some(&None) {
                // The first one stays: every device has it.
                if id != FIRST_CHARACTER {
                    store.delete(user, &id)?;
                }
                continue;
            }
            let before = store.read_of(user, &id)?;
            // Not made of the changes alone, when it is not there any more.
            if before.is_none() && change_of_all(changes, &id).is_none() {
                continue;
            }
            let known = json!(before);
            let text = |field: &str| {
                let value = match change(field) {
                    Some(value) => value.as_ref().unwrap_or(&Value::Null),
                    None => &known[field],
                };
                value.as_str().unwrap_or_default().to_string()
            };
            let character = Character::new(&text("name"), &text("tagline"), &text("soul"))?
                .with_voice(&text("voice"))?
                .with_model(&text("model"))?;
            if before.as_ref() != Some(&character) {
                store.put(user, &id, &character, backup)?;
            }
        }
        Ok(())
    }
}

/// The item of the character `id` itself among `changes`.
fn change_of_all<'a>(changes: &'a Changes, id: &str) -> Option<&'a Value> {
    changes.get(&shared::key(&[CHARACTERS, id]))?.as_ref()
}

/// Do `work`, which reads and writes files, on a thread for that.
async fn on_files<T: Send + 'static>(
    state: &Arc<WebState>,
    work: impl FnOnce(&Files) -> Result<T> + Send + 'static,
) -> Result<T> {
    let files = Files {
        state: Arc::clone(state),
    };
    tokio::task::spawn_blocking(move || work(&files))
        .await
        .context("a task failed")?
}

/// What this device shares, for the one that registered it.
pub(super) async fn read_shared(State(state): State<Arc<WebState>>) -> Response {
    match on_files(&state, |files| files.answer(false)).await {
        Ok(answer) => Json(answer).into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &format!("{error:#}")),
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct ChangeRequest {
    /// Of what the changes were made for.
    revision: String,
    changes: Changes,
    /// Keep the files as they were beside them.
    #[serde(default)]
    backup: bool,
}

/// Take the changes of the device that registered this one.
pub(super) async fn change_shared(
    State(state): State<Arc<WebState>>,
    Json(request): Json<ChangeRequest>,
) -> Response {
    let applied = on_files(&state, move |files| {
        files.apply(&request.revision, &request.changes, request.backup)
    })
    .await;
    let applied = match applied {
        Ok(Some(applied)) => applied,
        Ok(None) => {
            return error_response(StatusCode::CONFLICT, "the settings changed meanwhile");
        }
        Err(error) => return error_response(StatusCode::BAD_REQUEST, &format!("{error:#}")),
    };
    if applied.changed {
        restart_when_idle(&state);
    }
    match applied.rest {
        Ok(answer) => Json(answer).into_response(),
        Err(error) => error_response(StatusCode::BAD_REQUEST, &format!("{error:#}")),
    }
}

/// Start the server again with the changed file, once no turn runs.
fn restart_when_idle(state: &Arc<WebState>) {
    if state.restart_waits.swap(true, Ordering::SeqCst) {
        return;
    }
    let state = Arc::clone(state);
    tokio::spawn(async move {
        tokio::time::sleep(ANSWER_TIME).await;
        while state.is_busy().await {
            tokio::time::sleep(IDLE_CHECK).await;
        }
        state.restart_waits.store(false, Ordering::SeqCst);
        if *state.closing.borrow() {
            return;
        }
        if let Err(error) = settings::check_and_restart(&state).await {
            eprintln!("warning: not restarted with the shared settings: {error:#}");
        }
    });
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ShareRequest {
    /// Whose settings count where the two differ, when they never agreed.
    prefer: Option<Prefer>,
}

/// Have this device and the device `id` agree on the settings they share.
/// `status` is `shared`; `differ` (with `differ`, what in: nothing changed,
/// and it takes a `prefer`); `off` when the user keeps them apart; or `old`
/// for an ano that cannot.
pub(super) async fn share(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
    Json(request): Json<ShareRequest>,
) -> Response {
    let _sharing = state.sharing.lock().await;
    let known = id.clone();
    let device = match devices::stored(&state, move |store, user| store.get(user, &known)).await {
        Ok(Some(device)) => device,
        Ok(None) => return devices::no_device(),
        Err(response) => return response,
    };
    if !device.share {
        return Json(json!({"status": "off"})).into_response();
    }
    // Again when the settings of either change in between.
    let mut restarts = false;
    for _ in 0..3 {
        match share_with(&state, &device, request.prefer, &mut restarts).await {
            Ok(Some(done)) => return Json(done).into_response(),
            Ok(None) => {}
            Err(response) => return response,
        }
    }
    error_response(
        StatusCode::CONFLICT,
        &format!("{} の設定が変わり続けています", device.name),
    )
}

/// `None` when the settings of this device or of `device` changed
/// meanwhile. Notes in `restarts` that the ano there starts again.
// The error is the response itself, made once per request.
#[allow(clippy::result_large_err)]
async fn share_with(
    state: &Arc<WebState>,
    device: &crate::infrastructure::devices::Device,
    prefer: Option<Prefer>,
    restarts: &mut bool,
) -> Result<Option<Value>, Response> {
    let failed = |status: StatusCode| {
        move |error: anyhow::Error| error_response(status, &format!("{error:#}"))
    };
    let ask = |method, body| state.devices.ask(device, method, "shared-settings", body);
    let (status, answer) = ask(Method::GET, None).await?;
    if matches!(
        status,
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
    ) {
        return Ok(Some(json!({"status": "old"})));
    }
    let mut there = understood(device, status, answer)?;
    let (id, url) = (device.id.clone(), device.address.url.clone());
    // What was agreed with an ano at another address may not be of this one.
    let agreed: Option<Items> =
        devices::stored(state, move |store, user| store.agreed(user, &id, &url)).await?;
    let here = on_files(state, |files| files.read())
        .await
        .map_err(failed(StatusCode::INTERNAL_SERVER_ERROR))?;
    let merged = match shared::merge(&here, &there.shared, agreed.as_ref(), prefer) {
        Ok(merged) => merged,
        Err(differ) => {
            let names: Vec<String> = differ
                .iter()
                .map(|key| described(key, &here.items))
                .collect();
            return Ok(Some(json!({"status": "differ", "differ": names})));
        }
    };
    let first = agreed.is_none();
    if !merged.there.is_empty() {
        let request = ChangeRequest {
            revision: there.revision,
            changes: merged.there,
            backup: first,
        };
        let (status, answer) = ask(Method::PUT, Some(json!(request))).await?;
        if status == StatusCode::CONFLICT {
            return Ok(None);
        }
        there = understood(device, status, answer)?;
        *restarts |= there.restarts;
    }
    let (changes, revision) = (merged.here, here.revision());
    let applied = on_files(state, move |files| files.apply(&revision, &changes, first))
        .await
        .map_err(failed(StatusCode::BAD_REQUEST))?;
    let Some(applied) = applied else {
        return Ok(None);
    };
    let changed = applied.changed;
    let now = applied.rest.map_err(|error| {
        let body = json!({"error": format!("{error:#}"), "changed_here": changed});
        (StatusCode::INTERNAL_SERVER_ERROR, Json(body)).into_response()
    })?;
    // Only once both have it: until then, the next time tries again.
    let agrees = shared::agreed(agreed.as_ref(), &now.shared.items, &there.shared.items);
    if agreed.as_ref() != Some(&agrees) {
        let (id, url) = (device.id.clone(), device.address.url.clone());
        devices::stored(state, move |store, user| {
            store.agree(user, &id, &url, &agrees)
        })
        .await?;
    }
    let keys_in_urls = on_files(state, |files| {
        shared::with_key_in_url(&files.state.config_path)
    })
    .await
    .map_err(failed(StatusCode::INTERNAL_SERVER_ERROR))?;
    Ok(Some(json!({
        "status": "shared",
        // This device's file changed, which takes a restart.
        "changed_here": changed,
        "restarts_there": *restarts,
        "unset_there": there.unset,
        "keys_in_urls": keys_in_urls,
        "own_there": shared::own_there(&now.shared, &there.shared),
    })))
}

/// The answer of `device`, or what to tell the page instead.
// The error is the response itself, made once per request.
#[allow(clippy::result_large_err)]
fn understood(
    device: &crate::infrastructure::devices::Device,
    status: StatusCode,
    answer: Value,
) -> Result<Answer, Response> {
    let refuse = |reason: String| {
        let error = format!("{} と設定を揃えられませんでした: {reason}", device.name);
        error_response(StatusCode::BAD_GATEWAY, &error)
    };
    if status != StatusCode::OK {
        let reason = answer["error"].as_str().map(str::to_string);
        return Err(refuse(reason.unwrap_or_else(|| status.to_string())));
    }
    serde_json::from_value(answer).map_err(|error| refuse(error.to_string()))
}

/// What the page calls `key`; a character by its name.
fn described(key: &str, items: &Items) -> String {
    match shared::split(key).as_slice() {
        [table, id, ..] if table == CHARACTERS => {
            let name = &items.get(&shared::key(&[CHARACTERS, id, "name"]));
            let name = name.and_then(Value::as_str).unwrap_or(id);
            format!("キャラクター「{name}」")
        }
        _ => shared::describe(key),
    }
}
