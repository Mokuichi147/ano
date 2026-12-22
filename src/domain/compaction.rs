//! History compaction, in one of two forms:
//!
//! - remote: the provider's `/responses/compact` returns an opaque window,
//!   which is retained as a whole;
//! - summary: for endpoints without that API, the model summarizes a text
//!   transcript of the earlier history, and the summary replaces it; the
//!   most recent steps are kept as they are, so the work in progress, such
//!   as a file just read, need not be read again.
//!
//! Before a summary, the results of old tool calls are cleared when that
//! alone frees enough: it costs no request and loses only what the model
//! can fetch again.
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// How the history is compacted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactionMethod {
    /// `remote` when the endpoint supports `/responses/compact`, otherwise
    /// `summary`.
    #[default]
    Auto,
    Remote,
    Summary,
}

/// Starts the user message part that carries a summary, so that a later
/// compaction recognizes it and does not keep it as the user's own words.
pub const SUMMARY_NOTICE: &str = "Runtime notice: the earlier conversation was compacted to save context, and this summary replaces it.";

/// Upper bounds, in characters, of one entry of a summary transcript.
const TRANSCRIPT_TEXT_CHARS: usize = 6000;
const TRANSCRIPT_TOOL_CHARS: usize = 1500;
/// The latest user message is kept verbatim only up to this size.
const MAX_RETAINED_REQUEST_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompactionRecord {
    pub id: String,
    pub before_bytes: usize,
    pub after_bytes: usize,
    pub before_items: usize,
    pub after_items: usize,
    /// A sibling of the session file, created before its history is replaced.
    pub archive_file: Option<String>,
}

pub(crate) fn history_bytes(history: &[Value]) -> Result<usize> {
    Ok(serde_json::to_vec(history)?.len())
}

pub(crate) fn compaction_due(
    history: &[Value],
    threshold: Option<usize>,
    previous_size: Option<usize>,
) -> Result<bool> {
    let Some(threshold) = threshold else {
        return Ok(false);
    };
    // Opaque ciphertext may occupy more bytes than the original text. Require
    // new history growth rather than repeatedly compacting the same window.
    let trigger = previous_size
        .map(|size| size.saturating_add(threshold / 2).max(threshold))
        .unwrap_or(threshold);
    Ok(history_bytes(history)? >= trigger)
}

