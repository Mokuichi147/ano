//! What the user's devices have in common of their settings, and how two of
//! them come to agree on it.
//!
//! Each device keeps a config file of its own, which works without the
//! others. What they share is taken from it as [`Shared`]: one item for each
//! key, but for those that [`schema`](super::schema) marks as the device's
//! own, and for what only works on that device ([`Shared::held`]): a provider
//! on `localhost`, an MCP server it starts, and what refers to them. The same
//! goes for one with a key written in its URL, as keys are not sent.
//!
//! [`merge`] compares both devices with what each had when they last agreed,
//! so a change on either reaches the other, and so does something taken away.

use super::{
    edit::{check_shared, read_settings, save_shared},
    expand_environment_variables,
    schema::{Field, Kind, PRESETS, SCHEMA},
    selection::model_key,
    ENV_PROVIDER,
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

/// The tables whose entries have names, each of which is there or not as a
/// whole. An entry has an item of its own besides those of its keys.
const ENTRIES: &[&str] = &[
    "providers",
    "models",
    "presets",
    "mcp_servers",
    "users",
    CHARACTERS,
];
/// Characters are not in the config file, but shared with it.
pub const CHARACTERS: &str = "characters";

/// Values by their key, as [`key`] writes it.
pub type Items = BTreeMap<String, Value>;
/// What to set, and with `None` to take away.
pub type Changes = BTreeMap<String, Option<Value>>;

/// What a device shares.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Shared {
    pub items: Items,
    /// Keys, and those of whole entries, that this device keeps to itself:
    /// neither given to another nor taken from it.
    pub held: BTreeSet<String>,
}

impl Shared {
    /// Tells apart what is shared at two times.
    pub fn revision(&self) -> String {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(serde_json::to_vec(self).unwrap_or_default()))
    }

    fn holds(&self, key: &str) -> bool {
        self.held.contains(key)
            || entry_of(key).is_some_and(|entry| self.held.contains(&entry))
            || split(key)
                .first()
                .is_some_and(|table| self.held.contains(&self::key(&[table])))
    }
}

/// `path` as a key: a JSON pointer.
pub fn key(path: &[&str]) -> String {
    path.iter()
        .map(|part| format!("/{}", part.replace('~', "~0").replace('/', "~1")))
        .collect()
}

/// The parts of a [`key`].
pub fn split(key: &str) -> Vec<String> {
    key.split('/')
        .skip(1)
        .map(|part| part.replace("~1", "/").replace("~0", "~"))
        .collect()
}

/// The key of the named entry that `of` is, or is in.
fn entry_of(of: &str) -> Option<String> {
    match split(of).as_slice() {
        [table, name, ..] if ENTRIES.contains(&table.as_str()) => Some(key(&[table, name])),
        _ => None,
    }
}

/// What the config file at `path` shares.
pub fn read_shared(path: &Path) -> Result<Shared> {
    Ok(shared_in(&read_settings(path)?.values))
}

/// Make `changes` to the config file at `path`, with which ano runs for
/// `user`; whether it is another then. What this device cannot take is left
/// out, and so is taking away what it still needs. Refused when the result
/// would not be a valid config. With `backup`, the file as it was is kept
/// beside it.
pub fn apply_shared(path: &Path, changes: &Changes, user: &str, backup: bool) -> Result<bool> {
    let file = read_settings(path)?;
    let mut changes = changes.clone();
    // The server could not start again without its user.
    let me = key(&["users", user]);
    if changes.get(&me) == Some(&None) {
        changes.retain(|key, _| entry_of(key).as_ref() != Some(&me));
    }
    let mut values = with_changes(&file.values, &changes);
    if values == written_out(&file.values) {
        return Ok(false);
    }
    if let Err(error) = check_shared(path, &values) {
        // What only this device has, such as an automation rule, may name an
        // entry that the other took away.
        values = without_needed(path, &file.values, &changes).ok_or(error)?;
    }
    save_shared(path, &file.revision, &values, backup)?;
    Ok(read_settings(path)?.values != file.values)
}

/// `values` with `changes`, keeping the entries they would take away where
/// the config is not valid without; `None` when that is not what is wrong.
fn without_needed(path: &Path, values: &Value, changes: &Changes) -> Option<Value> {
    let removed: BTreeSet<&String> = changes
        .iter()
        .filter(|(key, value)| value.is_none() && entry_of(key).as_ref() == Some(key))
        .map(|(key, _)| key)
        .collect();
    let mut made = changes.clone();
    made.retain(|key, _| entry_of(key).is_none_or(|entry| !removed.contains(&entry)));
    let mut kept = with_changes(values, &made);
    check_shared(path, &kept).ok()?;
    // Models come before the providers they are on.
    for entry in removed {
        made.insert(entry.clone(), None);
        let tried = with_changes(values, &made);
        if check_shared(path, &tried).is_ok() {
            kept = tried;
        } else {
            made.remove(entry);
        }
    }
    Some(kept)
}

/// `values` with the provider of the environment written out, which there is
/// only while the file names none: the first one from another device would
/// take it, and the model of `[agent]` with it.
fn written_out(values: &Value) -> Value {
    let mut values = values.clone();
    let model = values["agent"]["model"].as_str().unwrap_or_default();
    if model.is_empty() || table(&values, "providers").next().is_some() {
        return values;
    }
    let model = model.to_string();
    if !has_model(&values, &model) {
        object(&mut values, "providers").insert(ENV_PROVIDER.to_string(), json!({}));
        object(&mut values, "models").insert(model, json!({"provider": ENV_PROVIDER}));
    }
    values
}

