//! The user's other devices: registering them, and handing requests on to
//! the `ano web` there.
//!
//! A session on another device runs there as a whole: the agent, its tools,
//! and the conversation. So it goes on while this device sleeps, and what it
//! may do is up to the settings there. The page talks to its own server
//! only, which adds the token; the page never gets to see it.

use super::{error_response, WebState};
use crate::infrastructure::devices::{clean_name, Address, Device, DeviceStore};
use axum::{
    body::{Body, Bytes},
    extract::{Path, RawQuery, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};

/// A device in reach on the same network answers well within it; the page
/// waits for one that is off.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Looking whether a device is there.
const GREET_TIMEOUT: Duration = Duration::from_secs(10);
/// What only reads, which the page waits for to show something.
const READ_TIMEOUT: Duration = Duration::from_secs(20);
/// The longest a request takes, such as one that checks out a branch.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
/// An event stream silent for longer is dead: the server there says
/// something every 15 seconds.
const STREAM_SILENCE: Duration = Duration::from_secs(45);

/// What the server keeps to reach other devices.
pub(super) struct Devices {
    store: DeviceStore,
    http: reqwest::Client,
    /// For event streams, which last.
    streams: reqwest::Client,
}

impl Devices {
    pub(super) fn new(store: DeviceStore) -> anyhow::Result<Self> {
        // Never to where a device redirects: the token goes to it alone.
        let client = || {
            reqwest::Client::builder()
                .connect_timeout(CONNECT_TIMEOUT)
                .redirect(reqwest::redirect::Policy::none())
        };
        Ok(Self {
            store,
            http: client().timeout(REQUEST_TIMEOUT).build()?,
            streams: client().read_timeout(STREAM_SILENCE).build()?,
        })
    }

    /// Ask the server at `address` who it is: what its `/api/options` says.
    async fn greet(&self, address: &Address) -> Result<Value, String> {
        let request = self
            .http
            .get(format!("{}/api/options", address.url))
            .timeout(GREET_TIMEOUT);
        let host = address.host();
        let response = authorized(request, address)
            .send()
            .await
            .map_err(|error| unreachable_text(&host, &error))?;
        if response.status() == StatusCode::UNAUTHORIZED {
            return Err(refused_text(&host));
        }
        let options = match response.status() {
            StatusCode::OK => response.json::<Value>().await.unwrap_or_default(),
            _ => Value::Null,
        };
        if !options["instance"].is_string() {
            return Err(format!("{host} で動いているのは ano web ではありません"));
        }
        if options["can_choose_folders"] != true {
            return Err(format!(
                "{host} の ano が古く、ほかのデバイスから使えません。ano を更新してください"
            ));
        }
        Ok(options)
    }
}

impl Devices {
    /// What `device` answers to a request about `path` of its API.
    // The error is the response itself, made once per request.
    #[allow(clippy::result_large_err)]
    pub(super) async fn ask(
        &self,
        device: &Device,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value), Response> {
        let url = format!("{}/api/{path}", device.address.url);
        let request = self.http.request(method, url).timeout(READ_TIMEOUT);
        let mut request = authorized(request, &device.address);
        if let Some(body) = &body {
            request = request.json(body);
        }
        let unreachable =
            |error: reqwest::Error| unreachable_response(&unreachable_text(&device.name, &error));
        let answer = request.send().await.map_err(unreachable)?;
        if answer.status() == StatusCode::UNAUTHORIZED {
            return Err(unreachable_response(&refused_text(&device.name)));
        }
        let status = answer.status();
        let bytes = answer.bytes().await.map_err(unreachable)?;
        Ok((status, serde_json::from_slice(&bytes).unwrap_or_default()))
    }
}

fn authorized(request: reqwest::RequestBuilder, address: &Address) -> reqwest::RequestBuilder {
    match &address.token {
        Some(token) => request.bearer_auth(token),
        None => request,
    }
}

fn unreachable_text(name: &str, error: &reqwest::Error) -> String {
    // The error itself names only the URL.
    let mut reason = String::new();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        reason = format!("（{cause}）");
        source = cause.source();
    }
    if error.is_timeout() {
        reason = "（応答がありません）".into();
    }
    format!("{name} に接続できません。ano web が起動していて、同じネットワークから届くか確かめてください{reason}")
}

fn refused_text(name: &str) -> String {
    format!("{name} がトークンを受け付けません。ano web が表示した URL で登録し直してください")
}

/// A device as the page sees it: without its token.
fn shown(device: &Device) -> Value {
    json!({
        "id": device.id,
        "name": device.name,
        "url": device.address.url,
        "share": device.share,
    })
}

/// Do `work` on the store, which reads and writes files.
// The error is the response itself, made once per request.
#[allow(clippy::result_large_err)]
pub(super) async fn stored<T: Send + 'static>(
    state: &Arc<WebState>,
    work: impl FnOnce(&DeviceStore, &str) -> anyhow::Result<T> + Send + 'static,
) -> Result<T, Response> {
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || work(&state.devices.store, &state.user))
        .await
        .map_err(anyhow::Error::from)
        .flatten()
        .map_err(|error| error_response(StatusCode::INTERNAL_SERVER_ERROR, &format!("{error:#}")))
}