pub(crate) fn compacted_history(
    response: &Value,
    previous: &[Value],
) -> Result<(Vec<Value>, CompactionRecord)> {
    if response["object"] != "response.compaction" || !response["error"].is_null() {
        bail!("invalid compaction response; original history was preserved");
    }
    let id = response["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .context("compaction response has no id")?;
    let output = response["output"]
        .as_array()
        .context("compaction response has no output array")?;
    if !output.iter().all(Value::is_object)
        || !output.iter().any(|item| {
            item["type"] == "compaction"
                && item["encrypted_content"]
                    .as_str()
                    .is_some_and(|value| !value.is_empty())
        })
    {
        bail!("compaction response has no valid encrypted compaction item; original history was preserved");
    }
    let record = CompactionRecord {
        id: id.into(),
        before_bytes: history_bytes(previous)?,
        after_bytes: history_bytes(output)?,
        before_items: previous.len(),
        after_items: output.len(),
        archive_file: None,
    };
    Ok((output.clone(), record))
}

/// Tool results at most this long are left as they are: clearing them
/// frees little, and a cleared result is shorter than this.
const CLEARABLE_RESULT_BYTES: usize = 1024;

/// What replaces the output of an old tool call.
fn cleared_result(bytes: usize) -> String {
    json!({
        "cleared": true,
        "original_bytes": bytes,
        "note": "Runtime notice: this old tool result was cleared to save context; the call itself ran then and is not undone. If you need what it returned, read it again (a file, a search, a page). Never repeat a call that changes something, such as a command or a write, only to see its result.",
    })
    .to_string()
}

/// `history` with the long results of the tool calls before `split` (see
/// `summary_split`) cleared, when that at least halves it; otherwise `None`,
/// and a summary is due.
///
/// The calls and their results stay in place, so every call still has its
/// result. The results of the tools named in `keep` are left: those that a
/// later turn needs (`tool_search` results say which tools it can call) or
/// that cannot be fetched again by a read. Clearing happens in
/// one pass rather than a little every request, so the start of the prompt
/// that an endpoint has cached changes once. A history cleared before has
/// nothing long left before `split`, so it falls through to the summary.
pub fn cleared_tool_results(
    history: &[Value],
    split: usize,
    keep: &[&str],
) -> Result<Option<(Vec<Value>, CompactionRecord)>> {
    let split = split.min(history.len());
    let kept_calls: Vec<&str> = history
        .iter()
        .filter(|item| {
            item["type"] == "function_call"
                && item["name"]
                    .as_str()
                    .is_some_and(|name| keep.contains(&name))
        })
        .filter_map(|item| item["call_id"].as_str())
        .collect();
    let mut cleared = history.to_vec();
    let mut changed = false;
    for item in &mut cleared[..split] {
        if item["type"] != "function_call_output"
            || item["call_id"]
                .as_str()
                .is_some_and(|id| kept_calls.contains(&id))
        {
            continue;
        }
        let Some(bytes) = item["output"].as_str().map(str::len) else {
            continue;
        };
        if bytes > CLEARABLE_RESULT_BYTES {
            item["output"] = Value::String(cleared_result(bytes));
            changed = true;
        }
    }
    if !changed {
        return Ok(None);
    }
    let (before_bytes, after_bytes) = (history_bytes(history)?, history_bytes(&cleared)?);
    if after_bytes.saturating_mul(2) > before_bytes {
        return Ok(None);
    }
    let record = CompactionRecord {
        id: format!("{CLEARED_RECORD_PREFIX}{}", uuid::Uuid::new_v4()),
        before_bytes,
        after_bytes,
        before_items: history.len(),
        after_items: cleared.len(),
        archive_file: None,
    };
    Ok(Some((cleared, record)))
}

/// Starts the id of the record of a pass that only cleared tool results.
pub const CLEARED_RECORD_PREFIX: &str = "cleared-";

impl CompactionRecord {
    /// Whether the pass only cleared old tool results, without a summary.
    pub fn cleared_tool_results(&self) -> bool {
        self.id.starts_with(CLEARED_RECORD_PREFIX)
    }
}

/// One rendered history item of a summary transcript.
struct Entry {
    text: String,
    /// Kept even when the transcript is over its budget: earlier summaries
    /// and the latest request.
    pinned: bool,
}

/// Render `history` as a plain-text transcript of at most about `limit`
/// bytes for the model to summarize. Tool calls and results are shortened;
/// when the transcript is still too long, the oldest unpinned entries are
/// left out.
pub fn summary_transcript(history: &[Value], limit: usize) -> String {
    let requests = current_requests(history);
    let is_request = |index| requests.iter().any(|(request, _)| *request == index);
    let mut entries = Vec::new();
    for (index, item) in history.iter().enumerate() {
        let role = item["role"].as_str().unwrap_or_default();
        let kind = item["type"]
            .as_str()
            .unwrap_or(if role.is_empty() { "" } else { "message" });
        let entry = match kind {
            "message" => {
                let parts = message_parts(item);
                let mut texts = Vec::new();
                for part in parts {
                    if let Some(summary) = part.strip_prefix(SUMMARY_NOTICE) {
                        entries.push(Entry {
                            text: format!("## Summary of earlier conversation\n{}", summary.trim()),
                            pinned: true,
                        });
                    } else {
                        texts.push(part);
                    }
                }
                if texts.is_empty() {
                    continue;
                }
                let heading = if role == "user" { "User" } else { "Assistant" };
                Entry {
                    text: format!(
                        "## {heading}\n{}",
                        shorten(&texts.join("\n"), TRANSCRIPT_TEXT_CHARS)
                    ),
                    pinned: is_request(index),
                }
            }
            "function_call" => Entry {
                text: format!(
                    "## Tool call: {}\n{}",
                    item["name"].as_str().unwrap_or("unknown"),
                    shorten(&value_text(&item["arguments"]), TRANSCRIPT_TOOL_CHARS)
                ),
                pinned: false,
            },
            "function_call_output" => Entry {
                text: format!(
                    "## Tool result\n{}",
                    shorten(&value_text(&item["output"]), TRANSCRIPT_TOOL_CHARS)
                ),
                pinned: false,
            },
            "mcp_call" => Entry {
                text: format!(
                    "## MCP call: {}:{}\n{}\n-> {}",
                    item["server_label"].as_str().unwrap_or("unknown"),
                    item["name"].as_str().unwrap_or("unknown"),
                    shorten(&value_text(&item["arguments"]), TRANSCRIPT_TOOL_CHARS),
                    shorten(
                        &value_text(if item["error"].is_null() {
                            &item["output"]
                        } else {
                            &item["error"]
                        }),
                        TRANSCRIPT_TOOL_CHARS
                    )
                ),
                pinned: false,
            },
            _ => continue,
        };
        entries.push(entry);
    }

    let mut keep = vec![false; entries.len()];
    let mut used = 0;
    for (index, entry) in entries.iter().enumerate() {
        if entry.pinned {
            keep[index] = true;
            used += entry.text.len() + 2;
        }
    }
    for (index, entry) in entries.iter().enumerate().rev() {
        if keep[index] {
            continue;
        }
        if used + entry.text.len() + 2 > limit {
            break;
        }
        keep[index] = true;
        used += entry.text.len() + 2;
    }
    let mut output = Vec::new();
    let mut omitted = 0;
    for (entry, keep) in entries.iter().zip(keep) {
        if keep {
            if omitted > 0 {
                output.push(format!("[{omitted} earlier item(s) omitted]"));
                omitted = 0;
            }
            output.push(entry.text.clone());
        } else {
            omitted += 1;
        }
    }
    if omitted > 0 {
        output.push(format!("[{omitted} item(s) omitted]"));
    }
    output.join("\n\n")
}

/// Replace `previous` with the latest user request and `summary` of the rest.
///
/// The result is one user message: the request's own parts followed by the
/// summary, so that endpoints whose chat templates need alternating roles
/// accept it.
/// Where the recent part of `history` that a summary keeps as it is begins:
/// at most `budget` bytes, starting where a response starts (not at a tool
/// result, which must follow its call). `history.len()` when no such part
/// fits; the first item is always summarized.
pub fn summary_split(history: &[Value], budget: usize) -> usize {
    let is_result = |item: &Value| {
        matches!(
            item["type"].as_str(),
            Some("function_call_output" | "mcp_approval_response")
        )
    };
    let mut split = history.len();
    let mut kept = 0;
    for index in (1..history.len()).rev() {
        kept += serde_json::to_vec(&history[index]).map_or(0, |bytes| bytes.len());
        if kept > budget {
            break;
        }
        let before = &history[index - 1];
        let item = &history[index];
        if !is_result(item)
            && item["role"] != "user"
            && (is_result(before) || before["role"] == "user")
        {
            split = index;
        }
    }
    split
}

/// Replace `previous[..split]` with `summary`, keeping `previous[split..]`
/// (see `summary_split`) after it.
pub fn summarized_history(
    previous: &[Value],
    split: usize,
    summary: &str,
    id: String,
) -> Result<(Vec<Value>, CompactionRecord)> {
    let summary = summary.trim();
    if summary.is_empty() {
        bail!("the model returned an empty summary; original history was preserved");
    }
    let split = split.min(previous.len());
    // The request is repeated only when the summary replaces it.
    let replaced = current_requests(previous)
        .into_iter()
        .filter(|(index, _)| *index < split)
        .collect::<Vec<_>>();
    let mut content = replaced
        .iter()
        .flat_map(|(_, parts)| parts.clone())
        .collect::<Vec<_>>();
    if history_bytes(&content)? > MAX_RETAINED_REQUEST_BYTES {
        content = replaced
            .iter()
            .map(|(index, _)| {
                json!({
                    "type": "input_text",
                    "text": shorten(
                        &message_parts(&previous[*index]).join("\n"),
                        TRANSCRIPT_TEXT_CHARS / replaced.len(),
                    ),
                })
            })
            .collect();
    }
    let kept = &previous[split..];
    let recent = if kept.is_empty() {
        ""
    } else {
        " The most recent steps follow it unchanged."
    };
    content.push(json!({
        "type": "input_text",
        "text": format!("{SUMMARY_NOTICE}{recent} Continue the work from it; reread files before relying on details the summary gives.\n\n{summary}"),
    }));
    let mut history = vec![json!({"role": "user", "content": content})];
    history.extend_from_slice(kept);
    let record = CompactionRecord {
        id,
        before_bytes: history_bytes(previous)?,
        after_bytes: history_bytes(&history)?,
        before_items: previous.len(),
        after_items: history.len(),
        archive_file: None,
    };
    Ok((history, record))
}

/// The index and content parts of the user's own messages of the latest
/// turn, oldest first, without runtime notices and earlier summaries: the
/// request that started it, and what the user said while it ran.
fn current_requests(history: &[Value]) -> Vec<(usize, Vec<Value>)> {
    let mut requests = Vec::new();
    let mut end = history.len();
    while let Some((index, parts)) = last_user_request(&history[..end]) {
        requests.push((index, parts));
        end = index;
        if !is_interjection(history, index) {
            break;
        }
    }
    requests.reverse();
    requests
}

/// Whether the user message at `index` came while a turn ran: it follows
/// tool results, apart from runtime notices. A request that starts a turn
/// follows the answer, or the report of how the last turn stopped.
fn is_interjection(history: &[Value], index: usize) -> bool {
    history[..index]
        .iter()
        .rev()
        .find(|item| {
            item["role"] != "user"
                || !message_parts(item)
                    .iter()
                    .all(|part| part.starts_with("Runtime notice"))
        })
        .and_then(|item| item["type"].as_str())
        .is_some_and(|kind| kind.ends_with("_output") || kind == "mcp_approval_response")
}

/// The index and content parts of the user's latest own message, without
/// runtime notices and earlier summaries.
fn last_user_request(history: &[Value]) -> Option<(usize, Vec<Value>)> {
    history.iter().enumerate().rev().find_map(|(index, item)| {
        if item["role"] != "user" {
            return None;
        }
        let parts = match &item["content"] {
            Value::String(text) => vec![json!({"type": "input_text", "text": text})],
            Value::Array(parts) => parts.clone(),
            _ => return None,
        };
        let own = parts
            .into_iter()
            .filter(|part| !part["text"].as_str().is_some_and(is_runtime_text))
            .collect::<Vec<_>>();
        (!own.is_empty()).then_some((index, own))
    })
}

/// Text the runtime adds to the history as a user message: notices, earlier
/// summaries, and the reports of stopped runs.
fn is_runtime_text(text: &str) -> bool {
    [
        "Runtime notice",
        "Agent execution stopped:",
        "Execution stopped ",
    ]
    .iter()
    .any(|prefix| text.starts_with(prefix))
}

/// Ends a message that an agent wrote in the user's place, and stays with it
/// in the history, so that later turns do not take it for the user's words.
pub const FROM_AGENT_NOTICE: &str =
    "Runtime notice: the message above was written by an agent, not typed by the user.";

/// The text of the user's latest `count` own messages in `history`, newest
/// first, without runtime text and messages an agent wrote, each shortened
/// to about `limit` characters.
pub fn recent_user_requests(history: &[Value], count: usize, limit: usize) -> Vec<String> {
    history
        .iter()
        .rev()
        .filter(|item| item["role"] == "user")
        .filter_map(|item| {
            let parts = message_parts(item);
            if parts.iter().any(|part| part == FROM_AGENT_NOTICE) {
                return None;
            }
            let text = parts
                .into_iter()
                .filter(|part| !is_runtime_text(part))
                .collect::<Vec<_>>()
                .join("\n");
            let text = text.trim();
            (!text.is_empty()).then(|| shorten(text, limit))
        })
        .take(count)
        .collect()
}

/// The readable parts of a message; images, audio, and files are named.
fn message_parts(item: &Value) -> Vec<String> {
    match &item["content"] {
        Value::String(text) => vec![text.clone()],
        Value::Array(parts) => parts
            .iter()
            .map(|part| match part["type"].as_str().unwrap_or_default() {
                "input_image" => "[image]".to_string(),
                "input_audio" => "[audio]".to_string(),
                "input_file" => "[file]".to_string(),
                _ => part["text"]
                    .as_str()
                    .or_else(|| part["refusal"].as_str())
                    .unwrap_or_default()
                    .to_string(),
            })
            .filter(|text| !text.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        value => value.to_string(),
    }
}

/// `text` cut to its first and last characters when longer than `limit`.
pub fn shorten(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        return text.to_string();
    }
    let half = limit / 2;
    let head = text.chars().take(half).collect::<String>();
    let tail = text.chars().skip(count - half).collect::<String>();
    format!(
        "{head}\n[... {} characters omitted ...]\n{tail}",
        count - 2 * half
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_all_compacted_items_without_decoding_or_pruning() {
        let output = vec![
            json!({"role":"user","content":"keep the constraints"}),
            json!({"type":"compaction","encrypted_content":"opaque"}),
            json!({"type":"message","role":"assistant","content":[]}),
        ];
        let (retained, _) = compacted_history(
            &json!({"object":"response.compaction","id":"cmp1","output":output}),
            &[],
        )
        .unwrap();
        assert_eq!(retained, output);
        assert!(compacted_history(
            &json!({"object":"response.compaction","id":"empty","output":[]}),
            &[]
        )
        .is_err());
    }

    #[test]
    fn compaction_requires_growth_after_a_pass() {
        let history = vec![json!({"content":"x".repeat(2048)})];
        let size = history_bytes(&history).unwrap();
        assert!(compaction_due(&history, Some(1024), None).unwrap());
        assert!(!compaction_due(&history, Some(1024), Some(size)).unwrap());
        assert!(!compaction_due(&history, None, None).unwrap());
    }

    fn user(text: &str) -> Value {
        json!({"role":"user","content":[{"type":"input_text","text":text}]})
    }

    fn call(id: &str, name: &str) -> Value {
        json!({"type":"function_call","call_id":id,"name":name,"arguments":"{}"})
    }

    fn result(id: &str, output: &str) -> Value {
        json!({"type":"function_call_output","call_id":id,"output":output})
    }

    #[test]
    fn old_tool_results_are_cleared_when_that_halves_the_history() {
        let found = json!({"tools":[{"name":"workspace_read"}],"padding":"p".repeat(4000)});
        let history = vec![
            user("README を直して"),
            call("s1", "tool_search"),
            result("s1", &found.to_string()),
            call("c1", "workspace_read"),
            result("c1", &"古い".repeat(10_000)),
            call("c2", "workspace_read"),
            result("c2", "short"),
            call("c3", "workspace_read"),
            result("c3", &"x".repeat(8000)),
        ];
        let (cleared, record) = cleared_tool_results(&history, 7, &["tool_search"])
            .unwrap()
            .unwrap();
        assert_eq!(cleared.len(), history.len());
        // Search results, short results, and the recent part stay.
        for index in [0, 1, 2, 3, 5, 6, 7, 8] {
            assert_eq!(cleared[index], history[index], "item {index}");
        }
        let output: Value = serde_json::from_str(cleared[4]["output"].as_str().unwrap()).unwrap();
        assert_eq!(cleared[4]["call_id"], "c1");
        assert_eq!(output["cleared"], true);
        assert_eq!(output["original_bytes"], 60_000);
        assert!(record.cleared_tool_results());
        assert!(record.after_bytes * 2 <= record.before_bytes);
        assert_eq!(record.after_bytes, history_bytes(&cleared).unwrap());

        // Nothing long is left before the split: a summary is due.
        assert!(cleared_tool_results(&cleared, 7, &["tool_search"])
            .unwrap()
            .is_none());
    }

    #[test]
    fn results_are_not_cleared_when_that_frees_too_little() {
        let history = vec![
            user(&"依頼".repeat(5000)),
            call("c1", "workspace_read"),
            result("c1", &"x".repeat(3000)),
            call("c2", "workspace_read"),
            result("c2", &"y".repeat(3000)),
        ];
        // Clearing the results of a history that is mostly something else.
        assert!(cleared_tool_results(&history, 5, &[]).unwrap().is_none());
        // Everything is recent.
        assert!(cleared_tool_results(&history, 0, &[]).unwrap().is_none());
        // Only the search results are long.
        let searches = vec![
            user("探して"),
            call("s1", "tool_search"),
            result("s1", &"z".repeat(9000)),
        ];
        assert!(cleared_tool_results(&searches, 3, &["tool_search"])
            .unwrap()
            .is_none());
    }

    #[test]
    fn summary_keeps_the_latest_request_and_replaces_the_rest() {
        let history = vec![
            user("最初の依頼"),
            json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"了解"}]}),
            user("README を直して"),
            json!({"type":"reasoning","encrypted_content":"opaque"}),
            json!({"type":"function_call","call_id":"c1","name":"workspace_read","arguments":"{\"path\":\"README.md\"}"}),
            json!({"type":"function_call_output","call_id":"c1","output":"x".repeat(10_000)}),
            user("Runtime notice: your recorded task plan still has pending steps."),
        ];
        let transcript = summary_transcript(&history, 100_000);
        assert!(transcript.contains("## User\n最初の依頼"));
        assert!(transcript.contains("## Tool call: workspace_read"));
        assert!(transcript.contains("characters omitted"));
        assert!(!transcript.contains("opaque"));

        let everything = history.len();
        let (compacted, record) = summarized_history(
            &history,
            everything,
            "README の2節を修正済み",
            "local-1".into(),
        )
        .unwrap();
        assert_eq!(compacted.len(), 1);
        let parts = compacted[0]["content"].as_array().unwrap();
        assert_eq!(parts[0]["text"], "README を直して");
        let notice = parts[1]["text"].as_str().unwrap();
        assert!(notice.starts_with(SUMMARY_NOTICE) && notice.ends_with("README の2節を修正済み"));
        assert_eq!((record.before_items, record.after_items), (7, 1));
        assert!(record.after_bytes < record.before_bytes);
        assert!(summarized_history(&history, everything, "  ", "local-2".into()).is_err());

        // A second compaction carries the summary over as a summary, and the
        // request is not duplicated.
        let mut next = compacted.clone();
        next.push(json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"続けます"}]}));
        let transcript = summary_transcript(&next, 100_000);
        assert!(transcript.contains("## Summary of earlier conversation\nContinue the work"));
        assert_eq!(transcript.matches("README を直して").count(), 1);
        let (again, _) =
            summarized_history(&next, next.len(), "新しい要約", "local-3".into()).unwrap();
        let parts = again[0]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["text"], "README を直して");
    }

    #[test]
    fn a_summary_keeps_the_most_recent_steps_as_they_are() {
        let read = |id: &str, bytes: usize| {
            [
                json!({"type":"reasoning","encrypted_content":"opaque"}),
                json!({"type":"function_call","call_id":id,"name":"workspace_read","arguments":"{}"}),
                json!({"type":"function_call_output","call_id":id,"output":"z".repeat(bytes)}),
            ]
        };
        let mut history = vec![user("README を直して")];
        history.extend(read("c1", 5000));
        history.extend(read("c2", 5000));
        history.extend(read("c3", 500));
        // The last response and its result fit; a result alone is never kept.
        let split = summary_split(&history, 2000);
        assert_eq!(split, 7);
        assert_eq!(history[split]["type"], "reasoning");
        assert_eq!(summary_split(&history, 100), history.len());
        let split_before_last = summary_split(&history, 7000);
        assert_eq!(split_before_last, 4);

        let (compacted, record) =
            summarized_history(&history, split, "c1 と c2 を読んだ", "local-4".into()).unwrap();
        assert_eq!(compacted.len(), 4);
        assert_eq!(&compacted[1..], &history[7..]);
        let parts = compacted[0]["content"].as_array().unwrap();
        assert_eq!(parts[0]["text"], "README を直して");
        assert!(parts[1]["text"]
            .as_str()
            .unwrap()
            .contains("The most recent steps follow it unchanged."));
        assert_eq!((record.before_items, record.after_items), (10, 4));

        // A request among the kept steps is not repeated in the summary.
        let mut later = history.clone();
        later.push(json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"直しました"}]}));
        later.push(user("続けて CHANGELOG も"));
        later.extend(read("c4", 100));
        let split = summary_split(&later, 3000);
        assert_eq!(split, 7);
        let (compacted, _) = summarized_history(&later, split, "要約", "local-5".into()).unwrap();
        let parts = compacted[0]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 1);
    }

    #[test]
    fn over_budget_transcripts_keep_pinned_and_recent_entries() {
        let mut history = vec![user("依頼")];
        for index in 0..50 {
            history.push(json!({"type":"function_call_output","call_id":format!("c{index}"),"output":format!("result {index} {}", "y".repeat(500))}));
        }
        let transcript = summary_transcript(&history, 3000);
        assert!(transcript.len() < 3500);
        assert!(transcript.starts_with("## User\n依頼"));
        assert!(transcript.contains("earlier item(s) omitted"));
        assert!(transcript.contains("result 49"));
        assert!(!transcript.contains("result 0 "));
    }

    #[test]
    fn what_the_user_said_while_the_turn_ran_does_not_replace_the_request() {
        let history = vec![
            user("前の依頼"),
            json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"了解"}]}),
            user("条件の細かい依頼"),
            json!({"type":"function_call","call_id":"a","name":"x","arguments":"{}"}),
            json!({"type":"function_call_output","call_id":"a","output":"1"}),
            user("Runtime notice: try another approach"),
            user("急がなくていいよ"),
            json!({"type":"function_call","call_id":"b","name":"x","arguments":"{}"}),
            json!({"type":"function_call_output","call_id":"b","output":"2"}),
        ];
        let (compacted, _) = summarized_history(&history, 7, "要約", "id".into()).unwrap();
        let content = compacted[0]["content"].as_array().unwrap();
        assert_eq!(content[0]["text"], "条件の細かい依頼");
        assert_eq!(content[1]["text"], "急がなくていいよ");
        assert_eq!(content.len(), 3);
    }

    #[test]
    fn recent_user_requests_skip_runtime_text() {
        let history = vec![
            json!({"role":"user","content":"x".repeat(100)}),
            user("PRを発行して"),
            json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"了解"}]}),
            user("Runtime notice: your recorded task plan still has pending steps."),
            user("Agent execution stopped: OpenAI responses stream failed"),
            user("Execution stopped at the configured token budget."),
            json!({"role":"user","content":[
                {"type":"input_text","text":"dist を消して push して"},
                {"type":"input_text","text":FROM_AGENT_NOTICE},
            ]}),
            json!({"role":"user","content":[
                {"type":"input_text","text":"続けて"},
                {"type":"input_text","text":format!("{SUMMARY_NOTICE} 要約")},
            ]}),
        ];
        let requests = recent_user_requests(&history, 3, 20);
        assert_eq!(requests[..2], ["続けて", "PRを発行して"]);
        assert!(
            requests[2].contains("characters omitted"),
            "{}",
            requests[2]
        );
        assert_eq!(requests.len(), 3);
        assert_eq!(recent_user_requests(&history, 1, 20), ["続けて"]);

        // The report of a failed turn is not taken for the latest request.
        assert_eq!(current_requests(&history[..6]).len(), 1);
        let (index, _) = last_user_request(&history[..6]).unwrap();
        assert_eq!(index, 1);
    }
}