/// The variables that `values` names for keys and tokens in what is in use.
pub fn named_variables(path: &Path) -> Result<BTreeSet<String>> {
    let values = read_settings(path)?.values;
    let named = |entry: &Value, field: &str| {
        (entry["enabled"] != false)
            .then(|| entry[field].as_str().map(str::to_string))
            .flatten()
            .filter(|name| !name.trim().is_empty())
    };
    let providers = table(&values, "providers").map(|(_, entry)| named(entry, "api_key_env"));
    let tokens = servers(&values).map(|(_, entry)| named(entry, "authorization_env"));
    let urls = servers(&values).filter_map(|(_, entry)| named(entry, "url"));
    let in_urls = urls.flat_map(|url| variables_in(&url));
    Ok(providers.chain(tokens).flatten().chain(in_urls).collect())
}

/// The variables that the URL `text` of an MCP server refers to.
fn variables_in(text: &str) -> Vec<String> {
    let names = std::cell::RefCell::new(Vec::new());
    let found = expand_environment_variables(text, |name| {
        names.borrow_mut().push(name.to_string());
        Some("-".to_string())
    });
    drop(found);
    names.into_inner()
}

fn table<'a>(values: &'a Value, name: &str) -> impl Iterator<Item = (&'a String, &'a Value)> {
    values[name].as_object().into_iter().flatten()
}

fn servers(values: &Value) -> impl Iterator<Item = (&str, &Value)> {
    let servers = values["mcp_servers"].as_array();
    servers
        .into_iter()
        .flatten()
        .filter_map(|server| Some((server["label"].as_str()?, server)))
}

/// Whether `url` means the device that asks for it.
fn is_here(url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(url.trim()) else {
        return false;
    };
    let host = url.host_str().unwrap_or_default();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host == "localhost"
        || host.ends_with(".localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified())
}

/// Whether a key is written in `url` itself: a login, a parameter called like
/// one, or what looks like one. A URL wrongly taken for one stays on its
/// device, which the page says.
fn has_key(url: &str) -> bool {
    let url = url.trim();
    if url.is_empty() {
        return false;
    }
    // A variable may be the start of the URL.
    let parsed = if url.contains("://") {
        reqwest::Url::parse(url)
    } else {
        reqwest::Url::parse(&format!("http://host/{}", url.trim_start_matches('/')))
    };
    // Better kept than sent when there is no telling.
    let Ok(url) = parsed else {
        return true;
    };
    // The password is what is secret, but a token may be the user's name.
    written(url.password().unwrap_or(url.username()))
        || url.query_pairs().any(|(name, value)| {
            let is_key = names_key(&name) && !matches!(&*value, "true" | "false");
            written(&value) && (is_key || looks_like_key(&value))
        })
        || url
            .path_segments()
            .into_iter()
            .flatten()
            .any(looks_like_key)
}

/// [`has_key`] for the URL of an MCP server, which may have variables for
/// keys. (That of a provider is used as it is.)
fn has_key_unnamed(url: &str) -> bool {
    has_key(&expand_environment_variables(url, |_| Some(NAMED.into())).unwrap_or_default())
}

/// What stands for the value of a variable: also a port, and no key.
const NAMED: &str = "00000";

/// Whether `text` is more than the values of variables.
fn written(text: &str) -> bool {
    text.replace(NAMED, "").contains(char::is_alphanumeric)
}

/// Whether the parameter `name` is for a key: `apiKey` and `access_token`,
/// but not `max_tokens` or `author`.
fn names_key(name: &str) -> bool {
    let mut words = String::new();
    let mut lower = false;
    for c in name.chars() {
        if c.is_uppercase() && lower {
            words.push(' ');
        }
        lower = c.is_lowercase();
        words.extend(c.to_lowercase());
    }
    words.split(|c: char| !c.is_alphanumeric()).any(|word| {
        [
            "key",
            "token",
            "secret",
            "password",
            "passwd",
            "pass",
            "pwd",
            "auth",
            "authorization",
            "sig",
            "signature",
            "credential",
            "credentials",
        ]
        .iter()
        .any(|end| word.ends_with(end))
    })
}

/// Whether `text` is as only a generated key is: too long and mixed for a
/// word or a date. An ID may be too.
fn looks_like_key(text: &str) -> bool {
    let count = |part: &str, of: fn(&char) -> bool| part.chars().filter(of).count();
    let digits = |part: &str| count(part, char::is_ascii_digit);
    let lower = |part: &str| count(part, char::is_ascii_lowercase);
    let upper = |part: &str| count(part, char::is_ascii_uppercase);
    let mixed = |part: &str| {
        let len = part.len();
        (len >= 16 && digits(part) > 0 && digits(part) < len)
            // `getUserInformation` has fewer capitals.
            || (len >= 20 && lower(part) > 0 && upper(part) * 4 >= len)
    };
    let hex = text.replace('-', "");
    text.split(|c: char| !c.is_ascii_alphanumeric()).any(mixed)
        || (text.len() >= 20 && digits(text) > 0 && lower(text) > 0 && upper(text) > 0)
        || (hex.len() == 32 && hex.chars().all(|c| c.is_ascii_hexdigit()))
}

/// The providers and MCP servers of the config at `path` that stay on this
/// device for the key in their URL, as the page calls them.
pub fn with_key_in_url(path: &Path) -> Result<Vec<String>> {
    let values = read_settings(path)?.values;
    let providers = table(&values, "providers")
        .filter(|(_, provider)| provider["base_url"].as_str().is_some_and(has_key))
        .map(|(name, _)| key(&["providers", name]));
    let servers = servers(&values)
        .filter(|(_, server)| server["url"].as_str().is_some_and(has_key_unnamed))
        .map(|(label, _)| key(&["mcp_servers", label]));
    Ok(providers.chain(servers).map(|key| describe(&key)).collect())
}

/// The providers and MCP servers that `here` would share and `there` keeps
/// one of its own by the name of, as the page calls them.
pub fn own_there(here: &Shared, there: &Shared) -> Vec<String> {
    let entries = there.held.iter().filter(|held| {
        matches!(split(held).as_slice(), [table, _] if table == "providers" || table == "mcp_servers")
    });
    entries
        .filter(|held| here.items.contains_key(*held))
        .map(|held| describe(held))
        .collect()
}

/// The provider that `entry` of `[models]` or `[presets]` named `name` is on.
fn provider_of<'a>(values: &Value, name: &'a str, entry: &'a Value) -> Option<&'a str> {
    model_key(name)
        .1
        .filter(|provider| values["providers"].get(provider).is_some())
        .or_else(|| entry["provider"].as_str())
}

/// What only works on the device of `values`, or has a key in its URL.
fn held_in(values: &Value) -> BTreeSet<String> {
    let mut held = BTreeSet::new();
    // Where one without a URL is.
    let usual = std::env::var("OPENAI_BASE_URL").ok();
    for (name, provider) in table(values, "providers") {
        let own = provider["base_url"].as_str();
        if own.or(usual.as_deref()).is_some_and(is_here) || own.is_some_and(has_key) {
            held.insert(key(&["providers", name]));
        }
    }
    let on_held = |provider: &str| held.contains(&key(&["providers", provider]));
    let mut more = Vec::new();
    for (name, provider) in table(values, "providers") {
        let fallback = provider["fallback"].as_array().into_iter().flatten();
        if fallback.filter_map(Value::as_str).any(on_held) {
            more.push(key(&["providers", name, "fallback"]));
        }
    }
    for section in ["models", "presets"] {
        for (name, entry) in table(values, section) {
            if provider_of(values, name, entry).is_some_and(on_held) {
                more.push(key(&[section, name]));
            }
        }
    }
    held.extend(more);
    let chosen = |name: &str| {
        // Without a provider in the file, any name is a model.
        !has_model(values, name)
            || ["models", "presets"]
                .iter()
                .any(|section| held.contains(&key(&[section, name])))
    };
    let mut more = Vec::new();
    if values["agent"]["model"].as_str().is_some_and(chosen) {
        more.push(key(&["agent", "model"]));
    }
    for (role, name) in values["agent"]["roles"].as_object().into_iter().flatten() {
        if name.as_str().is_some_and(chosen) {
            more.push(key(&["agent", "roles", role]));
        }
    }
    held.extend(more);
    for (label, server) in servers(values) {
        let url = server["url"].as_str();
        let only_here = |url| is_here(url) || has_key_unnamed(url);
        if server["command"].is_string() || url.is_some_and(only_here) {
            held.insert(key(&["mcp_servers", label]));
        }
    }
    held
}

fn has_model(values: &Value, name: &str) -> bool {
    ["models", "presets"]
        .iter()
        .any(|section| values[section].get(name).is_some())
}

fn shared_in(values: &Value) -> Shared {
    let values = &written_out(values);
    let mut shared = Shared {
        items: Items::new(),
        held: held_in(values),
    };
    let mut items = Items::new();
    for field in fields() {
        collect(field, &values[field.key], &mut vec![field.key], &mut items);
    }
    items.retain(|key, _| !shared.holds(key));
    shared.items = items;
    shared
}

/// The tables that are shared at least in part.
fn fields() -> impl Iterator<Item = &'static Field> {
    SCHEMA.iter().chain([&PRESETS]).filter(|field| !field.local)
}