pub(super) fn no_device() -> Response {
    error_response(StatusCode::NOT_FOUND, "このデバイスは登録されていません")
}

pub(super) async fn list_devices(State(state): State<Arc<WebState>>) -> Response {
    match stored(&state, |store, user| store.list(user)).await {
        Ok(devices) => Json(devices.iter().map(shown).collect::<Vec<_>>()).into_response(),
        Err(response) => response,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NewDevice {
    /// As `ano web` prints it, with the token.
    url: String,
    /// What the device calls itself without one.
    name: Option<String>,
}

/// Register a device, once it answered.
pub(super) async fn add_device(
    State(state): State<Arc<WebState>>,
    Json(request): Json<NewDevice>,
) -> Response {
    let (address, options) = match checked(&state, &request.url, None).await {
        Ok(checked) => checked,
        Err(response) => return response,
    };
    let given = request.name.as_deref().and_then(clean_name);
    let renamed = given.is_some();
    let name = given
        .or_else(|| options["name"].as_str().and_then(clean_name))
        .unwrap_or_else(|| address.host());
    match stored(&state, move |store, user| {
        store.add(user, name, renamed, address)
    })
    .await
    {
        Ok(device) => (StatusCode::CREATED, Json(shown(&device))).into_response(),
        Err(response) => response,
    }
}

/// The address in `url`, with what the server there says of itself.
/// Without a token it is asked with that of `before`, when that is the same
/// server.
// The error is the response itself, made once per request.
#[allow(clippy::result_large_err)]
async fn checked(
    state: &WebState,
    url: &str,
    before: Option<&Address>,
) -> Result<(Address, Value), Response> {
    let refuse = |error: String| error_response(StatusCode::BAD_REQUEST, &error);
    let mut address = Address::parse(url).map_err(|error| refuse(format!("{error:#}")))?;
    if address.token.is_none() {
        address.token = before
            .filter(|before| before.url == address.url)
            .and_then(|before| before.token.clone());
    }
    let options = state.devices.greet(&address).await.map_err(refuse)?;
    if options["instance"] == state.instance.as_str() {
        return Err(refuse(
            "これはこのデバイスの ano です。別のデバイスの URL を入力してください".into(),
        ));
    }
    Ok((address, options))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeviceChange {
    name: Option<String>,
    url: Option<String>,
    /// Whether to share the settings with it.
    share: Option<bool>,
}

/// Rename a device, or give it another address, once that answered.
pub(super) async fn change_device(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
    Json(change): Json<DeviceChange>,
) -> Response {
    let name = match change.name.as_deref().map(clean_name) {
        Some(None) => {
            return error_response(StatusCode::BAD_REQUEST, "デバイスの名前を入力してください")
        }
        name => name.flatten(),
    };
    let address = match &change.url {
        Some(url) => {
            let known = id.clone();
            let device = match stored(&state, move |store, user| store.get(user, &known)).await {
                Ok(Some(device)) => device,
                Ok(None) => return no_device(),
                Err(response) => return response,
            };
            match checked(&state, url, Some(&device.address)).await {
                Ok((address, _)) => Some(address),
                Err(response) => return response,
            }
        }
        None => None,
    };
    match stored(&state, move |store, user| {
        store.change(user, &id, name, address, change.share)
    })
    .await
    {
        Ok(Some(device)) => Json(shown(&device)).into_response(),
        Ok(None) => no_device(),
        Err(response) => response,
    }
}

/// Forget a device. Its sessions stay there.
pub(super) async fn remove_device(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
) -> Response {
    match stored(&state, move |store, user| store.remove(user, &id)).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => no_device(),
        Err(response) => response,
    }
}

/// What may be asked of another device: choosing where to work, and the
/// sessions. Not its settings, nor the devices it knows itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asked {
    Answer,
    Events,
}

fn asked(method: &Method, segments: &[&str]) -> Option<Asked> {
    let (get, post, delete) = (
        method == Method::GET,
        method == Method::POST,
        method == Method::DELETE,
    );
    let allowed = match segments {
        ["options" | "branches"] => get,
        ["folders" | "sessions"] => get || post,
        ["sessions", _] => get || delete,
        ["sessions", _, "events"] => return get.then_some(Asked::Events),
        ["sessions", _, "messages" | "cancel" | "preset" | "rewind" | "fork"] => post,
        ["sessions", _, "approvals", _] => post,
        _ => false,
    };
    allowed.then_some(Asked::Answer)
}

/// Hand a request on to the device `id`, and its answer back.
pub(super) async fn forward(
    State(state): State<Arc<WebState>>,
    Path((id, path)): Path<(String, String)>,
    method: Method,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let segments: Vec<&str> = path.split('/').collect();
    let plain = |segment: &&str| !matches!(*segment, "" | "." | "..");
    let Some(asked) = asked(&method, &segments).filter(|_| segments.iter().all(plain)) else {
        return error_response(
            StatusCode::NOT_FOUND,
            "this cannot be asked of another device",
        );
    };
    let device = match stored(&state, move |store, user| store.get(user, &id)).await {
        Ok(Some(device)) => device,
        Ok(None) => return no_device(),
        Err(response) => return response,
    };
    let Ok(mut url) = reqwest::Url::parse(&format!("{}/api", device.address.url)) else {
        return no_device();
    };
    // Encoded again, so an id cannot name another path there.
    if let Ok(mut path) = url.path_segments_mut() {
        path.extend(&segments);
    }
    url.set_query(query.as_deref());
    let devices = &state.devices;
    let client = match asked {
        Asked::Answer => &devices.http,
        Asked::Events => &devices.streams,
    };
    let reads = method == Method::GET && asked == Asked::Answer;
    let mut request = authorized(client.request(method, url), &device.address);
    if reads {
        request = request.timeout(READ_TIMEOUT);
    }
    for name in [header::CONTENT_TYPE.as_str(), "last-event-id"] {
        if let Some(value) = headers.get(name) {
            request = request.header(name, value);
        }
    }
    if !body.is_empty() {
        request = request.body(body);
    }
    let answer = match request.send().await {
        // Not as this server's own 401, which has the page sign in again.
        Ok(answer) if answer.status() == StatusCode::UNAUTHORIZED => {
            Err(refused_text(&device.name))
        }
        Ok(answer) => Ok(answer),
        Err(error) => Err(unreachable_text(&device.name, &error)),
    };
    match (asked, answer) {
        (Asked::Answer, Ok(answer)) => {
            let status = answer.status();
            match answer.bytes().await {
                Ok(bytes) if bytes.is_empty() => status.into_response(),
                // Whatever it says it is: nothing from there is a page here.
                Ok(bytes) => {
                    (status, [(header::CONTENT_TYPE, "application/json")], bytes).into_response()
                }
                Err(error) => unreachable_response(&unreachable_text(&device.name, &error)),
            }
        }
        (Asked::Answer, Err(error)) => unreachable_response(&error),
        (Asked::Events, Ok(answer)) if answer.status() == StatusCode::OK => {
            let first = event(&json!({"type": "device_reachable"}));
            let events = answer
                .bytes_stream()
                // Cut off, it ends, and the page follows again.
                .take_while(|bytes| std::future::ready(bytes.is_ok()))
                .take_until(state.closed());
            event_stream(Body::from_stream(
                futures::stream::iter([Ok(Bytes::from(first))]).chain(events),
            ))
        }
        // The session is gone.
        (Asked::Events, Ok(answer)) if answer.status() == StatusCode::NOT_FOUND => {
            answer.status().into_response()
        }
        // A stream that ends at once: the page tries again, and goes on after
        // the last event it has once the device is back.
        (Asked::Events, answer) => {
            let error = answer.map_or_else(
                |error| error,
                // Such as a proxy before an ano that does not run.
                |answer| format!("{} が {} を返しました", device.name, answer.status()),
            );
            event_stream(Body::from(format!(
                "retry: 5000\n{}",
                event(&json!({"type": "device_unreachable", "error": error}))
            )))
        }
    }
}

/// `data` as a server-sent event. JSON holds no line break.
fn event(data: &Value) -> String {
    format!("data: {data}\n\n")
}

pub(super) fn event_stream(body: Body) -> Response {
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

fn unreachable_response(error: &str) -> Response {
    (
        StatusCode::BAD_GATEWAY,
        Json(json!({"error": error, "unreachable": true})),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sessions_and_where_they_work_are_asked_of_a_device() {
        let asks =
            |method: Method, path: &str| asked(&method, &path.split('/').collect::<Vec<_>>());
        for path in ["options", "folders", "branches", "sessions", "sessions/a"] {
            assert_eq!(asks(Method::GET, path), Some(Asked::Answer), "{path}");
        }
        assert_eq!(asks(Method::GET, "sessions/a/events"), Some(Asked::Events));
        for path in ["folders", "sessions", "sessions/a/approvals/b"] {
            assert_eq!(asks(Method::POST, path), Some(Asked::Answer), "{path}");
        }
        for (method, path) in [
            (Method::GET, "settings"),
            (Method::PUT, "settings"),
            (Method::POST, "restart"),
            (Method::POST, "mcp/tools"),
            (Method::GET, "devices"),
            (Method::GET, "devices/a/api/sessions"),
            (Method::POST, "options"),
            (Method::DELETE, "folders"),
            (Method::PUT, "sessions/a"),
            (Method::GET, "sessions/a/other"),
        ] {
            assert_eq!(asks(method, path), None, "{path}");
        }
    }
}
