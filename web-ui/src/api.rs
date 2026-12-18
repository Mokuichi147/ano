//! The server's JSON API: `fetch` in the browser, and in the iOS app the ano
//! inside it (`platform::fetch`).

use crate::platform;
use serde_json::Value;

pub async fn get(path: &str) -> Result<Value, String> {
    request("GET", path, None).await.map_err(|(error, _)| error)
}

pub async fn post(path: &str, body: &Value) -> Result<Value, String> {
    request("POST", path, Some(body))
        .await
        .map_err(|(error, _)| error)
}

/// Like [`post`], with the body of a failed response, which may say more
/// than its `error`.
pub async fn post_detailed(path: &str, body: &Value) -> Result<Value, (String, Value)> {
    request("POST", path, Some(body)).await
}

/// A `PUT`, with the body of a failed response like [`post_detailed`].
pub async fn put_detailed(path: &str, body: &Value) -> Result<Value, (String, Value)> {
    request("PUT", path, Some(body)).await
}

pub async fn delete(path: &str) -> Result<Value, String> {
    request("DELETE", path, None)
        .await
        .map_err(|(error, _)| error)
}

/// The JSON of the response, `null` when it has none. A failure carries the
/// server's `error` and the body of the response.
async fn request(method: &str, path: &str, body: Option<&Value>) -> Result<Value, (String, Value)> {
    let (status, text) = platform::fetch(method, path, body.map(Value::to_string))
        .await
        .map_err(|error| (error, Value::Null))?;
    let value = if text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).unwrap_or(Value::Null)
    };
    if (200..300).contains(&status) {
        return Ok(value);
    }
    if status == 401 {
        platform::unauthorized();
    }
    let error = value["error"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| format!("HTTP {status}"));
    Err((error, value))
}