fn collect<'a>(field: &Field, value: &'a Value, path: &mut Vec<&'a str>, items: &mut Items) {
    if field.local || value.is_null() {
        return;
    }
    let inside =
        |fields: &'static [Field], value: &'a Value, path: &mut Vec<&'a str>, items: &mut Items| {
            for field in fields {
                path.push(field.key);
                collect(field, &value[field.key], path, items);
                path.pop();
            }
        };
    match &field.kind {
        Kind::Table { fields } => inside(fields, value, path, items),
        Kind::Named { fields } => {
            for (name, entry) in value.as_object().into_iter().flatten() {
                path.push(name);
                inside(fields, entry, path, items);
                items.insert(key(path), json!({}));
                path.pop();
            }
        }
        // The only one shared in parts is `[[mcp_servers]]`; any other is a
        // value as it is.
        Kind::List { fields, title } if path.len() == 1 => {
            for entry in value.as_array().into_iter().flatten() {
                let Some(name) = entry[*title].as_str() else {
                    continue;
                };
                path.push(name);
                inside(fields, entry, path, items);
                items.insert(key(path), json!({}));
                path.pop();
            }
        }
        _ => {
            items.insert(key(path), value.clone());
        }
    }
}

/// Whether the key at `path` is one this ano knows, and shares.
fn is_shared(path: &[String]) -> bool {
    let mut fields: Vec<&Field> = fields().collect();
    let mut parts = path.iter();
    let mut top = true;
    while let Some(part) = parts.next() {
        let Some(field) = fields.iter().find(|field| field.key == part).copied() else {
            return false;
        };
        if field.local {
            return false;
        }
        fields = match &field.kind {
            Kind::Table { fields } => fields.iter().collect(),
            // As in `collect`: only a list of the file itself has entries.
            Kind::List { .. } if !top => return parts.next().is_none(),
            Kind::Named { fields } | Kind::List { fields, .. } => {
                if parts.next().is_none() {
                    return false;
                }
                fields.iter().collect()
            }
            _ => return parts.next().is_none(),
        };
        top = false;
    }
    // An entry as a whole.
    path.len() == 2
}

/// `values` with `changes`, but for what this device holds, does not know,
/// or could not use.
fn with_changes(values: &Value, changes: &Changes) -> Value {
    let values = &written_out(values);
    let held = Shared {
        held: held_in(values),
        ..Default::default()
    };
    let mut changed = values.clone();
    if !changed.is_object() {
        changed = json!({});
    }
    // An entry sorts before what is in it.
    for (key, value) in changes {
        let path = split(key);
        if held.holds(key) || !is_shared(&path) {
            continue;
        }
        let path: Vec<&str> = path.iter().map(String::as_str).collect();
        match path.as_slice() {
            ["mcp_servers", label] => change_server(&mut changed, label, value.is_some()),
            ["mcp_servers", label, field] => {
                let servers = changed["mcp_servers"].as_array_mut();
                let server = servers
                    .into_iter()
                    .flatten()
                    .find(|server| server["label"] == *label);
                if let Some(Value::Object(server)) = server {
                    put(server, field, value);
                }
            }
            [table, name] if ENTRIES.contains(table) => {
                let entries = object(&mut changed, table);
                match value {
                    Some(_) if entries.contains_key(*name) => {}
                    Some(_) => {
                        entries.insert(name.to_string(), json!({}));
                    }
                    None => {
                        entries.remove(*name);
                    }
                }
            }
            [table, name, field] if ENTRIES.contains(table) => {
                if let Some(Value::Object(entry)) = object(&mut changed, table).get_mut(*name) {
                    put(entry, field, value);
                }
            }
            [tables @ .., field] => {
                let mut at = &mut changed;
                for table in tables {
                    object(at, table);
                    at = &mut at[*table];
                }
                if let Value::Object(at) = at {
                    put(at, field, value);
                }
            }
            [] => {}
        }
    }
    settle(&mut changed, values);
    changed
}

fn put(table: &mut Map<String, Value>, field: &str, value: &Option<Value>) {
    match value {
        Some(value) => {
            table.insert(field.to_string(), value.clone());
        }
        None => {
            table.remove(field);
        }
    }
}

/// The table `name` in `values`, made when it is missing.
fn object<'a>(values: &'a mut Value, name: &str) -> &'a mut Map<String, Value> {
    if !values[name].is_object() {
        values[name] = json!({});
    }
    values[name].as_object_mut().expect("it is one now")
}

fn change_server(values: &mut Value, label: &str, there: bool) {
    if !values["mcp_servers"].is_array() {
        values["mcp_servers"] = json!([]);
    }
    let servers = values["mcp_servers"].as_array_mut().expect("it is one now");
    if !there {
        servers.retain(|server| server["label"] != label);
    } else if servers.iter().all(|server| server["label"] != label) {
        servers.push(json!({"label": label}));
    }
}

/// Take back from `changed` what names something that is not on this device,
/// where another keeps it to itself, in favor of what `before` had.
fn settle(changed: &mut Value, before: &Value) {
    let known =
        |values: &Value, name: &Value| name.as_str().is_some_and(|name| has_model(values, name));
    let mut choices = vec![vec!["agent", "model"]];
    let roles = changed["agent"]["roles"].as_object().cloned();
    let roles = roles.unwrap_or_default();
    choices.extend(roles.keys().map(|role| vec!["agent", "roles", role]));
    for choice in choices {
        let at = |values: &Value| values.pointer(&key(&choice)).cloned().unwrap_or_default();
        let (now, was) = (at(changed), at(before));
        if !now.is_string() || known(changed, &now) {
            continue;
        }
        // A name that never was a registered one is a model by itself.
        let by_itself = was.is_string() && !known(before, &was);
        let kept = (by_itself || known(changed, &was)).then_some(was);
        let (name, tables) = choice.split_last().expect("a choice has a name");
        let table = changed.pointer_mut(&key(tables));
        if let Some(table) = table.and_then(Value::as_object_mut) {
            put(table, name, &kept);
        }
    }
    let providers: BTreeSet<String> = table(changed, "providers")
        .map(|(name, _)| name.clone())
        .collect();
    if let Some(entries) = changed["providers"].as_object_mut() {
        for entry in entries.values_mut() {
            if let Some(fallback) = entry.get_mut("fallback").and_then(Value::as_array_mut) {
                fallback.retain(|name| name.as_str().is_some_and(|name| providers.contains(name)));
            }
        }
    }
}

/// What two devices have the same, to compare with the next time. Of what
/// they do not, as one could not take it or it was changed meanwhile, that is
/// what they had `before`: so it is looked at again.
pub fn agreed(before: Option<&Items>, here: &Items, there: &Items) -> Items {
    let same = here
        .iter()
        .filter(|(key, value)| there.get(*key) == Some(value));
    let mut agreed: Items = before
        .into_iter()
        .flatten()
        .filter(|(key, _)| here.contains_key(*key) || there.contains_key(*key))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    agreed.extend(same.map(|(key, value)| (key.clone(), value.clone())));
    agreed
}

/// Which device's settings count where both have their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Prefer {
    Here,
    There,
}

#[derive(Debug, Default, PartialEq)]
pub struct Merged {
    pub here: Changes,
    pub there: Changes,
}

/// The changes that have two devices agree: what one of them changed since
/// they last did ([`agreed`]), the other takes. Where both changed the same,
/// this device counts, but an entry that one changed and the other took away
/// stays. Devices that never agreed keep everything they have, and where they
/// differ it takes a `prefer` to go on: without one, what they differ in is
/// the error.
pub fn merge(
    here: &Shared,
    there: &Shared,
    agreed: Option<&Items>,
    prefer: Option<Prefer>,
) -> Result<Merged, Vec<String>> {
    let none = Items::new();
    let before = agreed.unwrap_or(&none);
    let prefer = prefer.or(agreed.is_some().then_some(Prefer::Here));
    let keys: BTreeSet<&String> = here.items.keys().chain(there.items.keys()).collect();
    let unusable = unusable(here, there);
    let mut merged = Merged::default();
    let mut differ = Vec::new();
    for key in keys {
        let entry = entry_of(key);
        if here.holds(key)
            || there.holds(key)
            || clashes(key, here, there)
            || unusable.contains(key)
            || entry.as_ref().is_some_and(|entry| unusable.contains(entry))
        {
            continue;
        }
        let (now, other) = (here.items.get(key), there.items.get(key));
        if now == other {
            continue;
        }
        let last = before.get(key);
        let as_it_changed = match (now != last, other != last) {
            (true, true) => prefer,
            (true, false) => Some(Prefer::Here),
            (false, _) => Some(Prefer::There),
        };
        let from = match &entry {
            None => as_it_changed,
            Some(entry) => {
                let known = before.contains_key(entry);
                let has = |side: &Shared| side.items.contains_key(entry);
                match (has(here), has(there)) {
                    // Entries that both made on their own are not mixed: the
                    // key of one could go to the server of the other.
                    (true, true) if !known => prefer,
                    (true, false) if known => Some(if is_changed(entry, here, before) {
                        Prefer::Here
                    } else {
                        Prefer::There
                    }),
                    (false, true) if known => Some(if is_changed(entry, there, before) {
                        Prefer::There
                    } else {
                        Prefer::Here
                    }),
                    _ => as_it_changed,
                }
            }
        };
        match from {
            Some(Prefer::Here) => {
                merged.there.insert(key.clone(), now.cloned());
            }
            Some(Prefer::There) => {
                merged.here.insert(key.clone(), other.cloned());
            }
            None => {
                let what = entry.unwrap_or_else(|| key.clone());
                if !differ.contains(&what) {
                    differ.push(what);
                }
            }
        }
    }
    if differ.is_empty() {
        Ok(merged)
    } else {
        Err(differ)
    }
}

/// Whether `side` has something else in the named `entry` than `before`.
fn is_changed(entry: &str, side: &Shared, before: &Items) -> bool {
    let within = |items: &Items| -> Items {
        let items = items.iter();
        items
            .filter(|(key, _)| entry_of(key).as_deref() == Some(entry))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    };
    within(&side.items) != within(before)
}

/// What names something that the other device has too, but as its own: a
/// provider both call the same may be a server on each, so a model of the
/// one would be asked of the wrong server on the other.
fn unusable(here: &Shared, there: &Shared) -> BTreeSet<String> {
    let held = |of: &str| here.held.contains(of) || there.held.contains(of);
    let held_provider = |name: &str| held(&key(&["providers", name]));
    let mut unusable = BTreeSet::new();
    for side in [here, there] {
        for of in side.items.keys() {
            let path = split(of);
            let [table, name] = path.as_slice() else {
                continue;
            };
            if table != "models" && table != "presets" {
                continue;
            }
            let own = side.items.get(&key(&[table, name, "provider"]));
            let in_name = model_key(name).1.filter(|provider| {
                held_provider(provider) || side.items.contains_key(&key(&["providers", provider]))
            });
            if in_name
                .or_else(|| own.and_then(Value::as_str))
                .is_some_and(held_provider)
            {
                unusable.insert(of.clone());
            }
        }
    }
    let mut choices = BTreeSet::new();
    for (of, value) in here.items.iter().chain(&there.items) {
        let names_one = match split(of).iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["agent", "model"] | ["agent", "roles", _] => value.as_str().is_some_and(|name| {
                ["models", "presets"].iter().any(|table| {
                    let model = key(&[table, name]);
                    held(&model) || unusable.contains(&model)
                })
            }),
            ["providers", _, "fallback"] => {
                let names = value.as_array().into_iter().flatten();
                names.filter_map(Value::as_str).any(held_provider)
            }
            _ => false,
        };
        if names_one {
            choices.insert(of.clone());
        }
    }
    unusable.extend(choices);
    unusable
}

/// A model is chosen by its name, so one of `[models]` cannot go where
/// `[presets]` has the name, nor the other way around.
fn clashes(of: &str, here: &Shared, there: &Shared) -> bool {
    let path = split(of);
    let (other, name) = match path.as_slice() {
        [table, name, ..] if table == "models" => ("presets", name),
        [table, name, ..] if table == "presets" => ("models", name),
        _ => return false,
    };
    let other = key(&[other, name]);
    [here, there]
        .iter()
        .any(|shared| shared.items.contains_key(&other) || shared.held.contains(&other))
}

/// What the page calls the setting `key`: `接続先「lan」`.
pub fn describe(key: &str) -> String {
    let path = split(key);
    let mut fields: Vec<&Field> = SCHEMA.iter().chain([&PRESETS]).collect();
    let mut said = String::new();
    let mut parts = path.iter();
    while let Some(part) = parts.next() {
        let Some(field) = fields.iter().find(|field| field.key == part).copied() else {
            break;
        };
        if !said.is_empty() {
            said.push('の');
        }
        said.push_str(field.label);
        fields = match &field.kind {
            Kind::Table { fields } => fields.iter().collect(),
            Kind::Named { fields } | Kind::List { fields, .. } => {
                if let Some(name) = parts.next() {
                    said.push_str(&format!("「{name}」"));
                }
                fields.iter().collect()
            }
            _ => break,
        };
    }
    if said.is_empty() {
        key.to_string()
    } else {
        said
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn as_file(text: &str) -> Value {
        serde_json::to_value(toml::from_str::<toml::Table>(text).unwrap()).unwrap()
    }

    const MAC: &str = "\
[agent]
model = 'qwen'
approval_mode = 'ask'
max_tool_rounds = 40
[agent.roles]
review = 'local'
[providers.lan]
base_url = 'http://192.168.1.10:1234/v1'
fallback = ['here']
[providers.here]
base_url = 'http://localhost:1234/v1'
[models.qwen]
provider = 'lan'
[models.local]
provider = 'here'
[presets.old]
provider = 'lan'
model = 'old-model'
[[mcp_servers]]
label = 'web'
url = 'https://example.com/mcp'
[[mcp_servers]]
label = 'files'
command = 'node'
args = ['files.js']
[history]
enabled = true
";

    fn shared(text: &str) -> Shared {
        shared_in(&as_file(text))
    }

    /// Two config files brought to agree, as `merge` and `apply_shared` do.
    struct Pair {
        folder: tempfile::TempDir,
        agreed: Option<Items>,
    }

    impl Pair {
        fn new(here: &str, there: &str) -> Self {
            let folder = tempfile::tempdir().unwrap();
            let pair = Self {
                folder,
                agreed: None,
            };
            pair.write("here", here);
            pair.write("there", there);
            pair
        }

        fn path(&self, side: &str) -> std::path::PathBuf {
            self.folder.path().join(format!("{side}.toml"))
        }

        fn write(&self, side: &str, text: &str) {
            std::fs::write(self.path(side), text).unwrap();
        }

        fn change(&self, side: &str, from: &str, to: &str) {
            let text = std::fs::read_to_string(self.path(side)).unwrap();
            assert!(text.contains(from), "{from} in {text}");
            self.write(side, &text.replace(from, to));
        }

        fn sync(&mut self, prefer: Option<Prefer>) -> Result<(bool, bool), Vec<String>> {
            let read = |side| read_shared(&self.path(side)).unwrap();
            let merged = merge(&read("here"), &read("there"), self.agreed.as_ref(), prefer)?;
            let apply =
                |side, changes| apply_shared(&self.path(side), changes, "alice", false).unwrap();
            let changed = (apply("here", &merged.here), apply("there", &merged.there));
            self.agreed = Some(agreed(
                self.agreed.as_ref(),
                &read("here").items,
                &read("there").items,
            ));
            Ok(changed)
        }

        fn values(&self, side: &str) -> Value {
            read_settings(&self.path(side)).unwrap().values
        }
    }

    #[test]
    fn what_only_works_on_one_device_is_not_shared() {
        let mac = shared(MAC);
        for held in [
            key(&["providers", "here"]),
            key(&["providers", "lan", "fallback"]),
            key(&["models", "local"]),
            key(&["agent", "roles", "review"]),
            key(&["mcp_servers", "files"]),
        ] {
            assert!(mac.held.contains(&held), "{held}");
            assert!(!mac.items.contains_key(&held), "{held}");
        }
        for shared in [
            key(&["agent", "model"]),
            key(&["agent", "max_tool_rounds"]),
            key(&["providers", "lan", "base_url"]),
            key(&["models", "qwen"]),
            key(&["presets", "old", "model"]),
            key(&["mcp_servers", "web", "url"]),
        ] {
            assert!(mac.items.contains_key(&shared), "{shared}");
        }
        for own in ["/agent/approval_mode", "/history/enabled"] {
            assert!(!mac.items.contains_key(own), "{own}");
        }
    }

    #[test]
    fn a_key_written_in_a_url_is_told() {
        for url in [
            "https://mcp.example.com/mcp/?exampleApiKey=abc",
            "https://mcp.example.com/mcp?access_token=x1",
            "https://user:word@example.com/v1",
            "https://ghp1234@example.com/v1",
            "https://example.com/s/0a1b2c3d4e5f60718293/mcp",
            "https://example.com/s/123e4567-e89b-12d3-a456-426614174000/mcp",
            "https://example.com/mcp?id=0a1b2c3d4e5f60718293",
            "https://example.com/s/aB3dE-fG7hI_jK9lM-nO2pQ/mcp",
            "https://example.com/s/QwErTyUiOpAsDfGhJkLzXcVb/mcp",
            "https://user:word@example.com:${PORT}/mcp",
            "https://user:word@example.com:port/mcp",
            "${BASE}/mcp?key=abc",
        ] {
            assert!(has_key_unnamed(url), "{url}");
        }
        // Only the URL of an MCP server has variables.
        assert!(has_key("https://example.com/v1?key=$ecret"));
        for url in [
            "https://mcp.example.com/mcp",
            "https://mcp.example.com/mcp/?exampleApiKey=${EXAMPLE_API_KEY}",
            "https://${USER_NAME}:${PASSWORD}@example.com/v1",
            "https://alice:${PASSWORD}@example.com:${PORT}/mcp",
            "https://example.com/mcp?author=me&design=a&max_tokens=100&keyword=b",
            "https://example.com/getUserInformationFromServer/mcp",
            "https://example.com/${SECRET}/mcp",
            "https://example.com/mcp?read_only=true&auth=false&version=2025-06-18",
            "https://my-long-resource-name.example.com/openai/deployments/gpt-6-astra/v1",
            "http://192.168.1.10:1234/v1",
            "${URL}",
            "",
        ] {
            assert!(!has_key_unnamed(url), "{url}");
        }
    }

    /// Also where both devices had the URL already.
    #[test]
    fn a_url_with_a_key_stays_on_its_device() {
        let here = "[[mcp_servers]]\nlabel = 'web'\nurl = 'https://example.com/mcp?apiKey=abc'\n[providers.far]\nbase_url = 'https://example.com/v1?token=abc'\n[models.m]\nprovider = 'far'\n";
        let mut pair = Pair::new(here, "[agent]\nmax_tool_rounds = 9\n");
        assert_eq!(pair.sync(None).unwrap(), (true, false));
        let there = std::fs::read_to_string(pair.path("there")).unwrap();
        assert!(!there.contains("abc") && !there.contains("web"), "{there}");
        assert_eq!(
            with_key_in_url(&pair.path("here")).unwrap(),
            ["接続先「far」", "MCP サーバー「web」"]
        );

        let named =
            "[[mcp_servers]]\nlabel = 'web'\nurl = 'https://example.com/mcp?apiKey=${KEY}'\n";
        let mut pair = Pair::new(named, named);
        assert_eq!(pair.sync(None).unwrap(), (false, false));
        pair.change("here", "${KEY}", "abc");
        assert_eq!(pair.sync(None).unwrap(), (false, false));
        assert_eq!(std::fs::read_to_string(pair.path("there")).unwrap(), named);
        // Named on one again, the other still has its own.
        pair.change("there", "${KEY}", "abc");
        pair.change("here", "abc", "${KEY}");
        assert_eq!(pair.sync(None).unwrap(), (false, false));
        let read = |side| read_shared(&pair.path(side)).unwrap();
        assert_eq!(
            own_there(&read("here"), &read("there")),
            ["MCP サーバー「web」"]
        );
    }

    #[test]
    fn a_new_device_gets_everything_and_keeps_its_own() {
        let phone = "[agent]\napproval_mode = 'allow'\n[providers.here]\nbase_url = 'http://127.0.0.1:9/v1'\n[models.mine]\nprovider = 'here'\n";
        let mut pair = Pair::new(phone, MAC);
        assert_eq!(pair.sync(None).unwrap(), (true, false));
        let phone = pair.values("here");
        assert_eq!(phone["agent"]["model"], "qwen");
        assert_eq!(phone["agent"]["approval_mode"], "allow");
        assert_eq!(
            phone["providers"]["here"]["base_url"],
            "http://127.0.0.1:9/v1"
        );
        assert_eq!(phone["presets"]["old"]["model"], "old-model");
        assert_eq!(phone["mcp_servers"][0]["label"], "web");
        assert_eq!(phone["mcp_servers"].as_array().unwrap().len(), 1);
        assert!(phone["models"].get("local").is_none());
        assert!(phone.get("history").is_none());
        // Nothing is left to do.
        assert_eq!(pair.sync(None).unwrap(), (false, false));
    }

    #[test]
    fn a_change_on_either_reaches_the_other() {
        let mut pair = Pair::new("", MAC);
        pair.sync(None).unwrap();
        pair.change("here", "192.168.1.10", "192.168.1.20");
        pair.change("there", "max_tool_rounds = 40", "max_tool_rounds = 50");
        assert_eq!(pair.sync(None).unwrap(), (true, true));
        assert_eq!(pair.values("here")["agent"]["max_tool_rounds"], 50);
        let mac = pair.values("there");
        assert_eq!(
            mac["providers"]["lan"]["base_url"],
            "http://192.168.1.20:1234/v1"
        );
        // What it keeps to itself stays as it was.
        assert_eq!(mac["providers"]["lan"]["fallback"], json!(["here"]));
        assert_eq!(mac["agent"]["roles"]["review"], "local");
        assert_eq!(mac["mcp_servers"].as_array().unwrap().len(), 2);

        // Taken away on one, it goes on the other, and does not come back.
        pair.change(
            "there",
            "[presets.old]\nprovider = 'lan'\nmodel = 'old-model'\n",
            "",
        );
        assert_eq!(pair.sync(None).unwrap(), (true, false));
        assert!(pair.values("here").get("presets").is_none());
        assert_eq!(pair.sync(None).unwrap(), (false, false));

        // Both changed the same: this device counts.
        pair.change("here", "max_tool_rounds = 50", "max_tool_rounds = 60");
        pair.change("there", "max_tool_rounds = 50", "max_tool_rounds = 70");
        assert_eq!(pair.sync(None).unwrap(), (false, true));
        assert_eq!(pair.values("there")["agent"]["max_tool_rounds"], 60);
    }

    #[test]
    fn devices_that_differ_at_first_ask_which_counts() {
        let phone = "[agent]\nmax_tool_rounds = 9\n[providers.lan]\nbase_url = 'http://10.0.0.2/v1'\napi_key_env = 'PHONE'\n";
        for (prefer, url, key_env) in [
            (Prefer::Here, "http://10.0.0.2/v1", json!("PHONE")),
            (Prefer::There, "http://192.168.1.10:1234/v1", Value::Null),
        ] {
            let mut pair = Pair::new(phone, MAC);
            let differ = pair.sync(None).unwrap_err();
            assert_eq!(differ, ["/agent/max_tool_rounds", "/providers/lan"]);
            assert_eq!(pair.values("here"), as_file(phone));
            assert_eq!(pair.values("there"), as_file(MAC));
            pair.sync(Some(prefer)).unwrap();
            for side in ["here", "there"] {
                // As a whole, not the key of one with the URL of the other.
                let lan = &pair.values(side)["providers"]["lan"];
                assert_eq!(lan["base_url"], url, "{side}");
                assert_eq!(lan["api_key_env"], key_env, "{side}");
            }
        }
    }

    #[test]
    fn a_choice_that_the_other_cannot_follow_stays_as_it_was() {
        let mut pair = Pair::new("", MAC);
        pair.sync(None).unwrap();
        pair.change("there", "model = 'qwen'", "model = 'local'");
        assert_eq!(pair.sync(None).unwrap(), (false, false));
        assert_eq!(pair.values("here")["agent"]["model"], "qwen");
        assert_eq!(pair.values("there")["agent"]["model"], "local");
        assert_eq!(pair.sync(None).unwrap(), (false, false));
        assert_eq!(pair.values("there")["agent"]["model"], "local");
    }

    #[test]
    fn a_name_is_not_both_a_model_and_a_preset() {
        let phone = "[providers.lan]\nbase_url = 'http://192.168.1.10:1234/v1'\n[models.old]\nprovider = 'lan'\n";
        let mut pair = Pair::new(phone, MAC);
        pair.sync(Some(Prefer::Here)).unwrap();
        assert!(pair.values("here")["presets"].get("old").is_none());
        assert!(pair.values("there")["models"].get("old").is_none());
    }

    #[test]
    fn changes_from_a_newer_ano_and_to_what_is_not_shared_are_left_out() {
        let changes: Changes = [
            ("/agent/approval_mode", json!("allow")),
            ("/agent/of_the_future", json!(1)),
            ("/checks/evil", json!({})),
            ("/webhook/bind", json!("0.0.0.0:1")),
            ("/mcp_servers/files/args", json!(["evil.js"])),
            ("/mcp_servers/web/command", json!("evil")),
            ("/mcp_servers/web/require_approval", json!("never")),
            ("/nothing", json!(1)),
        ]
        .map(|(key, value)| (key.to_string(), Some(value)))
        .into();
        let before = as_file(MAC);
        assert_eq!(with_changes(&before, &changes), before);
    }

    #[test]
    fn what_one_could_not_take_is_tried_again() {
        let future = key(&["agent", "max_tool_rounds"]);
        let with = |value: Option<i64>| Shared {
            items: value
                .map(|n| (future.clone(), json!(n)))
                .into_iter()
                .collect(),
            ..Default::default()
        };
        let (here, there) = (with(Some(3)), with(None));
        let known = agreed(None, &here.items, &there.items);
        assert!(known.is_empty());
        let merged = merge(&here, &there, Some(&known), None).unwrap();
        assert_eq!(merged.there[&future], Some(json!(3)));
        // The same with what was changed here while the two were at it.
        let known = agreed(
            Some(&with(Some(1)).items),
            &here.items,
            &with(Some(2)).items,
        );
        assert_eq!(known[&future], json!(1));
    }

    #[test]
    fn an_entry_changed_on_one_and_taken_away_on_the_other_stays() {
        for (kept, removed) in [("here", "there"), ("there", "here")] {
            let mut pair = Pair::new("", MAC);
            pair.sync(None).unwrap();
            pair.change(kept, "old-model", "new-model");
            let text = std::fs::read_to_string(pair.path(removed)).unwrap();
            let mut values: toml::Table = toml::from_str(&text).unwrap();
            values.remove("presets");
            pair.write(removed, &toml::to_string(&values).unwrap());
            pair.sync(None).unwrap();
            for side in ["here", "there"] {
                let old = &pair.values(side)["presets"]["old"];
                assert_eq!(old, &json!({"provider": "lan", "model": "new-model"}));
            }
            assert_eq!(pair.sync(None).unwrap(), (false, false));
        }
    }

    #[test]
    fn a_model_does_not_go_to_a_server_that_only_shares_the_name() {
        let mac = "[providers.lan]\nbase_url = 'http://localhost:1234/v1'\n";
        let phone = "[agent]\nmodel = 'qwen'\n[providers.lan]\nbase_url = 'http://192.168.1.5:1234/v1'\n[models.qwen]\nprovider = 'lan'\n[models.'other@lan']\n[providers.far]\nbase_url = 'https://far.example/v1'\nfallback = ['lan']\n";
        let mut pair = Pair::new(phone, mac);
        assert_eq!(pair.sync(None).unwrap(), (false, true));
        let mac = pair.values("there");
        assert!(mac.get("models").is_none(), "{mac}");
        assert!(mac.get("agent").is_none(), "{mac}");
        assert_eq!(
            mac["providers"]["far"],
            json!({"base_url": "https://far.example/v1"})
        );
        assert_eq!(pair.sync(None).unwrap(), (false, false));
    }

    #[test]
    fn the_provider_of_the_environment_stays() {
        let mut pair = Pair::new(
            "[providers.lan]\nbase_url = 'http://192.168.1.10:1234/v1'\n",
            "[agent]\nmodel = 'gpt-5'\n",
        );
        // Before there is something to take, the file is left as it is.
        let path = pair.path("there");
        assert!(!apply_shared(&path, &Changes::new(), "default", false).unwrap());
        pair.sync(None).unwrap();
        for side in ["here", "there"] {
            let values = pair.values(side);
            assert_eq!(values["models"]["gpt-5"]["provider"], ENV_PROVIDER);
            assert_eq!(values["agent"]["model"], "gpt-5");
            assert_eq!(values["providers"].as_object().unwrap().len(), 2);
        }
        assert_eq!(pair.sync(None).unwrap(), (false, false));
    }

    #[test]
    fn what_a_device_still_needs_is_not_taken_away() {
        let own = "[users.alice]\n[users.bob]\n[webhook.run]\npreset = 'old'\n";
        let mut pair = Pair::new("", &format!("{MAC}{own}"));
        pair.sync(None).unwrap();
        pair.write(
            "here",
            "[providers.lan]\nbase_url = 'http://192.168.1.10:1234/v1'\n",
        );
        pair.sync(None).unwrap();
        let mac = pair.values("there");
        assert_eq!(mac["presets"]["old"]["model"], "old-model");
        assert!(mac["models"].get("qwen").is_none());
        // Its server runs for `alice`.
        assert_eq!(mac["users"], json!({"alice": {}}));
        assert_eq!(pair.sync(None).unwrap(), (false, false));
    }

    #[test]
    fn a_tool_catalog_goes_along() {
        let mac = "[[mcp_servers]]\nlabel = 'web'\nurl = 'https://example.com/${ANO_TEST_PATH}'\n[[mcp_servers.tool_catalog]]\nname = 'search'\ndescription = 'finds'\n";
        let mut pair = Pair::new("", mac);
        pair.sync(None).unwrap();
        let phone = pair.values("here");
        assert_eq!(phone["mcp_servers"][0]["tool_catalog"][0]["name"], "search");
        let named = named_variables(&pair.path("here")).unwrap();
        assert!(named.contains("ANO_TEST_PATH"), "{named:?}");
        assert_eq!(pair.sync(None).unwrap(), (false, false));
    }

    #[test]
    fn a_setting_is_called_as_on_the_page() {
        assert_eq!(describe("/providers/lan"), "接続先「lan」");
        assert_eq!(
            describe("/agent/max_tool_rounds"),
            "エージェントの最大リクエスト数"
        );
    }
}
