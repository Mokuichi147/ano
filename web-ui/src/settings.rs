//! The settings page: every setting of the config file, built from the
//! schema `/api/settings` sends with the file's values.
//!
//! The page shows the settings most people change. The others (limits,
//! where things are kept, `ano serve`) are marked `advanced` in the schema
//! and stay out of the way until the page is asked for every setting, or
//! while the file sets them.
//!
//! The page edits a copy of the values and sends all of it on save; the
//! server writes only what changed. A value equal to its default is left out
//! of the file. Saved settings take effect when the server restarts, which
//! the page offers to do.
//!
//! The characters are changed at the top of the page, apart from the file,
//! and saved with it by the same button.
//!
//! In the iOS app the page also holds what is the device's own: the API key
//! of each provider, kept in the keychain on save, and reading aloud, which
//! takes effect at once.

use crate::{
    api,
    app::{append_capped, append_capped_centered, App, PAGE_WIDTH},
};
use naui::{
    Align, Button, ButtonRole, DialogButtons, DialogResponse, Label, Orientation, Padding, Sizing,
    Stack, TextColor, TextStyle,
};
use serde_json::{json, Map, Value};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashSet},
    rc::Rc,
};

/// A step into the values: a key of a table or an index of an array.
#[derive(Clone)]
enum Step {
    Key(String),
    Index(usize),
}

type Path = Vec<Step>;

fn key(path: &Path) -> String {
    path.iter()
        .map(|step| match step {
            Step::Key(key) => key.clone(),
            Step::Index(index) => index.to_string(),
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn with(path: &Path, step: Step) -> Path {
    let mut path = path.clone();
    path.push(step);
    path
}

/// The name the tools of the MCP server at `index` are remembered under when
/// open. No key of the file is spelled so.
fn tools_of(index: usize) -> Path {
    with(&server_path(index), Step::Key("#tools".into()))
}

fn server_path(index: usize) -> Path {
    vec![Step::Key("mcp_servers".into()), Step::Index(index)]
}

/// The names of `expanded` once the item at `index` of the array `list` is
/// removed: its own are gone, and those of the items after it move up by one.
fn without_item(expanded: &HashSet<String>, list: &str, index: usize) -> HashSet<String> {
    let moved = |name: &String| {
        let Some(rest) = name
            .strip_prefix(list)
            .and_then(|rest| rest.strip_prefix('/'))
        else {
            return Some(name.clone());
        };
        let (at, inside) = match rest.split_once('/') {
            Some((at, inside)) => (at, format!("/{inside}")),
            None => (rest, String::new()),
        };
        match at.parse::<usize>() {
            Ok(at) if at == index => None,
            Ok(at) if at > index => Some(format!("{list}/{}{inside}", at - 1)),
            _ => Some(name.clone()),
        }
    };
    expanded.iter().filter_map(moved).collect()
}

/// Take what is kept for the item at `index` out of `kept`, and move what is
/// for the items after it up by one.
fn without_index<T>(kept: &mut BTreeMap<usize, T>, index: usize) {
    *kept = std::mem::take(kept)
        .into_iter()
        .filter(|(at, _)| *at != index)
        .map(|(at, item)| (if at > index { at - 1 } else { at }, item))
        .collect();
}

/// The value at `path`, if any.
fn lookup<'a>(value: &'a Value, path: &Path) -> Option<&'a Value> {
    path.iter().try_fold(value, |value, step| match step {
        Step::Key(key) => value.get(key),
        Step::Index(index) => value.get(index),
    })
}

/// The table or array at `path`, made when missing.
fn reach<'a>(value: &'a mut Value, path: &[Step]) -> &'a mut Value {
    path.iter().fold(value, |value, step| match step {
        Step::Key(key) => {
            if !value.is_object() {
                *value = Value::Object(Map::new());
            }
            value
                .as_object_mut()
                .expect("an object")
                .entry(key.clone())
                .or_insert(Value::Null)
        }
        Step::Index(index) => {
            if !value.is_array() {
                *value = Value::Array(Vec::new());
            }
            let items = value.as_array_mut().expect("an array");
            while items.len() <= *index {
                items.push(Value::Object(Map::new()));
            }
            &mut items[*index]
        }
    })
}

pub struct Settings {
    app: Rc<App>,
    /// Scrolls the page under the bar.
    scroll: naui::Scroll,
    schema: Value,
    defaults: Value,
    /// The built-in tools, in groups, as `/api/settings` lists them.
    built_in: Value,
    values: RefCell<Value>,
    revision: RefCell<String>,
    /// Where the sections are built.
    body: Stack,
    /// What happened last, under the buttons.
    status: Label,
    save: Button,
    restart: Button,
    /// The expanders open, by path, kept when the sections are built again.
    expanded: Rc<RefCell<HashSet<String>>>,
    /// Every setting is shown, the advanced ones too.
    all: Cell<bool>,
    /// Changes not saved yet.
    dirty: Cell<bool>,
    /// The characters at the top, saved with the file.
    characters: RefCell<Option<Rc<crate::character::Editor>>>,
    /// A save or a restart is under way.
    busy: Cell<bool>,
    /// The labels of number fields that hold something not a number.
    invalid: RefCell<HashSet<String>>,
    /// The API keys typed and not saved yet, by provider.
    #[cfg(target_os = "ios")]
    keys: RefCell<BTreeMap<String, String>>,
    /// The tokens of MCP servers typed and not saved yet, by the server's
    /// index in `mcp_servers`.
    #[cfg(target_os = "ios")]
    tokens: RefCell<BTreeMap<usize, String>>,
    /// The variables that the MCP servers of the file name for their tokens.
    #[cfg(target_os = "ios")]
    named: RefCell<Vec<String>>,
    /// The provider chosen under `[models]`, and the models it listed
    /// last (`None` when it does not list them), to register one.
    models: RefCell<(String, Option<Option<Vec<String>>>)>,
    /// The tools each MCP server offered when ano last connected to it, by
    /// the server's index in `mcp_servers`, to turn on and off.
    tools: RefCell<BTreeMap<usize, ServerTools>>,
    /// While an MCP server's OAuth login waits: set it to cancel the login.
    #[cfg(not(target_arch = "wasm32"))]
    logging_in: RefCell<Option<Rc<Cell<bool>>>>,
}

/// The tools an MCP server offers, as `/api/settings` and `/api/mcp/tools`
/// list them.
struct ServerTools {
    tools: Vec<ServerTool>,
    /// Names in the config that the server does not offer.
    unknown: Vec<String>,
}

struct ServerTool {
    name: String,
    description: String,
    /// Whether the file enables it.
    saved: bool,
    /// Whether the page enables it, which the next save writes.
    enabled: bool,
    /// Whether enabling it has an effect: not for one missing from the
    /// server's `tool_catalog`.
    available: bool,
    /// Whether the policy of the user (`[users]`) allows it.
    allowed: bool,
}

impl ServerTools {
    /// `listed` as the API answers.
    fn from_listed(listed: &Value) -> Self {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
        let tools = listed["tools"].as_array().into_iter().flatten();
        Self {
            tools: tools
                .map(|tool| ServerTool {
                    name: text(&tool["name"]),
                    description: text(&tool["description"]),
                    saved: tool["enabled"] == true,
                    enabled: tool["enabled"] == true,
                    available: tool["available"] != false,
                    allowed: tool["allowed"] != false,
                })
                .collect(),
            unknown: listed["unknown"]
                .as_array()
                .into_iter()
                .flatten()
                .map(text)
                .collect(),
        }
    }

    /// Turn on and off what `before`, the list this one replaces, has
    /// changed and not saved.
    fn keep_changes(&mut self, before: &ServerTools) {
        for tool in &mut self.tools {
            let changed = before
                .tools
                .iter()
                .find(|old| old.name == tool.name && old.enabled != old.saved);
            if let Some(old) = changed {
                tool.enabled = old.enabled && tool.available;
            }
        }
    }

    /// The names the next save turns on (`true`) or off.
    fn changed(&self, enabled: bool) -> Vec<&str> {
        self.tools
            .iter()
            .filter(|tool| tool.enabled != tool.saved && tool.enabled == enabled)
            .map(|tool| tool.name.as_str())
            .collect()
    }
}

/// Ask the server to restart, wait for the new one, and load the page from
/// it.
// ano reads the API keys of the keychain only as it starts.
#[cfg(target_os = "ios")]
pub async fn restart(app: &App) -> Result<(), String> {
    crate::device::restart().await?;
    app.reload();
    Ok(())
}

/// Ask the server to restart, wait for the new one, and load the page from
/// it.
#[cfg(not(target_os = "ios"))]
pub async fn restart(app: &App) -> Result<(), String> {
    let instance = |options: Value| options["instance"].as_str().map(str::to_string);
    let before = api::get("/api/options").await.ok().and_then(instance);
    api::post("/api/restart", &json!({})).await?;
    for _ in 0..60 {
        let second = std::time::Duration::from_secs(1);
        app.ui.tasks().sleep(second).await;
        if let Ok(options) = api::get("/api/options").await {
            let now = instance(options);
            if now.is_some() && now != before {
                app.reload();
                return Ok(());
            }
        }
    }
    Err("ano web を起動したターミナルを確認してください".into())
}

/// Build the page from `settings`, as `/api/settings` returns it.
pub fn build(app: &Rc<App>, settings: &Value) -> naui::Result<Stack> {
    let ui = &app.ui;
    let page = ui.stack(Orientation::Vertical)?;
    page.set_spacing(10.0);
    page.set_padding(Padding::all(16.0));
    page.set_align(Align::Fill);

    // The title is the page's own, over the session (`App::show_settings`).
    let all = ui.checkbox("すべての設定を表示")?;
    all.set_tooltip(Some(
        "上限・保存先・ano serve など、ふだんは変えない設定も表示します",
    ));
    page.append(&all);

    let bar = ui.stack(Orientation::Horizontal)?;
    bar.set_spacing(8.0);
    bar.set_align(Align::Center);
    bar.set_padding(Padding::symmetric(8.0, 16.0));
    let save = ui.button("保存")?;
    save.set_role(ButtonRole::Primary);
    let restart = ui.button("再起動して反映")?;
    restart.set_tooltip(Some(
        "実行中のターンを止め、保存した設定で ano web を起動し直します",
    ));
    let reload = ui.button("読み込み直す")?;
    reload.set_tooltip(Some(
        "保存していない変更を捨てて、設定ファイルを読み直します",
    ));
    bar.append(&save);
    bar.append(&restart);
    bar.append(&reload);
    // Under the buttons, where a message of any length has the width of
    // the page; shown while it says something.
    let status = ui.label("")?;
    status.set_wrap(true);
    status.set_selectable(true);
    status.set_style(TextStyle::Caption);
    status.set_visible(false);
    let status_row = ui.stack(Orientation::Vertical)?;
    status_row.set_align(Align::Fill);
    status_row.set_padding(Padding {
        top: 0.0,
        bottom: 8.0,
        start: 16.0,
        end: 16.0,
    });
    status_row.append(&status);

    let body = ui.stack(Orientation::Vertical)?;
    body.set_spacing(8.0);
    body.set_align(Align::Fill);
    // The characters first, which are changed more often than the file.
    let characters = if app.home_value()["character_enabled"] == true {
        // Under a heading, as the file's sections are.
        let holder = ui.stack(Orientation::Vertical)?;
        holder.set_align(Align::Fill);
        let heading = ui.label("キャラクター")?;
        heading.set_style(TextStyle::Subtitle);
        page.append(&heading);
        page.append(&holder);
        Some(holder)
    } else {
        None
    };
    page.append(&crate::devices::settings(app)?);
    page.append(&body);

    // The bar stays in view above the page, which scrolls.
    let layout = ui.stack(Orientation::Vertical)?;
    layout.set_sizing(Sizing::fill());
    layout.set_align(Align::Center);
    append_capped_centered(ui, &layout, &bar, PAGE_WIDTH)?;
    append_capped_centered(ui, &layout, &status_row, PAGE_WIDTH)?;
    let divider = ui.separator(Orientation::Horizontal)?;
    layout.append(&divider);
    let scroll = app.page_scroll(&page, PAGE_WIDTH)?;
    layout.append(&scroll);

    let this = Rc::new(Settings {
        app: Rc::clone(app),
        scroll,
        schema: settings["schema"].clone(),
        defaults: settings["defaults"].clone(),
        built_in: settings["tools"].clone(),
        values: RefCell::new(Value::Null),
        revision: RefCell::new(String::new()),
        body,
        status,
        save: save.clone(),
        restart: restart.clone(),
        expanded: Rc::new(RefCell::new(HashSet::new())),
        all: Cell::new(false),
        dirty: Cell::new(false),
        characters: RefCell::new(None),
        busy: Cell::new(false),
        invalid: RefCell::new(HashSet::new()),
        #[cfg(target_os = "ios")]
        keys: RefCell::new(Default::default()),
        #[cfg(target_os = "ios")]
        tokens: RefCell::new(Default::default()),
        #[cfg(target_os = "ios")]
        named: RefCell::new(Vec::new()),
        models: RefCell::new((String::new(), None)),
        tools: RefCell::new(BTreeMap::new()),
        #[cfg(not(target_arch = "wasm32"))]
        logging_in: RefCell::new(None),
    });
    this.load(settings);
    app.follow_settings({
        let this = Rc::downgrade(&this);
        move || this.upgrade().is_some_and(|this| this.read_again())
    });
    if let Some(holder) = characters {
        let shown = Rc::downgrade(&this);
        let editor = crate::character::Editor::new(app, &holder, move |text, color| {
            if let Some(this) = shown.upgrade() {
                this.set_status(text, color);
            }
        });
        editor.show(app.take_editing_character());
        *this.characters.borrow_mut() = Some(editor);
    }
    // Not in the body, which is built again on each change: the device's own
    // settings are not the file's.
    #[cfg(target_os = "ios")]
    {
        page.append(&this.heading("この端末")?);
        page.append(&this.speech()?);
        page.append(&this.framed(&crate::device::dictation(app)?)?);
    }
    all.on_toggle({
        let this = Rc::clone(&this);
        move |checked| {
            this.all.set(checked);
            this.render();
        }
    });
    save.on_click({
        let this = Rc::clone(&this);
        move || this.save()
    });
    restart.on_click({
        let this = Rc::clone(&this);
        move || this.confirm_restart()
    });
    reload.on_click({
        let app = Rc::clone(app);
        move || {
            let app = Rc::clone(&app);
            app.clone().spawn(async move { app.show_settings().await });
        }
    });
    Ok(layout)
}

impl Settings {
    /// Take the file's values and revision from `settings`, and build the
    /// sections for them.
    fn load(self: &Rc<Self>, settings: &Value) {
        let mut values = settings["values"].clone();
        if !values.is_object() {
            values = json!({});
        }
        #[cfg(target_os = "ios")]
        {
            *self.named.borrow_mut() = token_envs(&values);
        }
        *self.values.borrow_mut() = values;
        *self.revision.borrow_mut() = settings["revision"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        self.dirty.set(false);
        self.invalid.borrow_mut().clear();
        self.tools.borrow_mut().clear();
        self.take_tools(settings);
        self.render();
    }

    /// Show the file as another device's settings left it. What the user
    /// changed and did not save stays: saving it says that the file is
    /// another. Whether there is such a change.
    fn read_again(self: &Rc<Self>) -> bool {
        let editor = self.characters.borrow().clone();
        let character = editor.is_some_and(|editor| editor.read_again());
        if self.dirty.get() || self.busy.get() {
            return self.dirty.get() || character;
        }
        let this = Rc::clone(self);
        self.app.spawn(async move {
            let settings = api::get("/api/settings").await;
            if let Ok(settings) = settings {
                if !this.dirty.get() && !this.busy.get() {
                    this.load(&settings);
                }
            }
        });
        character
    }

    /// Take the tools the MCP servers offered last from `settings`, keeping
    /// what is turned on and off and not saved.
    fn take_tools(&self, settings: &Value) {
        let mut tools = self.tools.borrow_mut();
        for listed in settings["mcp_tools"].as_array().into_iter().flatten() {
            let index = self.values.borrow()["mcp_servers"]
                .as_array()
                .and_then(|servers| {
                    servers
                        .iter()
                        .position(|server| server["label"] == listed["label"])
                });
            let Some(index) = index else { continue };
            let mut listed = ServerTools::from_listed(listed);
            if let Some(before) = tools.get(&index) {
                listed.keep_changes(before);
            }
            tools.insert(index, listed);
        }
    }

    /// Build the sections again from the values, keeping open what was open
    /// and where the page was scrolled to.
    fn render(self: &Rc<Self>) {
        let top = self.scroll.metrics().y;
        self.body.clear();
        // The fields are made again from the values, so none holds what is
        // not a number any more.
        self.invalid.borrow_mut().clear();
        if let Err(error) = self.build_groups() {
            crate::platform::log_error(&error.to_string());
        }
        // After the new sections are laid out: before that the page is not
        // tall enough to scroll that far, and the position would stop at 0.
        let scroll = self.scroll.clone();
        self.app
            .ui
            .tasks()
            .after(std::time::Duration::ZERO, move || {
                scroll.scroll_to(0.0, top)
            });
    }

    /// The tables under headings of what they are about, folded, with the
    /// tools in groups where `GROUPS` puts `[tools]`.
    fn build_groups(self: &Rc<Self>) -> naui::Result<()> {
        let fields = self.schema.as_array().cloned().unwrap_or_default();
        let find = |key: &str| fields.iter().find(|field| field["key"] == key);
        let mut placed: HashSet<&str> = HashSet::new();

        let groups = self.built_in.as_array().into_iter().flatten();
        placed.extend(
            groups
                .filter(|group| group["feature"] == true)
                .filter_map(|group| group["key"].as_str()),
        );

        for (heading, keys) in GROUPS {
            placed.extend(*keys);
            let built_in = keys.contains(&BUILT_IN);
            let shown: Vec<(&Value, Path)> = keys
                .iter()
                .filter(|key| **key != BUILT_IN)
                .filter_map(|key| Some((find(key)?, vec![Step::Key((*key).into())])))
                .filter(|(field, path)| self.shown(field, path))
                .collect();
            // No heading over nothing.
            if built_in || !shown.is_empty() {
                self.body.append(&self.heading(heading)?);
            }
            if built_in {
                self.body.append(&self.all_tools()?);
            }
            for (field, path) in shown {
                self.body.append(&self.section(field, &path)?);
            }
        }
        // Tables the page does not know a heading for yet.
        for field in &fields {
            let key = field["key"].as_str().unwrap_or_default();
            let path = vec![Step::Key(key.into())];
            if !placed.contains(key) && self.shown(field, &path) {
                self.body.append(&self.section(field, &path)?);
            }
        }
        Ok(())
    }

    /// Whether the page shows `field`, whose value is at `path`: always,
    /// unless it is an advanced one that the file leaves out.
    fn shown(&self, field: &Value, path: &Path) -> bool {
        self.all.get() || field["advanced"] != true || self.value(path).is_some()
    }

    /// Every tool in groups, each folded: the built-in ones as
    /// `/api/settings` groups them, then those of each MCP server.
    fn all_tools(self: &Rc<Self>) -> naui::Result<Stack> {
        let ui = &self.app.ui;
        let card = ui.stack(Orientation::Vertical)?;
        card.set_spacing(8.0);
        card.set_padding(Padding::all(10.0));
        card.set_align(Align::Fill);
        for group in self.built_in.as_array().into_iter().flatten() {
            card.append(&self.tool_group(group)?);
        }
        let servers = self.value(&vec![Step::Key("mcp_servers".into())]);
        let servers = servers.as_ref().and_then(Value::as_array);
        for (index, server) in servers.into_iter().flatten().enumerate() {
            // One without a name is yet to be registered.
            match server["label"].as_str() {
                Some(label) if !label.is_empty() => {
                    card.append(&self.server_group(index, label)?);
                }
                _ => {}
            }
        }
        let unknown: Vec<String> = self
            .disabled_tools()
            .into_iter()
            .filter(|name| {
                let groups = self.built_in.as_array().into_iter().flatten();
                !groups.flat_map(tool_names).any(|known| known == name)
            })
            .collect();
        if !unknown.is_empty() {
            card.append(&self.note(
                &format!("設定でオフにしているのに無いツール: {}", unknown.join("、")),
                TextColor::Warning,
            )?);
        }
        self.framed(&card)
    }

    /// The switch of the feature a group of built-in tools belongs to, a
    /// switch for each tool, and the feature's other settings.
    fn tool_group(self: &Rc<Self>, group: &Value) -> naui::Result<naui::Expander> {
        let ui = &self.app.ui;
        let expander = ui.expander(&self.group_title(group))?;
        expander.set_sizing(Sizing::fill_width());
        let inner = ui.stack(Orientation::Vertical)?;
        inner.set_spacing(10.0);
        inner.set_padding(Padding::all(8.0));
        inner.set_align(Align::Fill);

        let key = group["key"].as_str().unwrap_or_default();
        let path = vec![Step::Key(key.into())];
        let feature = self
            .schema
            .as_array()
            .into_iter()
            .flatten()
            .find(|field| group["feature"] == true && field["key"] == key);
        let fields = || {
            feature
                .and_then(|feature| feature["fields"].as_array())
                .into_iter()
                .flatten()
        };
        if let Some(field) = fields().find(|field| field["key"] == "enabled") {
            let at = with(&path, Step::Key("enabled".into()));
            // The titles, and the features that need it, follow it.
            let toggle =
                self.checkbox(field["label"].as_str().unwrap_or_default(), &at, &at, true)?;
            // Off while what it needs is off, whatever it says.
            toggle.set_enabled(self.has_needs(key));
            toggle.set_tooltip(field["help"].as_str());
            inner.append(&toggle);
            // Why it cannot be turned on.
            if let Some(help) = field["help"].as_str().filter(|_| !self.has_needs(key)) {
                inner.append(&self.under_checkbox(help, TextColor::Secondary)?);
            }
        }

        // While the feature is off its tools show what they go back to, and
        // cannot be changed.
        let usable = feature.is_none() || (self.enabled(key) && self.has_needs(key));
        let disabled = self.disabled_tools();
        for tool in group["tools"].as_array().into_iter().flatten() {
            let name = tool["name"].as_str().unwrap_or_default().to_string();
            // Called by what it does, with its name, as the file has it, in
            // the tooltip. What else stops without it shows while it is off.
            let description = tool["description"].as_str().unwrap_or(&name);
            let (does, without) = description.split_once('。').unwrap_or((description, ""));
            let toggle = ui.checkbox(does)?;
            let on = !disabled.contains(&name);
            toggle.set_tooltip(Some(&name));
            toggle.set_checked(on);
            toggle.set_enabled(usable);
            let item = ui.stack(Orientation::Vertical)?;
            item.set_spacing(2.0);
            item.set_align(Align::Fill);
            item.append(&toggle);
            let without = if without.is_empty() {
                None
            } else {
                let note = self.under_checkbox(without, TextColor::Warning)?;
                note.set_visible(!on);
                item.append(&note);
                Some(note)
            };
            toggle.on_toggle({
                let this = Rc::clone(self);
                move |on| {
                    if let Some(note) = &without {
                        note.set_visible(!on);
                    }
                    let names = with_tool(&this.disabled_tools(), &name, on);
                    this.set(&disabled_path(), names.map(|names| json!(names)));
                }
            });
            inner.append(&item);
        }

        // Where the feature keeps its files, and what it needs to work,
        // which shows while it is on.
        for field in fields().filter(|field| field["key"] != "enabled") {
            let at = with(
                &path,
                Step::Key(field["key"].as_str().unwrap_or_default().into()),
            );
            if self.shown(field, &at)
                && (self.all.get() || self.value(&at).is_some() || self.enabled(key))
            {
                inner.append(&self.field(field, &at, &at)?);
            }
        }
        expander.set_child(&inner);
        self.remember(
            &expander,
            &with(&vec![Step::Key(BUILT_IN.into())], path[0].clone()),
        );
        Ok(expander)
    }

    /// The tools of the MCP server at `index`, and how they are used: whether
    /// at all, and whether each call is approved.
    fn server_group(self: &Rc<Self>, index: usize, label: &str) -> naui::Result<naui::Expander> {
        let ui = &self.app.ui;
        let usable = self.server_enabled(index);
        let title = format!("{label}（MCP）{}", if usable { "" } else { "（オフ）" });
        let expander = ui.expander(&title)?;
        expander.set_sizing(Sizing::fill_width());
        let inner = ui.stack(Orientation::Vertical)?;
        inner.set_spacing(10.0);
        inner.set_padding(Padding::all(8.0));
        inner.set_align(Align::Fill);

        let listed = self.tools.borrow().contains_key(&index);
        let fields = self.schema.as_array().into_iter().flatten();
        let fields = fields
            .filter(|field| field["key"] == "mcp_servers")
            .filter_map(|servers| servers["fields"].as_array())
            .flatten();
        for field in fields {
            let key = field["key"].as_str().unwrap_or_default();
            if !MCP_USE.contains(&key) {
                continue;
            }
            let at = with(&server_path(index), Step::Key(key.into()));
            let defaults = vec![
                Step::Key("mcp_servers".into()),
                Step::Key("*".into()),
                Step::Key(key.into()),
            ];
            match key {
                "enabled" => {
                    let toggle = self.checkbox(
                        field["label"].as_str().unwrap_or_default(),
                        &at,
                        &defaults,
                        true,
                    )?;
                    inner.append(&toggle);
                }
                // The checklist stands for these, and they cannot be changed
                // while the server is off.
                "allowed_tools" | "disabled_tools"
                    if listed || !usable || !(self.all.get() || self.value(&at).is_some()) => {}
                _ => inner.append(&self.field(field, &at, &defaults)?),
            }
        }
        inner.append(&self.tools_row(index)?);
        expander.set_child(&inner);
        self.remember(&expander, &tools_of(index));
        Ok(expander)
    }

    /// The name of a group of built-in tools, and whether its feature is off.
    fn group_title(&self, group: &Value) -> String {
        let label = group["label"].as_str().unwrap_or_default();
        let key = group["key"].as_str().unwrap_or_default();
        if group["feature"] == true && !(self.enabled(key) && self.has_needs(key)) {
            format!("{label}（オフ）")
        } else {
            label.to_string()
        }
    }

    /// The built-in tools `[tools]` turns off.
    fn disabled_tools(&self) -> Vec<String> {
        self.value(&disabled_path())
            .as_ref()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|name| name.as_str().map(str::to_string))
            .collect()
    }

    /// Whether the features that `key` needs are on.
    fn has_needs(&self, key: &str) -> bool {
        NEEDS
            .iter()
            .filter(|(name, _)| *name == key)
            .all(|(_, needs)| needs.iter().all(|need| self.enabled(need)))
    }

    /// A line of small text that explains what is above it.
    fn note(&self, text: &str, color: TextColor) -> naui::Result<Label> {
        let label = self.app.ui.label(text)?;
        label.set_style(TextStyle::Caption);
        label.set_color(color);
        label.set_wrap(true);
        Ok(label)
    }

    /// A [`note`](Self::note) on the checkbox above it, in line with its text.
    fn under_checkbox(&self, text: &str, color: TextColor) -> naui::Result<Stack> {
        let indented = self.app.ui.stack(Orientation::Vertical)?;
        indented.set_align(Align::Fill);
        indented.set_padding(Padding {
            top: 0.0,
            bottom: 0.0,
            start: CHECKBOX_INDENT,
            end: 0.0,
        });
        indented.append(&self.note(text, color)?);
        Ok(indented)
    }

    /// A checkbox for the switch at `path`, which leaves the key out of the
    /// file while it is at its default.
    fn checkbox(
        self: &Rc<Self>,
        label: &str,
        path: &Path,
        defaults: &Path,
        render: bool,
    ) -> naui::Result<naui::Checkbox> {
        let checkbox = self.app.ui.checkbox(label)?;
        let implied = self
            .default(defaults)
            .as_ref()
            .and_then(Value::as_bool)
            .unwrap_or(false);
        checkbox.set_checked(
            self.value(path)
                .as_ref()
                .and_then(Value::as_bool)
                .unwrap_or(implied),
        );
        let this = Rc::clone(self);
        let path = path.clone();
        checkbox.on_toggle(move |checked| {
            this.set(&path, (checked != implied).then(|| json!(checked)));
            if render {
                this.render();
            }
        });
        Ok(checkbox)
    }

    /// Whether the MCP server at `index` is used, as the page sets it now.
    fn server_enabled(&self, index: usize) -> bool {
        self.value(&with(&server_path(index), Step::Key("enabled".into()))) != Some(json!(false))
    }

    /// Whether the feature `key` is on, as the page sets it now.
    fn enabled(&self, key: &str) -> bool {
        let path = vec![Step::Key(key.into()), Step::Key("enabled".into())];
        self.value(&path)
            .or_else(|| self.default(&path))
            .and_then(|value| value.as_bool())
            .unwrap_or(false)
    }

    fn set_status(&self, text: &str, color: TextColor) {
        self.status.set_text(text);
        self.status.set_color(color);
        self.status.set_visible(!text.is_empty());
    }

    fn changed(&self) {
        self.dirty.set(true);
        self.set_status("未保存の変更があります", TextColor::Warning);
    }

    fn value(&self, path: &Path) -> Option<Value> {
        lookup(&self.values.borrow(), path)
            .filter(|value| !value.is_null())
            .cloned()
    }

    /// Set the value at `path`, or leave it out of the file with `None`.
    fn set(&self, path: &Path, value: Option<Value>) {
        self.put(path, value);
        self.changed();
    }

    /// [`set`](Self::set) without saying that there are changes to save.
    fn put(&self, path: &Path, value: Option<Value>) {
        let mut values = self.values.borrow_mut();
        let (last, parent) = path.split_last().expect("a path");
        match value {
            Some(value) => *reach(&mut values, &with(&parent.to_vec(), last.clone())) = value,
            None => {
                if let Some(Value::Object(table)) = lookup_mut(&mut values, parent) {
                    if let Step::Key(key) = last {
                        table.remove(key);
                    }
                }
            }
        }
    }

    /// The default of the key at `defaults`, a path with `*` for entries.
    fn default(&self, defaults: &Path) -> Option<Value> {
        lookup(&self.defaults, defaults)
            .filter(|value| !value.is_null())
            .cloned()
    }

    /// A top-level table of the config file, folded.
    fn section(self: &Rc<Self>, field: &Value, path: &Path) -> naui::Result<Stack> {
        let ui = &self.app.ui;
        let wrapper = ui.stack(Orientation::Vertical)?;
        wrapper.set_align(Align::Fill);
        let expander = ui.expander(field["label"].as_str().unwrap_or_default())?;
        expander.set_sizing(Sizing::fill_width());
        expander.set_tooltip(self.help(field).as_deref());
        let inner = ui.stack(Orientation::Vertical)?;
        inner.set_spacing(6.0);
        inner.set_padding(Padding::all(8.0));
        inner.set_align(Align::Fill);
        self.fill(&inner, field, path, path)?;
        expander.set_child(&inner);
        self.remember(&expander, path);
        wrapper.append(&expander);
        self.framed(&wrapper)
    }

    /// `content` in a frame of its own: a section, a table, an entry.
    fn framed(&self, content: &Stack) -> naui::Result<Stack> {
        let frame = self.app.ui.group("")?;
        frame.set_padding(Padding::all(4.0));
        frame.set_child(content);
        let outer = self.app.ui.stack(Orientation::Vertical)?;
        outer.set_align(Align::Fill);
        outer.append(&frame);
        Ok(outer)
    }

    /// Keep `expander` open across builds while the user keeps it open.
    fn remember(&self, expander: &naui::Expander, path: &Path) {
        let name = key(path);
        expander.set_expanded(self.expanded.borrow().contains(&name));
        let expanded = Rc::clone(&self.expanded);
        expander.on_toggle(move |open| {
            let mut expanded = expanded.borrow_mut();
            if open {
                expanded.insert(name.clone());
            } else {
                expanded.remove(&name);
            }
        });
    }

    /// The inside of a table, a named table, or an array of tables at `path`.
    fn fill(
        self: &Rc<Self>,
        container: &Stack,
        field: &Value,
        path: &Path,
        defaults: &Path,
    ) -> naui::Result<()> {
        match field["kind"].as_str() {
            Some("table") => {
                for inner in field["fields"].as_array().into_iter().flatten() {
                    let name = inner["key"].as_str().unwrap_or_default().to_string();
                    let at = with(path, Step::Key(name.clone()));
                    if self.shown(inner, &at) {
                        container.append(&self.field(
                            inner,
                            &at,
                            &with(defaults, Step::Key(name)),
                        )?);
                        if inner["kind"] == "model" {
                            if let Some(note) = self.model_note(inner, &at)? {
                                container.append(&note);
                            }
                        }
                    }
                }
            }
            Some("named") => self.named(container, field, path, defaults)?,
            Some("list") => self.list(container, field, path, defaults)?,
            _ => {}
        }
        Ok(())
    }

    /// What `field` means, and that it is not shared with the other devices
    /// where there are some.
    fn help(&self, field: &Value) -> Option<String> {
        let help = field["help"].as_str().unwrap_or_default();
        let own = field["local"] == true && self.app.shares_settings();
        let own = own.then_some("このデバイスだけの設定です。");
        let said: Vec<&str> = [Some(help).filter(|help| !help.is_empty()), own]
            .into_iter()
            .flatten()
            .collect();
        (!said.is_empty()).then(|| said.join("\n"))
    }

    /// One key: its name on the left and its input on the right; what it
    /// means is in the tooltip.
    fn field(self: &Rc<Self>, field: &Value, path: &Path, defaults: &Path) -> naui::Result<Stack> {
        let ui = &self.app.ui;
        let label = field["label"].as_str().unwrap_or_default();
        let help = self.help(field);
        let help = help.as_deref();
        let value = self.value(path);
        let default = self.default(defaults);
        match field["kind"].as_str().unwrap_or_default() {
            "table" | "named" | "list" => {
                let group = ui.stack(Orientation::Vertical)?;
                group.set_spacing(6.0);
                group.set_padding(Padding::all(10.0));
                group.set_align(Align::Fill);
                let caption = self.caption(label)?;
                caption.set_tooltip(help);
                group.append(&caption);
                self.fill(&group, field, path, defaults)?;
                self.framed(&group)
            }
            kind => {
                let row = self.row(help)?;
                let name = self.row_name(label)?;
                // A switch says its name itself.
                name.set_visible(kind != "bool");
                row.append(&name);
                if kind == "bool" {
                    // The models to choose say when their provider is off,
                    // and an MCP server takes no token along with OAuth.
                    let render = match path.as_slice() {
                        [Step::Key(table), ..] if table == "providers" => true,
                        [Step::Key(table), _, Step::Key(key)] => {
                            // A server that is off keeps its tools as they are.
                            table == "mcp_servers" && (key == "oauth" || key == "enabled")
                        }
                        _ => false,
                    };
                    row.append(&self.checkbox(label, path, defaults, render)?);
                } else {
                    self.input(&row, kind, field, path, value, default)?;
                }
                Ok(row)
            }
        }
    }

    /// The row of a key: its name to the left of the input, above it on a
    /// narrow screen.
    fn row(&self, help: Option<&str>) -> naui::Result<Stack> {
        let row = self.app.ui.stack(Orientation::Vertical)?;
        row.set_spacing(4.0);
        row.set_align(Align::Fill);
        row.set_sizing(Sizing::fill_width());
        row.set_breakpoint(Some(naui::Breakpoint::new(520.0, Orientation::Horizontal)));
        row.set_tooltip(help);
        Ok(row)
    }

    fn row_name(&self, label: &str) -> naui::Result<Label> {
        let name = self.app.ui.label(label)?;
        name.set_color(TextColor::Secondary);
        name.set_sizing(Sizing::new().width(naui::Length::Fixed(210.0)));
        Ok(name)
    }

    /// The input of a key that holds a value.
    fn input(
        self: &Rc<Self>,
        row: &Stack,
        kind: &str,
        field: &Value,
        path: &Path,
        value: Option<Value>,
        default: Option<Value>,
    ) -> naui::Result<()> {
        let ui = &self.app.ui;
        let this = Rc::clone(self);
        let path = path.clone();
        match kind {
            "choice" => {
                let options: Vec<String> = field["options"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect();
                let shown = |option: &str| {
                    let index = options.iter().position(|name| name == option);
                    index
                        .and_then(|index| field["option_labels"][index].as_str())
                        .unwrap_or(option)
                        .to_string()
                };
                let first = match default.as_ref().and_then(Value::as_str) {
                    Some(default) => format!("既定（{}）", shown(default)),
                    None => "指定なし".to_string(),
                };
                let mut choices = vec![Choice::unset(first)];
                choices.extend(
                    options
                        .iter()
                        .map(|option| Choice::of(option, &shown(option))),
                );
                let combo = this.choice(field, &path, choices, false)?;
                append_capped(ui, row, &combo, 360.0)?;
            }
            "model" => {
                let default = default.as_ref().and_then(Value::as_str);
                let choices = model_choices(&self.values.borrow(), field, text(&value), default);
                // Chosen again, the note under it may no longer hold.
                let combo = this.choice(field, &path, choices, true)?;
                append_capped(ui, row, &combo, 560.0)?;
            }
            "provider" => {
                let (names, labels) = self.listing_providers();
                let mut choices = vec![Choice::unset("指定なし".into())];
                choices.extend(
                    names
                        .iter()
                        .zip(&labels)
                        .map(|(name, label)| Choice::of(name, label)),
                );
                Choice::keep(&mut choices, text(&value), "見つかりません");
                // Whether a model can be used goes by its provider.
                let combo = this.choice(field, &path, choices, true)?;
                append_capped(ui, row, &combo, 360.0)?;
            }
            "long_text" | "strings" | "pairs" => {
                let text = match (kind, &value) {
                    (_, None) => String::new(),
                    ("strings", Some(value)) => lines(value),
                    ("pairs", Some(Value::Object(pairs))) => pairs
                        .iter()
                        .map(|(name, value)| {
                            format!("{name}={}", value.as_str().unwrap_or_default())
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                    (_, Some(value)) => value.as_str().unwrap_or_default().to_string(),
                };
                let area = ui.text_area(&text)?;
                area.set_sizing(Sizing::fill_width().min_height(80.0));
                area.set_accessible_label(field["label"].as_str());
                let placeholder = match (kind, &default) {
                    ("strings", Some(default)) => lines(default),
                    ("strings", None) => "1行に1つ".to_string(),
                    ("pairs", _) => "名前=値（1行に1つ）".to_string(),
                    _ => String::new(),
                };
                area.set_placeholder(&placeholder);
                let kind = kind.to_string();
                area.on_change(move |text| {
                    let value = match kind.as_str() {
                        "strings" => {
                            let items: Vec<&str> = text
                                .lines()
                                .map(str::trim)
                                .filter(|line| !line.is_empty())
                                .collect();
                            (!items.is_empty()).then(|| json!(items))
                        }
                        "pairs" => {
                            let pairs: Map<String, Value> = text
                                .lines()
                                .filter_map(|line| line.split_once('='))
                                .map(|(name, value)| (name.trim().to_string(), json!(value.trim())))
                                .filter(|(name, _)| !name.is_empty())
                                .collect();
                            (!pairs.is_empty()).then_some(Value::Object(pairs))
                        }
                        _ => (!text.trim().is_empty()).then(|| json!(text)),
                    };
                    this.set(&path, value);
                });
                row.append(&area);
            }
            _ => {
                let text = match &value {
                    Some(Value::String(text)) => text.clone(),
                    Some(Value::Number(number)) => number.to_string(),
                    _ => String::new(),
                };
                let input = ui.text_input(&text)?;
                input.set_accessible_label(field["label"].as_str());
                if let Some(default) = &default {
                    input.set_placeholder(&match default {
                        Value::String(text) => text.clone(),
                        other => other.to_string(),
                    });
                }
                let integer = kind == "integer";
                let label = field["label"].as_str().unwrap_or_default().to_string();
                input.on_change(move |text| {
                    let text = text.trim();
                    let number = text.parse::<i64>();
                    if integer && !text.is_empty() && number.is_err() {
                        this.invalid.borrow_mut().insert(label.clone());
                    } else {
                        this.invalid.borrow_mut().remove(&label);
                    }
                    if text.is_empty() {
                        this.set(&path, None);
                    } else if !integer {
                        this.set(&path, Some(json!(text)));
                    } else {
                        match text.parse::<i64>() {
                            Ok(number) => this.set(&path, Some(json!(number))),
                            Err(_) => this.set_status(
                                &format!("「{label}」には整数を入力してください"),
                                TextColor::Danger,
                            ),
                        }
                    }
                });
                append_capped(ui, row, &input, 560.0)?;
            }
        }
        Ok(())
    }

    /// A combo box of `choices` for the key at `path`, on the one it holds;
    /// with `render`, choosing builds the sections again.
    fn choice(
        self: &Rc<Self>,
        field: &Value,
        path: &Path,
        choices: Vec<Choice>,
        render: bool,
    ) -> naui::Result<naui::ComboBox> {
        let combo = self.app.ui.combo_box()?;
        let labels: Vec<&str> = choices.iter().map(|choice| choice.label.as_str()).collect();
        combo.set_items(&labels);
        let value = self.value(path);
        let current = text(&value);
        combo.set_selected(
            choices
                .iter()
                .position(|choice| choice.value.as_deref() == current)
                .unwrap_or(0),
        );
        combo.set_accessible_label(field["label"].as_str());
        let this = Rc::clone(self);
        let path = path.clone();
        combo.on_select(move |index| {
            let Some(choice) = choices.get(index) else {
                return;
            };
            this.set(&path, choice.value.as_ref().map(|value| json!(value)));
            if render {
                this.render();
            }
        });
        Ok(combo)
    }

    /// Under a choice of a model: that the chosen one cannot be used, and
    /// what happens then, or that there is none to choose yet.
    fn model_note(&self, field: &Value, path: &Path) -> naui::Result<Option<Label>> {
        let values = self.values.borrow();
        let value = lookup(&values, path);
        let off = value
            .and_then(Value::as_str)
            .and_then(|name| model_off(&values, name));
        let role = matches!(path.as_slice(), [_, Step::Key(table), _] if table == "roles");
        let (note, color) = match off {
            Some(off) if role => {
                let unset = field["unset"].as_str().unwrap_or_default();
                (
                    format!("{off}のため使えません。「{unset}」として動きます"),
                    TextColor::Warning,
                )
            }
            Some(off) => (
                format!("{off}のため使えません。ほかのモデルを選んでください"),
                TextColor::Danger,
            ),
            None if field["unregistered"] == true && registered_models(&values).is_empty() => (
                "「モデル」に登録すると、ここから選べます".to_string(),
                TextColor::Secondary,
            ),
            None => return Ok(None),
        };
        let label = self.app.ui.label(&note)?;
        label.set_style(TextStyle::Caption);
        label.set_color(color);
        label.set_wrap(true);
        Ok(Some(label))
    }

    /// Tables by name: one folded part per entry, and a row to add one.
    fn named(
        self: &Rc<Self>,
        container: &Stack,
        field: &Value,
        path: &Path,
        defaults: &Path,
    ) -> naui::Result<()> {
        let ui = &self.app.ui;
        let names: Vec<String> = self
            .value(path)
            .and_then(|value| {
                value
                    .as_object()
                    .map(|table| table.keys().cloned().collect())
            })
            .unwrap_or_default();
        let providers = matches!(path.as_slice(), [Step::Key(key)] if key == "providers");
        for name in names {
            let entry = with(path, Step::Key(name.clone()));
            let entry_defaults = with(defaults, Step::Key("*".into()));
            #[cfg(target_os = "ios")]
            let mut field = field.clone();
            // On a phone the API key is typed in, and the name it is kept
            // under is ano's to choose (`key_env`).
            #[cfg(target_os = "ios")]
            if providers {
                if let Some(fields) = field["fields"].as_array_mut() {
                    fields.retain(|field| field["key"] != "api_key_env");
                }
            }
            #[cfg(target_os = "ios")]
            let field = &field;
            container.append(&self.entry(&name, field, &entry, &entry_defaults, true, {
                let this = Rc::clone(self);
                let entry = entry.clone();
                let name = name.clone();
                move || {
                    if providers {
                        this.remove_provider(&name);
                    } else {
                        this.set(&entry, None);
                        this.render();
                    }
                }
            })?);
        }
        // A model is added by choosing it from what a provider lists.
        if matches!(path.as_slice(), [Step::Key(key)] if key == "models") {
            container.append(&self.models_row()?);
            return Ok(());
        }
        let add = ui.stack(Orientation::Horizontal)?;
        add.set_spacing(8.0);
        add.set_align(Align::Center);
        let name = ui.text_input("")?;
        name.set_placeholder("新しい名前");
        name.set_accessible_label(Some("追加する名前"));
        name.set_sizing(Sizing::fill_width().max_width(280.0));
        let button = ui.button("追加")?;
        add.append(&name);
        add.append(&button);
        button.on_click({
            let this = Rc::clone(self);
            let path = path.clone();
            let name = name.clone();
            move || {
                let new = name.text().trim().to_string();
                if new.is_empty() {
                    this.set_status("追加する名前を入力してください", TextColor::Danger);
                    return;
                }
                let entry = with(&path, Step::Key(new.clone()));
                if this.value(&entry).is_some() {
                    this.set_status(&format!("「{new}」はもうあります"), TextColor::Danger);
                    return;
                }
                this.set(&entry, Some(json!({})));
                this.expanded.borrow_mut().insert(key(&entry));
                this.render();
            }
        });
        container.append(&add);
        Ok(())
    }

    /// An array of tables: one folded part per item, and a button to add one.
    fn list(
        self: &Rc<Self>,
        container: &Stack,
        field: &Value,
        path: &Path,
        defaults: &Path,
    ) -> naui::Result<()> {
        let ui = &self.app.ui;
        let count = self
            .value(path)
            .and_then(|value| value.as_array().map(Vec::len))
            .unwrap_or(0);
        let title = field["title"].as_str().unwrap_or_default();
        let item_defaults = with(defaults, Step::Key("*".into()));
        for index in 0..count {
            let item = with(path, Step::Index(index));
            let name = self
                .value(&with(&item, Step::Key(title.into())))
                .and_then(|value| value.as_str().map(str::to_string))
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| format!("{}（名前なし）", index + 1));
            container.append(&self.entry(&name, field, &item, &item_defaults, true, {
                let this = Rc::clone(self);
                let path = path.clone();
                move || {
                    let servers = key(&path) == "mcp_servers";
                    // What is under way goes by the servers' indexes.
                    if servers && this.busy.get() {
                        this.set_status(
                            "保存や接続が終わってから削除してください",
                            TextColor::Warning,
                        );
                        return;
                    }
                    if let Some(Value::Array(items)) =
                        lookup_mut(&mut this.values.borrow_mut(), &path)
                    {
                        if index < items.len() {
                            items.remove(index);
                        }
                    }
                    if servers {
                        // The servers after it move up by one.
                        without_index(&mut this.tools.borrow_mut(), index);
                        #[cfg(target_os = "ios")]
                        without_index(&mut this.tokens.borrow_mut(), index);
                        let mut expanded = this.expanded.borrow_mut();
                        *expanded = without_item(&expanded, &key(&path), index);
                    }
                    this.changed();
                    this.render();
                }
            })?);
        }
        let row = ui.stack(Orientation::Horizontal)?;
        let add = ui.button("追加")?;
        row.append(&add);
        add.on_click({
            let this = Rc::clone(self);
            let path = path.clone();
            move || {
                let item = with(&path, Step::Index(count));
                this.set(&item, Some(json!({})));
                this.expanded.borrow_mut().insert(key(&item));
                this.render();
            }
        });
        container.append(&row);
        Ok(())
    }

    /// One entry of a named table or item of an array of tables, folded,
    /// with a button that removes it when it is `removable`.
    fn entry(
        self: &Rc<Self>,
        name: &str,
        field: &Value,
        path: &Path,
        defaults: &Path,
        removable: bool,
        remove: impl FnMut() + 'static,
    ) -> naui::Result<Stack> {
        let ui = &self.app.ui;
        let wrapper = ui.stack(Orientation::Vertical)?;
        wrapper.set_align(Align::Fill);
        let expander = ui.expander(name)?;
        expander.set_sizing(Sizing::fill_width());
        let inner = ui.stack(Orientation::Vertical)?;
        inner.set_spacing(10.0);
        inner.set_padding(Padding::all(8.0));
        inner.set_align(Align::Fill);
        // The entry's keys, as if it were a table of its own.
        let mut table = json!({"kind": "table", "fields": field["fields"]});
        if matches!(path.as_slice(), [Step::Key(table), Step::Index(_)] if table == "mcp_servers") {
            // How its tools are used is among the tools.
            if let Some(fields) = table["fields"].as_array_mut() {
                fields
                    .retain(|field| !MCP_USE.contains(&field["key"].as_str().unwrap_or_default()));
            }
            self.registration(&inner, &table, path, defaults)?;
        } else {
            self.fill(&inner, &table, path, defaults)?;
        }
        #[cfg(target_os = "ios")]
        if let [Step::Key(table), Step::Key(_)] = path.as_slice() {
            if table == "providers" {
                inner.append(&self.key_row(path)?);
            }
        }
        if removable {
            let actions = ui.stack(Orientation::Horizontal)?;
            let delete = ui.button("削除")?;
            delete.set_role(ButtonRole::Destructive);
            delete.set_accessible_label(Some(&format!("「{name}」を削除")));
            delete.set_tooltip(Some("保存すると設定ファイルから消えます"));
            delete.on_click(remove);
            actions.append(&delete);
            inner.append(&actions);
        }
        expander.set_child(&inner);
        self.remember(&expander, path);
        wrapper.append(&expander);
        self.framed(&wrapper)
    }

    /// What registers the MCP server at `path`: one field for its URL or
    /// command, which tells how to connect, and below it only the keys that
    /// apply to that connection.
    fn registration(
        self: &Rc<Self>,
        container: &Stack,
        table: &Value,
        path: &Path,
        defaults: &Path,
    ) -> naui::Result<()> {
        let ui = &self.app.ui;
        let misplaced = self.note("", TextColor::Warning)?;
        let mut target = None;
        #[cfg(target_os = "ios")]
        let mut token = None;
        let mut rows: Vec<(String, Stack)> = Vec::new();
        for field in table["fields"].as_array().into_iter().flatten() {
            let key = field["key"].as_str().unwrap_or_default();
            let at = with(path, Step::Key(key.into()));
            let row = match key {
                "command" => continue,
                "url" => {
                    let field = json!({
                        "key": "url",
                        "label": if cfg!(target_os = "ios") { "URL" } else { "URL またはコマンド" },
                        "help": if cfg!(target_os = "ios") {
                            "MCP サーバーの URL です"
                        } else {
                            "URL ならそのサーバーに接続し、それ以外はコマンドとして起動します。URL には ${VAR} で環境変数を埋め込めます"
                        },
                    });
                    let (row, input) = self.target_input(&field, path)?;
                    container.append(&row);
                    container.append(&misplaced);
                    target = Some(input);
                    continue;
                }
                "transport" => {
                    let server = self.value(path).unwrap_or_default();
                    let through_api =
                        server["url"].is_string() && Connection::of(&server) == Connection::Api;
                    if !self.all.get() && !through_api {
                        continue;
                    }
                    let toggle = ui.checkbox(field["label"].as_str().unwrap_or_default())?;
                    toggle.set_checked(through_api);
                    toggle.on_toggle({
                        let this = Rc::clone(self);
                        move |on| {
                            // A tool catalog alone stands for the API.
                            let direct = (!server["tool_catalog"].is_null())
                                .then(|| json!("streamable_http"));
                            this.set(&at, if on { Some(json!("responses")) } else { direct });
                            this.render();
                        }
                    });
                    let row = ui.stack(Orientation::Vertical)?;
                    row.set_tooltip(field["help"].as_str());
                    row.append(&toggle);
                    row
                }
                // A phone has no variables to name: the token is typed in.
                #[cfg(target_os = "ios")]
                "authorization_env" => {
                    let (row, input, delete) = self.token_row(path)?;
                    token = Some((input, delete));
                    row
                }
                _ if !self.shown(field, &at) => continue,
                _ => self.field(field, &at, &with(defaults, Step::Key(key.into())))?,
            };
            container.append(&row);
            rows.push((key.to_string(), row));
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let login = self.login_row(path)?;
            container.append(&login);
            rows.push((LOGIN.to_string(), login));
        }

        let update = Rc::new({
            let this = Rc::clone(self);
            let path = path.clone();
            move || {
                let server = this.value(&path).unwrap_or_default();
                for (key, row) in &rows {
                    row.set_visible(if key == LOGIN {
                        // Not to one that takes a token instead.
                        applies("oauth", &server)
                            && (server["oauth"] == true || server["authorization_env"].is_null())
                    } else {
                        applies(key, &server)
                    });
                }
                let command = server["command"].as_str().unwrap_or_default().trim();
                let problem = if Connection::of(&server) != Connection::Command {
                    ""
                } else if like_url(command) {
                    "URL は http:// か https:// から書いてください"
                } else if server["args"].is_null() && command.contains(char::is_whitespace) {
                    "引数は「引数」に1行に1つずつ書いてください"
                } else {
                    ""
                };
                misplaced.set_text(problem);
                misplaced.set_visible(!problem.is_empty());
            }
        });
        update();
        #[cfg(target_os = "ios")]
        if let (Some((input, delete)), [_, Step::Index(index)]) = (token, path.as_slice()) {
            let index = *index;
            let changed = {
                let this = Rc::clone(self);
                let update = Rc::clone(&update);
                let delete = delete.clone();
                move |text: &str| {
                    this.type_token(index, text);
                    delete.set_visible(!text.is_empty());
                    update();
                }
            };
            input.on_change({
                let changed = changed.clone();
                move |text| changed(text.trim())
            });
            delete.on_click(move || {
                input.set_text("");
                input.set_placeholder(NO_TOKEN);
                changed("");
            });
        }
        if let Some(input) = target {
            let this = Rc::clone(self);
            let path = path.clone();
            input.on_change(move |text| {
                let text = text.trim();
                for key in ["url", "command"] {
                    let own = !text.is_empty() && key == target_key(text);
                    this.set(
                        &with(&path, Step::Key(key.into())),
                        own.then(|| json!(text)),
                    );
                }
                update();
            });
        }
        Ok(())
    }

    /// The row with the URL or command of the MCP server at `path`.
    fn target_input(&self, field: &Value, path: &Path) -> naui::Result<(Stack, naui::TextInput)> {
        let ui = &self.app.ui;
        let label = field["label"].as_str().unwrap_or_default();
        let row = self.row(field["help"].as_str())?;
        row.append(&self.row_name(label)?);
        let value = self.value(path).unwrap_or_default();
        let text = value["command"].as_str().or(value["url"].as_str());
        let input = ui.text_input(text.unwrap_or_default())?;
        input.set_accessible_label(Some(label));
        input.set_placeholder(if cfg!(target_os = "ios") {
            "https://example.com/mcp"
        } else {
            "https://example.com/mcp または npx"
        });
        append_capped(ui, &row, &input, 560.0)?;
        Ok((row, input))
    }

    /// The heading of a group of tables.
    fn heading(&self, text: &str) -> naui::Result<Label> {
        let label = self.app.ui.label(text)?;
        label.set_style(TextStyle::Subtitle);
        Ok(label)
    }

    fn caption(&self, text: &str) -> naui::Result<Label> {
        let label = self.app.ui.label(text)?;
        label.set_style(TextStyle::Heading);
        label.set_color(TextColor::Secondary);
        Ok(label)
    }

    fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        self.save.set_enabled(!busy);
        self.restart.set_enabled(!busy);
    }

    fn save(self: &Rc<Self>) {
        if self.busy.get() {
            return;
        }
        self.set_busy(true);
        let this = Rc::clone(self);
        self.app.spawn(async move {
            // The characters first: they take effect without a restart.
            let file_changed = this.dirty.get();
            let editor = this.characters.borrow().clone();
            let character_saved = match editor {
                Some(editor) => match editor.store().await {
                    Ok(saved) => saved,
                    Err(error) => {
                        this.set_status(
                            &format!("キャラクターを保存できませんでした: {error}"),
                            TextColor::Danger,
                        );
                        this.set_busy(false);
                        return;
                    }
                },
                None => false,
            };
            if character_saved && !file_changed {
                this.set_status(
                    "保存しました。キャラクターは新しい会話から反映されます",
                    TextColor::Success,
                );
            } else if this.store().await {
                this.set_status(
                    "保存しました。「再起動して反映」で使い始めます",
                    TextColor::Success,
                );
            } else {
                this.set_busy(false);
                return;
            }
            this.set_busy(false);
            this.app.share_settings();
        });
    }

    /// Write the file, and in the iOS app the keychain. Whether it went
    /// well; what went wrong is in the status.
    async fn store(self: &Rc<Self>) -> bool {
        if let Some(label) = self.invalid.borrow().iter().next() {
            self.set_status(
                &format!("「{label}」には整数を入力してください"),
                TextColor::Danger,
            );
            return false;
        }
        self.set_status("保存しています…", TextColor::Secondary);
        #[cfg(target_os = "ios")]
        if let Err(error) = self.normalize_urls() {
            self.set_status(&error, TextColor::Danger);
            return false;
        }
        #[cfg(target_os = "ios")]
        self.name_keys();
        // Only in what is sent: when it is not saved, what was typed stays.
        let mut values = self.values.borrow().clone();
        settle_servers(&mut values);
        #[cfg(target_os = "ios")]
        let tokens = typed_tokens(&values, &self.tokens.borrow());
        let mcp_tools: Vec<Value> = self
            .tools
            .borrow()
            .iter()
            .map(|(server, listed)| {
                json!({
                    "server": server,
                    "enable": listed.changed(true),
                    "disable": listed.changed(false),
                })
            })
            .filter(|choice| choice["enable"] != json!([]) || choice["disable"] != json!([]))
            .collect();
        let body = json!({
            "revision": *self.revision.borrow(),
            "values": values,
            "mcp_tools": mcp_tools,
        });
        match api::put_detailed("/api/settings", &body).await {
            Ok(settings) => {
                // Under the names the saved file gives the providers.
                #[cfg(target_os = "ios")]
                let mut keys = self.typed_keys();
                #[cfg(target_os = "ios")]
                keys.extend(tokens);
                #[cfg(target_os = "ios")]
                let named = self.named.borrow().clone();
                self.load(&settings);
                #[cfg(target_os = "ios")]
                if let Err(error) = self.store_keys(&keys, &named) {
                    self.set_status(
                        &format!("API キーや認証トークンを保存できませんでした: {error}"),
                        TextColor::Danger,
                    );
                    return false;
                }
                true
            }
            Err((error, _)) => {
                self.set_status(&format!("保存できませんでした: {error}"), TextColor::Danger);
                false
            }
        }
    }

    fn confirm_restart(self: &Rc<Self>) {
        if self.busy.get() {
            return;
        }
        let Ok(dialog) = self.app.ui.dialog("ano web を再起動しますか？") else {
            return;
        };
        dialog.set_message(if self.dirty.get() {
            "保存していない変更は反映されず、捨てられます。実行中のターンは止まります。"
        } else {
            "保存した設定で起動し直します。実行中のターンは止まります（保存しているセッションは再起動後も開けます）。"
        });
        dialog.set_buttons(DialogButtons::new().primary("再起動").cancel("キャンセル"));
        let this = Rc::clone(self);
        dialog.on_response(move |response| {
            if response == DialogResponse::Primary {
                this.restart();
            }
        });
        dialog.open();
    }

    /// Restart ano with the saved file.
    fn restart(self: &Rc<Self>) {
        self.set_busy(true);
        self.set_status("再起動しています…", TextColor::Secondary);
        let this = Rc::clone(self);
        self.app.spawn(async move {
            if let Err(error) = restart(&this.app).await {
                this.set_status(
                    &format!("再起動できませんでした: {error}"),
                    TextColor::Danger,
                );
                this.set_busy(false);
            }
        });
    }

    /// Under `[models]`: a provider to choose, the button that lists its
    /// models, and once listed, the models to register one of. A provider
    /// that lists none takes a name typed instead.
    fn models_row(self: &Rc<Self>) -> naui::Result<Stack> {
        let ui = &self.app.ui;
        let row = ui.stack(Orientation::Vertical)?;
        row.set_spacing(6.0);
        row.set_align(Align::Fill);
        let (providers, labels) = self.listing_providers();
        let (chosen, listed) = self.models.borrow().clone();
        let enabled = |name: &&String| {
            self.value(&vec![
                Step::Key("providers".into()),
                Step::Key((*name).clone()),
                Step::Key("enabled".into()),
            ]) != Some(json!(false))
        };
        let first = || providers.iter().find(enabled).or(providers.first());
        // What another provider listed, such as one removed since, is not a
        // model of this one.
        let listed = listed.filter(|_| providers.contains(&chosen));
        let Some(chosen) = providers
            .iter()
            .find(|name| **name == chosen)
            .or_else(first)
            .cloned()
        else {
            let hint = ui.label("先に「接続先」を追加してください")?;
            hint.set_style(TextStyle::Caption);
            row.append(&hint);
            return Ok(row);
        };
        let line = ui.stack(Orientation::Horizontal)?;
        line.set_spacing(8.0);
        line.set_align(Align::Center);
        let provider = ui.combo_box()?;
        let shown: Vec<&str> = labels.iter().map(String::as_str).collect();
        provider.set_items(&shown);
        provider.set_accessible_label(Some("モデルを選ぶ接続先"));
        provider.set_sizing(Sizing::fill_width().max_width(280.0));
        if let Some(index) = providers.iter().position(|name| *name == chosen) {
            provider.set_selected(index);
        }
        provider.on_select({
            let this = Rc::clone(self);
            let providers = providers.clone();
            move |index| {
                if let Some(name) = providers.get(index) {
                    *this.models.borrow_mut() = (name.clone(), None);
                    this.render();
                }
            }
        });
        let list = ui.button("モデルの一覧を取得")?;
        list.set_tooltip(Some(
            "設定を保存して接続先に接続し、モデルを一覧にします。選んだモデルを「モデル」に登録します",
        ));
        list.on_click({
            let this = Rc::clone(self);
            let chosen = chosen.clone();
            move || {
                let this = Rc::clone(&this);
                let chosen = chosen.clone();
                this.app
                    .clone()
                    .spawn(async move { this.list_models(&chosen).await });
            }
        });
        line.append(&provider);
        line.append(&list);
        row.append(&line);
        match listed {
            Some(Some(models)) if !models.is_empty() => {
                let combo = ui.combo_box()?;
                let names: Vec<&str> = models.iter().map(String::as_str).collect();
                combo.set_items(&names);
                combo.set_accessible_label(Some("接続先のモデル"));
                combo.clear_selection();
                let this = Rc::clone(self);
                combo.on_select(move |index| {
                    if let Some(name) = models.get(index) {
                        this.register(&chosen, name);
                    }
                });
                append_capped(ui, &row, &combo, 560.0)?;
            }
            Some(None) => {
                let typed = ui.stack(Orientation::Horizontal)?;
                typed.set_spacing(8.0);
                typed.set_align(Align::Center);
                let name = ui.text_input("")?;
                name.set_placeholder("モデル名");
                name.set_accessible_label(Some("登録するモデル名"));
                name.set_sizing(Sizing::fill_width().max_width(280.0));
                let add = ui.button("登録")?;
                add.on_click({
                    let this = Rc::clone(self);
                    let name = name.clone();
                    move || {
                        let model = name.text().trim().to_string();
                        if model.is_empty() {
                            this.set_status("モデル名を入力してください", TextColor::Danger);
                        } else {
                            this.register(&chosen, &model);
                        }
                    }
                });
                typed.append(&name);
                typed.append(&add);
                row.append(&typed);
            }
            _ => {}
        }
        Ok(row)
    }

    /// The providers of the page, and how the list shows them.
    fn listing_providers(&self) -> (Vec<String>, Vec<String>) {
        let providers = match self.value(&vec![Step::Key("providers".into())]) {
            Some(Value::Object(providers)) => providers,
            _ => Default::default(),
        };
        providers
            .into_iter()
            .map(|(name, provider)| {
                let label = if provider["enabled"] == false {
                    format!("{name}（オフ）")
                } else {
                    name.clone()
                };
                (name, label)
            })
            .unzip()
    }

    /// Take the provider `name` off the page, with what is only of use with
    /// it, and say so: nothing is written until the page is saved.
    fn remove_provider(self: &Rc<Self>, name: &str) {
        #[cfg(target_os = "ios")]
        self.keys.borrow_mut().remove(&key(&vec![
            Step::Key("providers".into()),
            Step::Key(name.into()),
        ]));
        let removed = without_provider(&mut self.values.borrow_mut(), name);
        self.changed();
        self.render();
        let mut said = format!("「{name}」を外しました");
        if removed.models > 0 {
            said = format!("「{name}」と、そのモデル {} 件を外しました", removed.models);
        }
        if removed.agent {
            said += "。エージェントのモデルを「モデル」から選んでください";
        }
        if !removed.roles.is_empty() {
            let roles: Vec<&str> = removed
                .roles
                .iter()
                .map(|role| match role.as_str() {
                    "delegate" => "サブエージェント",
                    "review" => "レビュー",
                    "approval" => "承認",
                    "triage" => "振り分け",
                    other => other,
                })
                .collect();
            said += &format!(
                "。{}は、エージェントと同じモデルになります",
                roles.join("・")
            );
        }
        self.set_status(
            &format!("{said}（「保存」で反映します）"),
            TextColor::Warning,
        );
    }

    /// Register `model` of `provider` under `[models]` (as `MODEL@PROVIDER`
    /// when another provider's entry has the name), and make it the model
    /// of `[agent]` while that names no registered one.
    fn register(self: &Rc<Self>, provider: &str, model: &str) {
        let registered = |this: &Self, name: &str| {
            ["models", "presets"].iter().any(|table| {
                this.value(&vec![Step::Key((*table).into()), Step::Key(name.into())])
                    .is_some()
            })
        };
        let on = |this: &Self, name: &str| {
            this.value(&vec![Step::Key("models".into()), Step::Key(name.into())])
                .is_some_and(|entry| {
                    let own = name
                        .rsplit_once('@')
                        .is_some_and(|(id, own)| own == provider && id == model);
                    (own || entry["provider"] == provider)
                        && entry["model"].as_str().is_none_or(|own| own == model)
                })
        };
        let name = if on(self, model) || !registered(self, model) {
            model.to_string()
        } else {
            format!("{model}@{provider}")
        };
        let entry = vec![Step::Key("models".into()), Step::Key(name.clone())];
        if !on(self, &name) {
            if registered(self, &name) {
                self.set_status(&format!("「{name}」はもうあります"), TextColor::Danger);
                return;
            }
            self.set(&entry, Some(json!({"provider": provider})));
        }
        let agent = vec![Step::Key("agent".into()), Step::Key("model".into())];
        let current = self
            .value(&agent)
            .and_then(|value| value.as_str().map(str::to_string));
        if !current.is_some_and(|current| registered(self, &current)) {
            self.set(&agent, Some(json!(name)));
        }
        self.expanded.borrow_mut().insert(key(&entry));
        self.render();
        self.set_status(
            &format!("「{name}」を登録しました。「保存」を押してください"),
            TextColor::Success,
        );
    }

    /// Save, and list the models of `provider` as saved. On a phone, ano
    /// starts again first: it reads the API keys only as it starts.
    async fn list_models(self: &Rc<Self>, provider: &str) {
        if self.busy.get() {
            return;
        }
        self.set_busy(true);
        let listed = async {
            if !self.store().await {
                return None;
            }
            self.set_status("接続しています…", TextColor::Secondary);
            #[cfg(target_os = "ios")]
            if let Err(error) = crate::device::restart().await {
                return Some(Err(format!("再起動できませんでした: {error}")));
            }
            let path = format!("/api/models?provider={}", query_text(provider));
            Some(
                api::get(&path)
                    .await
                    .map_err(|error| format!("接続できません: {error}")),
            )
        }
        .await;
        self.set_busy(false);
        let listed = match listed {
            None => return,
            Some(Err(error)) => return self.set_status(&error, TextColor::Danger),
            Some(Ok(listed)) => listed,
        };
        let models = listed["models"].as_array().map(|models| {
            models
                .iter()
                .filter_map(|model| model.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        });
        let status = match &models {
            None => "この接続先は一覧を返しません。モデル名を入力してください".to_string(),
            Some(models) => {
                format!(
                    "{} 件のモデルがあります。選ぶと「モデル」に登録します",
                    models.len()
                )
            }
        };
        *self.models.borrow_mut() = (provider.to_string(), Some(models));
        self.render();
        self.set_status(&status, TextColor::Success);
    }
}

/// The tools of an MCP server, turned on and off from a checklist, as
/// `ano mcp edit` does in a terminal.
impl Settings {
    /// For the MCP server at `index`: a switch for each tool it offered last,
    /// saved with the other settings, and the button that asks it again.
    fn tools_row(self: &Rc<Self>, index: usize) -> naui::Result<Stack> {
        let ui = &self.app.ui;
        let row = ui.stack(Orientation::Vertical)?;
        row.set_spacing(6.0);
        row.set_align(Align::Fill);
        let caption = |text: &str, color: TextColor| -> naui::Result<Label> {
            let label = ui.label(text)?;
            label.set_style(TextStyle::Caption);
            label.set_color(color);
            label.set_wrap(true);
            Ok(label)
        };

        let line = ui.flow()?;
        line.set_spacing(8.0, 6.0);
        let listed = self.tools.borrow();
        let listed = listed.get(&index);
        let list = ui.button(if listed.is_some() {
            "ツールの一覧を更新"
        } else {
            "ツールを取り込む"
        })?;
        list.set_tooltip(Some(
            "設定を保存してサーバーに接続し、ツールの一覧を取り込みます。取り込んだ一覧は保存しておき、ふだんはツールを使うときにだけ接続します",
        ));
        list.on_click({
            let this = Rc::clone(self);
            move || {
                let this = Rc::clone(&this);
                this.app
                    .clone()
                    .spawn(async move { this.list_tools(index).await });
            }
        });
        let usable = self.server_enabled(index);
        list.set_enabled(usable);
        line.append(&list);
        let Some(listed) = listed else {
            row.append(&line);
            let allowed = with(&server_path(index), Step::Key("allowed_tools".into()));
            if self.value(&allowed) == Some(json!([])) {
                row.append(&caption(
                    "すべてのツールをオフにしています",
                    TextColor::Warning,
                )?);
            }
            return Ok(row);
        };
        for (at, tool) in listed.tools.iter().enumerate() {
            let item = ui.stack(Orientation::Vertical)?;
            item.set_spacing(2.0);
            item.set_align(Align::Fill);
            let toggle = ui.checkbox(&tool.name)?;
            toggle.set_checked(tool.enabled);
            toggle.set_enabled(usable && tool.available);
            let description = tool.description.trim();
            toggle.set_tooltip((!description.is_empty()).then_some(description));
            toggle.on_toggle({
                let this = Rc::clone(self);
                move |enabled| {
                    if let Some(listed) = this.tools.borrow_mut().get_mut(&index) {
                        if let Some(tool) = listed.tools.get_mut(at) {
                            tool.enabled = enabled;
                        }
                    }
                    this.changed();
                }
            });
            item.append(&toggle);
            if !tool.available {
                item.append(
                    &self.under_checkbox(
                        "「tool の目録」に無いため使えません",
                        TextColor::Warning,
                    )?,
                );
            } else if !tool.allowed {
                item.append(&self.under_checkbox(
                    "オンにしても、「ユーザー」の設定で使えません",
                    TextColor::Warning,
                )?);
            }
            row.append(&item);
        }
        if !listed.unknown.is_empty() {
            row.append(&caption(
                &format!(
                    "設定にあるのにサーバーに無いツール: {}",
                    listed.unknown.join("、")
                ),
                TextColor::Warning,
            )?);
        }
        if listed.tools.is_empty() {
            row.append(&caption("ツールがありません", TextColor::Secondary)?);
        }
        row.append(&line);
        Ok(row)
    }

    /// Save, and list the tools of the MCP server at `index` as saved.
    async fn list_tools(self: &Rc<Self>, index: usize) {
        if self.busy.get() {
            return;
        }
        let server = server_path(index);
        let label = self
            .value(&with(&server, Step::Key("label".into())))
            .and_then(|label| label.as_str().map(str::to_string))
            .filter(|label| !label.is_empty());
        let Some(label) = label else {
            return self.set_status("サーバーの名前を入れてください", TextColor::Danger);
        };
        self.set_busy(true);
        let mut entry = None;
        let listed = if self.store().await {
            entry = self.value(&server);
            self.set_status(
                &format!("「{label}」に接続しています…"),
                TextColor::Secondary,
            );
            // ano reads the tokens of the keychain only as it starts.
            #[cfg(target_os = "ios")]
            let ready = crate::device::restart_for_keys().await;
            #[cfg(not(target_os = "ios"))]
            let ready: Result<(), String> = Ok(());
            Some(match ready {
                Ok(()) => api::post("/api/mcp/tools", &json!({"label": label})).await,
                Err(error) => Err(format!("再起動できませんでした: {error}")),
            })
        } else {
            None
        };
        self.set_busy(false);
        match listed {
            // The status says why it was not saved.
            None => {}
            Some(Err(error)) => self.set_status(
                &format!("「{label}」のツールを一覧にできません: {error}"),
                TextColor::Danger,
            ),
            // The fields were changed while connecting, so the list is not
            // what they say.
            Some(Ok(_)) if self.value(&server) != entry => self.set_status(
                "接続している間に設定が変わりました。もう一度一覧を取得してください",
                TextColor::Warning,
            ),
            Some(Ok(listed)) => {
                let mut listed = ServerTools::from_listed(&listed);
                let mut kept = false;
                if let Some(before) = self.tools.borrow().get(&index) {
                    listed.keep_changes(before);
                    kept = listed.tools.iter().any(|tool| tool.enabled != tool.saved);
                }
                let mut status = format!("「{label}」のツールを取り込みました");
                if kept {
                    status.push_str("。未保存の変更があります");
                }
                self.tools.borrow_mut().insert(index, listed);
                self.render();
                self.set_status(&status, TextColor::Success);
            }
        }
    }
}

/// What only the apps have: OAuth login to an MCP server. The authorization
/// server sends the browser back to a listener on 127.0.0.1, which the
/// browser reaches only on the device that runs ano.
#[cfg(not(target_arch = "wasm32"))]
impl Settings {
    /// Under an MCP server: the button that logs in to it with OAuth.
    fn login_row(self: &Rc<Self>, server: &Path) -> naui::Result<Stack> {
        let ui = &self.app.ui;
        let row = ui.stack(Orientation::Horizontal)?;
        row.set_spacing(8.0);
        row.set_align(Align::Center);
        let login = ui.button("OAuth でログイン")?;
        login.set_tooltip(Some(
            "このサーバーに OAuth で入ります。設定を保存してから認可のページを開き、許可されたら接続を確かめます。認可が切れたときもここから入り直します。待っている間にもう一度押すと、ログインをやめます",
        ));
        let this = Rc::clone(self);
        let server = server.clone();
        login.on_click(move || {
            let this = Rc::clone(&this);
            let server = server.clone();
            this.app
                .clone()
                .spawn(async move { this.log_in(&server).await });
        });
        row.append(&login);
        Ok(row)
    }

    async fn log_in(self: &Rc<Self>, server: &Path) {
        // Pressed again while the browser is open: give up that login.
        if let Some(cancelled) = self.logging_in.borrow().as_ref() {
            cancelled.set(true);
            self.app.spawn(async {
                if let Err(error) = api::delete("/api/mcp/login").await {
                    crate::platform::log_error(&error);
                }
            });
            return;
        }
        if self.busy.get() {
            return;
        }
        let label = self
            .value(&with(server, Step::Key("label".into())))
            .and_then(|label| label.as_str().map(str::to_string))
            .filter(|label| !label.is_empty());
        let Some(label) = label else {
            return self.set_status("サーバーの名前を入れてください", TextColor::Danger);
        };
        let oauth = with(server, Step::Key("oauth".into()));
        let before = self.value(server).unwrap_or_default();
        self.set_busy(true);
        // Saving OAuth takes the token's variable out of the file, and in
        // the iOS app the token out of the keychain.
        let saved = match api::get("/api/settings").await {
            Ok(settings) => saved_server(&settings["values"], &before).cloned(),
            Err(error) => {
                self.set_busy(false);
                return self.set_status(
                    &format!("ログインを始められません: {error}"),
                    TextColor::Danger,
                );
            }
        };
        #[cfg(target_os = "ios")]
        let keys = crate::device::load_keys();
        // One typed and not saved yet, which the save drops as well.
        #[cfg(target_os = "ios")]
        let typed = match server.as_slice() {
            [_, Step::Index(index)] => {
                let text = self.tokens.borrow().get(index).cloned();
                text.map(|text| (*index, text))
            }
            _ => None,
        };
        self.set(&oauth, Some(json!(true)));
        let cancelled = Rc::new(Cell::new(false));
        let finished = self.authorize(&label, &cancelled).await;
        *self.logging_in.borrow_mut() = None;
        match &finished {
            Some(Ok(_)) => {}
            // The file was not written: only the page changes back, and the
            // status keeps saying why.
            None if self.dirty.get() => self.put(&oauth, before.get("oauth").cloned()),
            _ => {
                // The fields can be changed while the login waits.
                let url = self.value(&with(server, Step::Key("url".into())));
                let earlier = before_login(&before, saved.as_ref(), url.as_ref());
                if let Some(earlier) = earlier {
                    for key in LOGIN_KEYS {
                        let path = with(server, Step::Key((*key).into()));
                        self.set(&path, earlier.get(*key).cloned());
                    }
                    #[cfg(target_os = "ios")]
                    let typed = typed.filter(|_| url.as_ref() == before.get("url"));
                    #[cfg(target_os = "ios")]
                    if let Some((index, text)) = &typed {
                        self.type_token(*index, text);
                    }
                    if !self.store().await {
                        // The status says why the file still has OAuth on.
                        self.set_busy(false);
                        return;
                    }
                    #[cfg(target_os = "ios")]
                    if let Some(Err(error)) = typed.is_none().then(|| restore_token(&keys, earlier))
                    {
                        self.set_busy(false);
                        return self.set_status(
                            &format!("認証トークンを元に戻せませんでした: {error}"),
                            TextColor::Danger,
                        );
                    }
                }
            }
        }
        self.set_busy(false);
        match finished {
            None => {}
            Some(Ok(finished)) => {
                let (mut status, color) = match finished["tools"].as_u64() {
                    Some(_) => (
                        format!("「{label}」にログインしました"),
                        TextColor::Success,
                    ),
                    None => (
                        format!(
                            "「{label}」にログインしましたが、接続の確認に失敗しました（{}）。会話で使うときにもう一度接続します",
                            finished["check_error"].as_str().unwrap_or_default()
                        ),
                        TextColor::Warning,
                    ),
                };
                if finished["restart"] == true {
                    status.push_str("。このサーバーを使うには「再起動して反映」を押してください");
                }
                // The login asked for the tools.
                if let Ok(settings) = api::get("/api/settings").await {
                    self.take_tools(&settings);
                    self.render();
                }
                self.set_status(&status, color);
            }
            Some(Err(_)) if cancelled.get() => {
                self.set_status("ログインをやめました", TextColor::Secondary);
            }
            Some(Err(error)) => self.set_status(&error, TextColor::Danger),
        }
    }

    /// Save, then have the user authorize ano on the server's page and wait
    /// for ano to connect. `None` when saving failed, which the status says.
    async fn authorize(
        self: &Rc<Self>,
        label: &str,
        cancelled: &Rc<Cell<bool>>,
    ) -> Option<Result<Value, String>> {
        if !self.store().await {
            return None;
        }
        self.set_status("認可のページを開いています…", TextColor::Secondary);
        let started = match api::post("/api/mcp/login", &json!({"label": label})).await {
            Ok(started) => started,
            Err(error) => return Some(Err(format!("ログインを始められません: {error}"))),
        };
        let url = started["url"].as_str().unwrap_or_default();
        *self.logging_in.borrow_mut() = Some(Rc::clone(cancelled));
        let _sheet = AuthorizationPage::open(&self.app, url, cancelled);
        self.set_status(
            "開いたページで ano を許可してください",
            TextColor::Secondary,
        );
        Some(
            api::post("/api/mcp/login/wait", &json!({}))
                .await
                .map_err(|error| format!("ログインできませんでした: {error}")),
        )
    }
}

/// Where the user authorizes ano. In the iOS app it is a sheet over the
/// app, so that iOS does not stop ano while the user signs in; closing it
/// cancels the login. It closes when dropped.
#[cfg(not(target_arch = "wasm32"))]
struct AuthorizationPage {
    #[cfg(target_os = "ios")]
    _closed: crate::host::Subscription,
}

#[cfg(not(target_arch = "wasm32"))]
impl AuthorizationPage {
    #[cfg_attr(not(target_os = "ios"), allow(unused_variables))]
    fn open(app: &Rc<App>, url: &str, cancelled: &Rc<Cell<bool>>) -> Self {
        #[cfg(target_os = "ios")]
        {
            let closed = crate::host::listen({
                let app = Rc::clone(app);
                let cancelled = Rc::clone(cancelled);
                move |event| {
                    if event["event"] == "oauth" && event["phase"] == "cancelled" {
                        cancelled.set(true);
                        app.spawn(async {
                            if let Err(error) = api::delete("/api/mcp/login").await {
                                crate::platform::log_error(&error);
                            }
                        });
                    }
                }
            });
            crate::host::native(json!({"op": "oauth.open", "url": url}));
            Self { _closed: closed }
        }
        #[cfg(not(target_os = "ios"))]
        {
            crate::platform::open_url(&app.ui, url);
            Self {}
        }
    }
}

#[cfg(target_os = "ios")]
impl Drop for AuthorizationPage {
    fn drop(&mut self) {
        crate::host::native(json!({"op": "oauth.close"}));
    }
}

/// What only the iOS app has: the API keys in the keychain, the models to
/// choose from, and reading aloud.
#[cfg(target_os = "ios")]
impl Settings {
    /// Reading aloud, folded like a section. Its changes take effect at
    /// once and are not part of what the page saves.
    fn speech(self: &Rc<Self>) -> naui::Result<Stack> {
        let ui = &self.app.ui;
        let wrapper = ui.stack(Orientation::Vertical)?;
        wrapper.set_align(Align::Fill);
        let expander = ui.expander("読み上げ")?;
        expander.set_sizing(Sizing::fill_width());
        let inner = ui.stack(Orientation::Vertical)?;
        inner.set_spacing(8.0);
        inner.set_padding(Padding::all(8.0));
        inner.set_align(Align::Fill);
        expander.set_tooltip(Some(
            "この端末の設定です。変えるとすぐに反映します（「保存」は要りません）",
        ));
        inner.append(&crate::device::speech(&self.app)?);
        expander.set_child(&inner);
        self.remember(
            &expander,
            &vec![Step::Key("device".into()), Step::Key("speech".into())],
        );
        wrapper.append(&expander);
        self.framed(&wrapper)
    }

    /// The environment variable the provider at `provider` reads its API
    /// key from, as ano picks it.
    fn key_env(&self, provider: &Path) -> String {
        let env = self
            .value(&with(provider, Step::Key("api_key_env".into())))
            .and_then(|value| value.as_str().map(str::to_string))
            .filter(|env| !env.trim().is_empty());
        if let Some(env) = env {
            return env.trim().to_string();
        }
        let wire = self.value(&with(provider, Step::Key("wire_api".into())));
        if wire.as_ref().and_then(Value::as_str) == Some("anthropic") {
            "ANTHROPIC_API_KEY".into()
        } else {
            "OPENAI_API_KEY".into()
        }
    }

    /// The API key of the provider at `provider`, kept in the keychain under
    /// its environment variable on save, never in the file.
    fn key_row(self: &Rc<Self>, provider: &Path) -> naui::Result<Stack> {
        let ui = &self.app.ui;
        let env = self.key_env(provider);
        // Where a key typed now goes (`name_keys`).
        let kept = match provider.as_slice() {
            [_, Step::Key(name)]
                if self
                    .value(&with(provider, Step::Key("api_key_env".into())))
                    .is_none() =>
            {
                own_key_env(name)
            }
            _ => env.clone(),
        };
        let row = ui.stack(Orientation::Vertical)?;
        row.set_spacing(4.0);
        row.set_align(Align::Fill);
        row.set_sizing(Sizing::fill_width());
        row.set_breakpoint(Some(naui::Breakpoint::new(520.0, Orientation::Horizontal)));
        row.set_tooltip(Some(&format!(
            "この端末のキーチェーンに保存し（{kept}）、設定ファイルには書きません。空欄はキーを使いません"
        )));
        let name = ui.label("API キー")?;
        name.set_color(TextColor::Secondary);
        name.set_sizing(Sizing::new().width(naui::Length::Fixed(210.0)));
        row.append(&name);
        let input = ui.password_input()?;
        input.set_accessible_label(Some("API キー"));
        input.set_placeholder("必要な場合");
        let provider = key(provider);
        let typed = self.keys.borrow().get(&provider).cloned();
        let stored = crate::device::load_keys()
            .get(&env)
            .and_then(Value::as_str)
            .map(str::to_string);
        input.set_text(&typed.or(stored).unwrap_or_default());
        let this = Rc::clone(self);
        input.on_change(move |text| {
            this.keys
                .borrow_mut()
                .insert(provider.clone(), text.trim().to_string());
            this.changed();
        });
        append_capped(ui, &row, &input, 560.0)?;
        Ok(row)
    }

    /// The access token of the MCP server at `server`, kept as the API keys
    /// are ([`key_row`](Self::key_row)), and the button that takes it away.
    fn token_row(&self, server: &Path) -> naui::Result<(Stack, naui::PasswordInput, naui::Button)> {
        let ui = &self.app.ui;
        let row = self.row(Some(
            "サーバーがトークンを求めるときに入れます。この端末のキーチェーンに保存し、設定ファイルには書きません",
        ))?;
        row.append(&self.row_name("認証トークン")?);
        let env = self.value(&with(server, Step::Key("authorization_env".into())));
        let typed = match server.as_slice() {
            [_, Step::Index(index)] => self.tokens.borrow().get(index).cloned(),
            _ => None,
        };
        let stored = || {
            let keys = crate::device::load_keys();
            Some(keys.get(env.as_ref()?.as_str()?)?.as_str()?.to_string())
        };
        let text = typed.or_else(stored).unwrap_or_default();
        let input = ui.password_input()?;
        input.set_accessible_label(Some("認証トークン"));
        // The file may name a variable that this device has no value for,
        // which keeps the server from being used until it is taken away.
        input.set_placeholder(if env.is_some() && text.is_empty() {
            "この端末には保存されていません"
        } else {
            NO_TOKEN
        });
        input.set_text(&text);
        input.set_sizing(Sizing::fill_width());
        let delete = ui.button("削除")?;
        delete.set_role(ButtonRole::Destructive);
        delete.set_accessible_label(Some("認証トークンを削除"));
        delete.set_tooltip(Some("保存すると、この端末のキーチェーンから消えます"));
        delete.set_visible(env.is_some());
        let held = ui.stack(Orientation::Horizontal)?;
        held.set_spacing(8.0);
        held.set_align(Align::Center);
        held.append(&input);
        held.append(&delete);
        append_capped(ui, &row, &held, 560.0)?;
        Ok((row, input, delete))
    }

    /// Take `text` as the token of the MCP server at `index`, for the next
    /// save, and have the server's entry name its variable: none without a
    /// token, since ano leaves out a server whose variable is not set.
    fn type_token(&self, index: usize, text: &str) {
        let env = (!text.is_empty()).then(|| token_env(&self.values.borrow(), index));
        self.set(
            &with(&server_path(index), Step::Key("authorization_env".into())),
            env.map(|env| json!(env)),
        );
        self.tokens.borrow_mut().insert(index, text.to_string());
    }

    /// Write the name of the variable of each provider a key was typed for
    /// and that has none of its own, so that ano reads the key from it.
    fn name_keys(&self) {
        let providers: Vec<String> = self
            .keys
            .borrow()
            .iter()
            .filter(|(_, text)| !text.is_empty())
            .map(|(provider, _)| provider.clone())
            .collect();
        for provider in providers {
            let path: Path = provider
                .split('/')
                .map(|step| Step::Key(step.into()))
                .collect();
            let env = with(&path, Step::Key("api_key_env".into()));
            let named = self
                .value(&env)
                .is_some_and(|value| value.as_str().is_some_and(|env| !env.trim().is_empty()));
            // Its own, so that one's key is never sent to another.
            if let [_, Step::Key(name)] = path.as_slice() {
                if !named {
                    self.set(&env, Some(json!(own_key_env(name))));
                }
            }
        }
    }

    /// The keys typed, by the environment variable of their provider in the
    /// values as they are now.
    fn typed_keys(&self) -> Vec<(String, String)> {
        self.keys
            .borrow()
            .iter()
            .map(|(provider, text)| {
                let path: Path = provider
                    .split('/')
                    .map(|step| Step::Key(step.into()))
                    .collect();
                (self.key_env(&path), text.clone())
            })
            .collect()
    }

    /// Put `keys` in the keychain, once the file is saved; `named` are the
    /// variables its MCP servers named before ([`kept_keys`]).
    fn store_keys(&self, keys: &[(String, String)], named: &[String]) -> Result<(), String> {
        let before = crate::device::load_keys();
        let stored = kept_keys(&before, keys, named, &self.values.borrow());
        if stored != before {
            crate::device::save_keys(&stored)?;
        }
        self.keys.borrow_mut().clear();
        self.tokens.borrow_mut().clear();
        Ok(())
    }

    /// Each provider's URL as an API's: `192.168.1.10:1234` is
    /// `http://192.168.1.10:1234/v1`.
    fn normalize_urls(&self) -> Result<(), String> {
        let mut values = self.values.borrow_mut();
        let Some(Value::Object(providers)) = values.get_mut("providers") else {
            return Ok(());
        };
        for (name, provider) in providers.iter_mut() {
            let Some(url) = provider.get("base_url").and_then(Value::as_str) else {
                continue;
            };
            if url.trim().is_empty() {
                continue;
            }
            let url = crate::device::normalized(url)
                .map_err(|error| format!("接続先「{name}」の URL: {error}"))?;
            provider["base_url"] = json!(url);
        }
        Ok(())
    }
}

/// The variable the API key of the provider `name` is kept under:
/// `LAN_API_KEY` for `lan`.
#[cfg(target_os = "ios")]
fn own_key_env(name: &str) -> String {
    let mut env: String = name
        .chars()
        .map(|char| {
            if char.is_ascii_alphanumeric() {
                char.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    if env.starts_with(|char: char| char.is_ascii_digit()) {
        env.insert_str(0, "ANO_");
    }
    env + "_API_KEY"
}

/// `text` as a value in a query string.
fn query_text(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// What went with a provider taken off the page.
#[derive(Debug, Default, PartialEq)]
struct Removed {
    /// How many models of `[models]`.
    models: usize,
    /// The model of `[agent]`, which is to be chosen again.
    agent: bool,
    /// The roles of `[agent.roles]`, which the model of `[agent]` plays now.
    roles: Vec<String>,
}

/// The row of the OAuth login among those of an MCP server. No key of the
/// file is spelled so.
const LOGIN: &str = "#login";

fn disabled_path() -> Path {
    vec![Step::Key(BUILT_IN.into()), Step::Key("disabled".into())]
}

/// The names of the tools in a group of `/api/settings`.
fn tool_names(group: &Value) -> impl Iterator<Item = &str> {
    group["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| tool["name"].as_str())
}

/// How far the text of a checkbox is from its start.
const CHECKBOX_INDENT: f64 = if cfg!(target_os = "ios") { 28.0 } else { 26.0 };

/// The keys of an MCP server changed while using it; the others register it.
const MCP_USE: &[&str] = &[
    "enabled",
    "require_approval",
    "allowed_tools",
    "disabled_tools",
];

/// Take the provider `name` out of `values`, with its models (those that
/// earlier files register in `[presets]` as well, which the page does not
/// show), the choices of those models in `[agent]`, and its place among the
/// fallbacks of others. A run that names it stays, and saving says so.
fn without_provider(values: &mut Value, name: &str) -> Removed {
    let mut removed = Removed::default();
    let mut left = 0;
    if let Some(Value::Object(providers)) = values.get_mut("providers") {
        providers.remove(name);
        left = providers.len();
        for provider in providers.values_mut().filter_map(Value::as_object_mut) {
            if let Some(Value::Array(fallback)) = provider.get_mut("fallback") {
                fallback.retain(|next| next != name);
                if fallback.is_empty() {
                    provider.remove("fallback");
                }
            }
        }
    }
    let mut models = Vec::new();
    if let Some(Value::Object(entries)) = values.get_mut("models") {
        entries.retain(|model, entry| {
            let own = entry["provider"] == name
                || model.rsplit_once('@').is_some_and(|(_, own)| own == name);
            if own {
                models.push(model.clone());
            }
            !own
        });
    }
    if let Some(Value::Object(presets)) = values.get_mut("presets") {
        presets.retain(|preset, entry| {
            let own = entry["provider"] == name;
            if own {
                models.push(preset.clone());
            }
            !own
        });
    }
    removed.models = models.len();
    let gone = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .is_some_and(|chosen| models.iter().any(|model| model == chosen))
    };
    if let Some(Value::Object(agent)) = values.get_mut("agent") {
        // Without any provider left, no model can run.
        if gone(agent.get("model")) || (left == 0 && agent.contains_key("model")) {
            agent.remove("model");
            removed.agent = true;
        }
        if let Some(Value::Object(roles)) = agent.get_mut("roles") {
            roles.retain(|role, chosen| {
                let gone = gone(Some(chosen));
                if gone {
                    removed.roles.push(role.clone());
                }
                !gone
            });
        }
    }
    removed
}

/// How an MCP server is reached, told from what its entry sets.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Connection {
    /// Neither a URL nor a command yet.
    Unset,
    /// ano starts the command.
    Command,
    /// ano connects to the URL.
    Url,
    /// The Responses API connects, to the URL or a tunnel.
    Api,
}

impl Connection {
    fn of(server: &Value) -> Self {
        let set = |key: &str| {
            server[key]
                .as_str()
                .is_some_and(|text| !text.trim().is_empty())
        };
        // As `McpServerConfig::transport` tells it.
        let through_api = server["transport"] == "responses"
            || (server["transport"].is_null()
                && !server["tool_catalog"].is_null()
                && server["oauth"] != true);
        if set("command") {
            Self::Command
        } else if set("url") && !through_api {
            Self::Url
        } else if set("url") || set("tunnel_id") {
            Self::Api
        } else {
            Self::Unset
        }
    }
}

/// The key of an MCP server that holds `target`, a URL or a command. An app
/// on a phone cannot start commands.
fn target_key(target: &str) -> &'static str {
    if cfg!(target_os = "ios") || target.contains("://") || target.starts_with('$') {
        "url"
    } else {
        "command"
    }
}

/// Whether `command` is more likely a URL without its scheme: it starts with
/// a host and a port, or with a domain and a path.
fn like_url(command: &str) -> bool {
    let (host, path) = match command.split_once('/') {
        Some((host, _)) => (host, true),
        None => (command, false),
    };
    if host.contains(char::is_whitespace) {
        return false;
    }
    match host.rsplit_once(':') {
        Some((name, port)) => !name.is_empty() && port.parse::<u16>().is_ok(),
        None => path && host.trim_start_matches('.').contains('.'),
    }
}

/// Whether `key` means anything to an MCP server as `server` sets it up. The
/// page shows only those keys, and leaves the others out of the file.
fn applies(key: &str, server: &Value) -> bool {
    let connection = Connection::of(server);
    let oauth = connection == Connection::Url && server["oauth"] == true;
    match key {
        "args" | "cwd" | "env_vars" => connection == Connection::Command,
        "oauth" => connection == Connection::Url,
        "oauth_scopes" => oauth,
        "authorization_env" => {
            connection == Connection::Api || (connection == Connection::Url && !oauth)
        }
        "transport" => server["url"].is_string() && connection != Connection::Command,
        "tunnel_id" => server["url"].is_null() && connection != Connection::Command,
        "reuse_connection" => connection != Connection::Api,
        _ => true,
    }
}

/// The variable a token typed for the MCP server at `index` of `values` is
/// kept under: the one its entry names, or `MCP_DOCS_TOKEN` for `docs`. Never
/// one that something else names too, which would get the token as well.
#[cfg(any(target_os = "ios", test))]
fn token_env(values: &Value, index: usize) -> String {
    let server = &values["mcp_servers"][index];
    let mut others = values.clone();
    others["mcp_servers"][index] = Value::Null;
    let named = server["authorization_env"]
        .as_str()
        .map(|env| env.trim().to_string())
        .filter(|env| !env.is_empty());
    let label: String = server["label"]
        .as_str()
        .unwrap_or_default()
        .chars()
        .map(|char| match char {
            'a'..='z' | 'A'..='Z' | '0'..='9' => char.to_ascii_uppercase(),
            _ => '_',
        })
        .collect();
    let own = format!("{TOKEN_PREFIX}{label}{TOKEN_SUFFIX}");
    named
        .into_iter()
        .chain(std::iter::once(own))
        .chain((2..).map(|number| format!("{TOKEN_PREFIX}{label}_{number}{TOKEN_SUFFIX}")))
        .find(|env| !uses(&others, env))
        .expect("a free name")
}

/// What the field of a token says while the server has none.
#[cfg(target_os = "ios")]
const NO_TOKEN: &str = "必要な場合";

#[cfg(any(target_os = "ios", test))]
const TOKEN_PREFIX: &str = "MCP_";
#[cfg(any(target_os = "ios", test))]
const TOKEN_SUFFIX: &str = "_TOKEN";

/// Whether `env` is a name [`token_env`] makes.
#[cfg(any(target_os = "ios", test))]
fn is_token_env(env: &str) -> bool {
    env.starts_with(TOKEN_PREFIX) && env.ends_with(TOKEN_SUFFIX)
}

/// Whether `value` names the variable `env` anywhere, as `${VAR}` too.
#[cfg(any(target_os = "ios", test))]
fn uses(value: &Value, env: &str) -> bool {
    match value {
        Value::String(text) => text
            .split(|char: char| !(char.is_ascii_alphanumeric() || char == '_'))
            .any(|word| word == env),
        Value::Array(items) => items.iter().any(|item| uses(item, env)),
        Value::Object(entries) => entries.values().any(|entry| uses(entry, env)),
        _ => false,
    }
}

/// The variables that the MCP servers of `values` name for their tokens.
#[cfg(any(target_os = "ios", test))]
fn token_envs(values: &Value) -> Vec<String> {
    let servers = values["mcp_servers"].as_array().into_iter().flatten();
    servers
        .filter_map(|server| server["authorization_env"].as_str())
        .map(str::to_string)
        .collect()
}

/// What the keychain is to hold in place of `before`, once `values` are
/// saved: with the keys `typed`, of which an empty one is taken out, and
/// without the token of a server that is gone or takes none any more. Those
/// are the names [`token_env`] makes and `named`, which the servers had
/// before, unless something still names them.
#[cfg(any(target_os = "ios", test))]
fn kept_keys(
    before: &Map<String, Value>,
    typed: &[(String, String)],
    named: &[String],
    values: &Value,
) -> Map<String, Value> {
    // Providers read these without naming them.
    const IMPLIED: &[&str] = &["OPENAI_API_KEY", "ANTHROPIC_API_KEY"];
    let mut keys = before.clone();
    for (env, text) in typed {
        if text.is_empty() {
            keys.remove(env);
        } else {
            keys.insert(env.clone(), json!(text));
        }
    }
    keys.retain(|env, _| {
        let token = is_token_env(env) || named.contains(env);
        !token || IMPLIED.contains(&env.as_str()) || uses(values, env)
    });
    keys
}

/// The tokens `typed` for MCP servers, by index, under the variables that
/// `values`, as they are saved, name for them. One that is not named any
/// more, such as of a server that uses OAuth now, is left out.
#[cfg(any(target_os = "ios", test))]
fn typed_tokens(values: &Value, typed: &BTreeMap<usize, String>) -> Vec<(String, String)> {
    typed
        .iter()
        .filter(|(_, text)| !text.is_empty())
        .filter_map(|(index, text)| {
            let env = values["mcp_servers"][*index]["authorization_env"].as_str()?;
            Some((env.to_string(), text.clone()))
        })
        .collect()
}

/// How ano authenticates to an MCP server, which a login changes.
#[cfg(any(not(target_arch = "wasm32"), test))]
const LOGIN_KEYS: &[&str] = &["oauth", "oauth_scopes", "authorization_env"];

/// The server among those of `values`, as they are saved, that the page now
/// has as `server`: it may have another name there.
#[cfg(any(not(target_arch = "wasm32"), test))]
fn saved_server<'a>(values: &'a Value, server: &Value) -> Option<&'a Value> {
    let servers = values["mcp_servers"].as_array()?;
    let same = |key: &str| servers.iter().find(|saved| saved[key] == server[key]);
    same("label").or_else(|| same("url"))
}

/// The server whose [`LOGIN_KEYS`] one goes back to when its login failed:
/// as it was `saved`, or else as the page had it `before`. `None` when it
/// used OAuth already. `url` is where it is by now.
#[cfg(any(not(target_arch = "wasm32"), test))]
fn before_login<'a>(
    before: &'a Value,
    saved: Option<&'a Value>,
    url: Option<&Value>,
) -> Option<&'a Value> {
    // A token is not for another URL than the one it was saved with.
    saved
        .filter(|saved| saved.get("url") == url)
        .into_iter()
        .chain([before])
        .find(|server| server["oauth"] != true)
}

/// Put the token that `server` names back in the keychain, as it was in
/// `keys`.
#[cfg(target_os = "ios")]
fn restore_token(keys: &Map<String, Value>, server: &Value) -> Result<(), String> {
    let Some(env) = server["authorization_env"].as_str() else {
        return Ok(());
    };
    let mut stored = crate::device::load_keys();
    match keys.get(env) {
        Some(token) if !stored.contains_key(env) => {
            stored.insert(env.to_string(), token.clone());
            crate::device::save_keys(&stored)
        }
        _ => Ok(()),
    }
}

/// Take out of each MCP server what does not apply to it, such as the
/// arguments of a command that made way for a URL.
fn settle_servers(values: &mut Value) {
    let servers = values.get_mut("mcp_servers").and_then(Value::as_array_mut);
    for server in servers.into_iter().flatten() {
        let connection = Connection::of(server);
        let before = server.clone();
        let Some(entry) = server.as_object_mut() else {
            continue;
        };
        // Nothing is known of one without a target: saving says so.
        if connection == Connection::Unset {
            continue;
        }
        entry.retain(|key, value| match key.as_str() {
            // One that says what the target does stays as written.
            "transport" => {
                *value
                    == match connection {
                        Connection::Command => "stdio",
                        Connection::Url => "streamable_http",
                        _ => "responses",
                    }
            }
            key => applies(key, &before),
        });
    }
}

/// `disabled`, the names of `[tools]`, with `name` turned on or off; `None`
/// once no tool is off.
fn with_tool(disabled: &[String], name: &str, on: bool) -> Option<Vec<String>> {
    let mut names: Vec<String> = disabled
        .iter()
        .filter(|other| *other != name)
        .cloned()
        .collect();
    if !on {
        names.push(name.to_string());
    }
    (!names.is_empty()).then_some(names)
}

/// Features that work only while others are on.
const NEEDS: &[(&str, &[&str])] = &[("events", &["history"]), ("agenda", &["feed", "routines"])];

/// The table of the built-in tools, which the page shows in groups, with
/// the features they belong to.
const BUILT_IN: &str = "tools";

/// The tables under the heading of what they are about, in the order of
/// the page.
const GROUPS: &[(&str, &[&str])] = &[
    ("モデル", &["providers", "models", "agent"]),
    ("ツール", &[BUILT_IN, "mcp_servers", "checks", "users"]),
    ("ano serve", &["webhook", "automation"]),
];

/// An item of a combo box, and what choosing it sets; `None` leaves the key
/// out of the file.
#[derive(Debug, PartialEq)]
struct Choice {
    label: String,
    value: Option<String>,
}

impl Choice {
    fn unset(label: String) -> Self {
        Self { label, value: None }
    }

    fn of(value: &str, label: &str) -> Self {
        Self {
            label: label.to_string(),
            value: Some(value.to_string()),
        }
    }

    /// Add `current`, what the file has, when it is not one of `choices`, so
    /// that the page shows it; `note` says why it is not.
    fn keep(choices: &mut Vec<Self>, current: Option<&str>, note: &str) {
        let Some(current) = current else { return };
        if !choices
            .iter()
            .any(|choice| choice.value.as_deref() == Some(current))
        {
            choices.push(Self::of(current, &format!("{current}（{note}）")));
        }
    }
}

fn text(value: &Option<Value>) -> Option<&str> {
    value.as_ref().and_then(Value::as_str)
}

/// The names a model is chosen by: those of `[models]`, and the presets of
/// earlier files.
fn registered_models(values: &Value) -> Vec<String> {
    ["models", "presets"]
        .iter()
        .filter_map(|table| values[*table].as_object())
        .flat_map(|entries| entries.keys().cloned())
        .collect()
}

/// The choices of `field`, a key that names a model: leaving it out first,
/// then the registered ones, and `current` when it is none of them.
fn model_choices(
    values: &Value,
    field: &Value,
    current: Option<&str>,
    default: Option<&str>,
) -> Vec<Choice> {
    let mut choices = vec![Choice::unset(match (field["unset"].as_str(), default) {
        (Some(unset), _) => unset.to_string(),
        (None, Some(default)) => format!("既定（{default}）"),
        (None, None) => "指定なし".to_string(),
    })];
    let names = registered_models(values);
    let labels = crate::chat::preset_labels(&names);
    choices.extend(
        names
            .iter()
            .zip(labels)
            .map(|(name, label)| match model_off(values, name) {
                Some(off) => Choice::of(name, &format!("{label}（{off}）")),
                None => Choice::of(name, &label),
            }),
    );
    let note = if field["unregistered"] == true {
        // Only while there is no provider does the environment's run it.
        match values["providers"].as_object() {
            Some(providers) if !providers.is_empty() => "未登録のため使えません",
            _ => "未登録",
        }
    } else if current == Some(crate::chat::DEFAULT_PRESET) {
        "エージェントのモデル"
    } else {
        "見つかりません"
    };
    Choice::keep(&mut choices, current, note);
    choices
}

/// Why the registered model `name` cannot be used, if it is turned off: its
/// provider is, or the provider's list of models leaves it out.
fn model_off(values: &Value, name: &str) -> Option<&'static str> {
    let providers = &values["providers"];
    let known = |provider: &str| providers.get(provider).is_some();
    let (model, provider) = if let Some(entry) = values["models"].get(name) {
        match name.rsplit_once('@') {
            Some((model, provider)) if known(provider) => (model, Some(provider)),
            _ => (name, entry["provider"].as_str()),
        }
    } else {
        let entry = values["presets"].get(name)?;
        (
            entry["model"].as_str().unwrap_or_default(),
            entry["provider"].as_str(),
        )
    };
    // Without one it runs on the provider in use, which is on.
    let provider = &providers[provider?];
    if provider["enabled"] == false {
        return Some("接続先がオフ");
    }
    let listed = |rules: &Value| {
        rules
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|rule| match rule.strip_suffix('*') {
                Some(start) => model.starts_with(start),
                None => model == rule,
            })
    };
    let left_out = provider["allowed_models"].is_array() && !listed(&provider["allowed_models"]);
    (!model.is_empty() && (left_out || listed(&provider["disabled_models"])))
        .then_some("使わないモデル")
}

/// `value`, a list of strings, one per line.
fn lines(value: &Value) -> String {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n")
}

fn lookup_mut<'a>(value: &'a mut Value, path: &[Step]) -> Option<&'a mut Value> {
    path.iter().try_fold(value, |value, step| match step {
        Step::Key(key) => value.get_mut(key),
        Step::Index(index) => value.get_mut(index),
    })
}

#[cfg(test)]
mod tests {
    use super::{
        applies, before_login, is_token_env, kept_keys, like_url, model_choices, model_off,
        saved_server, settle_servers, target_key, token_env, token_envs, typed_tokens, uses,
        with_tool, without_index, without_item, without_provider, Removed, ServerTools,
    };
    use serde_json::json;

    #[test]
    fn a_url_without_its_scheme_is_told_from_a_command() {
        for url in [
            "localhost:3000/mcp",
            "192.168.1.5:80",
            "mcp.example.com/sse",
        ] {
            assert!(like_url(url), "{url}");
        }
        for command in [
            "npx",
            "/usr/bin/python3.12",
            "./server.py",
            "../bin/server.sh",
            "C:\\tools\\mcp.exe",
            "python3.12",
            "npx -y a.b/c",
            "",
        ] {
            assert!(!like_url(command), "{command}");
        }
    }

    #[test]
    fn a_provider_taken_off_the_page_takes_its_models_along() {
        for name in ["api", "lan"] {
            let mut values = json!({
                "providers": {name: {}, "far": {"fallback": [name], "stream": false}},
                "models": {
                    "a": {"provider": name},
                    format!("b@{name}"): {},
                    "c": {"provider": "far"},
                    "d": {},
                },
                "agent": {"model": "a", "roles": {"review": format!("b@{name}"), "triage": "c"}},
            });
            let removed = without_provider(&mut values, name);
            assert_eq!(
                removed,
                Removed {
                    models: 2,
                    agent: true,
                    roles: vec!["review".into()],
                }
            );
            assert_eq!(
                values,
                json!({
                    "providers": {"far": {"stream": false}},
                    "models": {"c": {"provider": "far"}, "d": {}},
                    "agent": {"roles": {"triage": "c"}},
                })
            );
        }
        // Those that earlier files register as presets are its models too.
        let mut values = json!({
            "providers": {"api": {}, "lan": {}},
            "presets": {"p": {"provider": "lan", "model": "m"}, "q": {"provider": "api"}},
            "agent": {"model": "q", "roles": {"approval": "p"}},
        });
        let removed = without_provider(&mut values, "lan");
        assert_eq!((removed.models, removed.agent), (1, false));
        assert_eq!(removed.roles, ["approval"]);
        assert_eq!(
            values,
            json!({
                "providers": {"api": {}},
                "presets": {"q": {"provider": "api"}},
                "agent": {"model": "q", "roles": {}},
            })
        );
        // What runs elsewhere stays, until there is no provider left.
        let mut values = json!({"providers": {"api": {}, "lan": {}}, "models": {"c": {"provider": "lan"}}, "agent": {"model": "c"}});
        assert_eq!(without_provider(&mut values, "api"), Removed::default());
        assert_eq!(values["agent"]["model"], "c");
        let mut values = json!({"providers": {"api": {}}, "agent": {"model": "typed"}});
        assert!(without_provider(&mut values, "api").agent);
    }

    fn listed() -> ServerTools {
        let tool = |name: &str, enabled: bool, available: bool| json!({"name": name, "enabled": enabled, "available": available, "allowed": true});
        ServerTools::from_listed(&json!({
            "tools": [tool("read", true, true), tool("write", false, true), tool("odd", false, false)],
            "unknown": [],
        }))
    }

    #[test]
    fn only_the_tools_toggled_are_saved_and_kept_over_a_new_list() {
        let mut before = listed();
        assert!(before.changed(true).is_empty() && before.changed(false).is_empty());
        for tool in &mut before.tools {
            tool.enabled = !tool.enabled;
        }
        assert_eq!(before.changed(false), ["read"]);

        let mut after = listed();
        after.keep_changes(&before);
        assert_eq!(after.changed(false), ["read"]);
        // Not one that cannot be used.
        assert_eq!(after.changed(true), ["write"]);
    }

    #[test]
    fn removing_an_item_moves_what_is_open_below_it() {
        let open = |names: &[&str]| names.iter().map(|name| name.to_string()).collect();
        let before = open(&[
            "mcp_servers",
            "mcp_servers/0",
            "mcp_servers/1",
            "mcp_servers/1/#tools",
            "mcp_servers/2/#tools",
            "models/1",
        ]);
        assert_eq!(
            without_item(&before, "mcp_servers", 1),
            open(&[
                "mcp_servers",
                "mcp_servers/0",
                "mcp_servers/1/#tools",
                "models/1",
            ])
        );
    }

    #[test]
    fn a_target_is_a_url_or_a_command() {
        for url in ["https://a.test/mcp", "http://127.0.0.1:3000", "${HOST}/mcp"] {
            assert_eq!(target_key(url), "url", "{url}");
        }
        for command in ["npx", "~/bin/server", "/usr/bin/env", "C:\\tools\\mcp.exe"] {
            assert_eq!(target_key(command), "command", "{command}");
        }
    }

    #[test]
    fn a_server_takes_only_what_its_connection_uses() {
        let shown = |server: serde_json::Value| -> Vec<&str> {
            [
                "args",
                "authorization_env",
                "oauth",
                "oauth_scopes",
                "transport",
                "tunnel_id",
                "label",
            ]
            .into_iter()
            .filter(|key| applies(key, &server))
            .collect()
        };
        let url = "https://a.test/mcp";
        assert_eq!(shown(json!({})), ["tunnel_id", "label"]);
        assert_eq!(shown(json!({"command": "npx"})), ["args", "label"]);
        assert_eq!(
            shown(json!({"url": url})),
            ["authorization_env", "oauth", "transport", "label"]
        );
        assert_eq!(
            shown(json!({"url": url, "oauth": true})),
            ["oauth", "oauth_scopes", "transport", "label"]
        );
        assert_eq!(
            shown(json!({"url": url, "transport": "responses"})),
            ["authorization_env", "transport", "label"]
        );
        assert_eq!(
            shown(json!({"tunnel_id": "t"})),
            ["authorization_env", "tunnel_id", "label"]
        );
    }

    #[test]
    fn a_server_that_connects_otherwise_now_drops_what_it_no_longer_uses() {
        let url = "https://a.test/mcp";
        let mut values = json!({"mcp_servers": [
            // A URL took the place of a command, and the other way round.
            {"label": "a", "url": url, "transport": "stdio", "args": ["x"], "env_vars": {"A": "B"}},
            {"label": "b", "command": "npx", "transport": "streamable_http", "oauth": true, "oauth_scopes": ["s"]},
            // OAuth instead of a token.
            {"label": "c", "url": url, "oauth": true, "authorization_env": "T"},
            // As they were.
            {"label": "d", "url": url, "transport": "streamable_http", "authorization_env": "T"},
            {"label": "e", "url": url, "transport": "responses", "authorization_env": "T"},
            {"label": "f", "tunnel_id": "t"},
            {"label": "g", "args": ["x"]},
            {"label": "h", "url": url, "tool_catalog": [{"name": "t"}], "reuse_connection": true},
        ]});
        settle_servers(&mut values);
        assert_eq!(
            values["mcp_servers"],
            json!([
                {"label": "a", "url": url},
                {"label": "b", "command": "npx"},
                {"label": "c", "url": url, "oauth": true},
                {"label": "d", "url": url, "transport": "streamable_http", "authorization_env": "T"},
                {"label": "e", "url": url, "transport": "responses", "authorization_env": "T"},
                {"label": "f", "tunnel_id": "t"},
                {"label": "g", "args": ["x"]},
                {"label": "h", "url": url, "tool_catalog": [{"name": "t"}]},
            ])
        );
    }

    #[test]
    fn a_failed_login_goes_back_to_the_token() {
        let url = "https://a.test/mcp";
        let token = json!({"label": "a", "url": url, "authorization_env": "T"});
        let plain = json!({"label": "a", "url": url});
        let oauth = json!({"label": "a", "url": url, "oauth": true});
        let here = Some(json!(url));
        let earlier = |before, saved| before_login(before, saved, here.as_ref());
        // OAuth was turned on, or the variable cleared, to get the button.
        assert_eq!(earlier(&oauth, Some(&token)), Some(&token));
        assert_eq!(earlier(&plain, Some(&token)), Some(&token));
        // Used before, or never saved without it.
        assert_eq!(earlier(&oauth, Some(&oauth)), None);
        assert_eq!(earlier(&oauth, None), None);
        assert_eq!(earlier(&plain, None), Some(&plain));
        // The token is not sent to another server.
        let there = Some(json!("https://b.test/mcp"));
        assert_eq!(before_login(&oauth, Some(&token), there.as_ref()), None);
        assert_eq!(
            before_login(&plain, Some(&token), there.as_ref()),
            Some(&plain)
        );

        let values = json!({"mcp_servers": [{"label": "z", "url": "https://z.test"}, token]});
        assert_eq!(saved_server(&values, &oauth), Some(&token));
        let renamed = json!({"label": "b", "url": url, "oauth": true});
        assert_eq!(saved_server(&values, &renamed), Some(&token));
        let new = json!({"label": "n", "url": "https://n.test"});
        assert_eq!(saved_server(&values, &new), None);
    }

    #[test]
    fn a_token_is_kept_under_a_variable_of_its_server_alone() {
        let values = json!({
            "providers": {"lan": {"api_key_env": "LAN_API_KEY"}},
            "mcp_servers": [
                {"label": "a-b", "url": "https://a.test/mcp"},
                {"label": "a_b", "url": "https://b.test/mcp", "authorization_env": "MCP_A_B_TOKEN"},
                {"label": "gh", "url": "https://c.test/mcp", "authorization_env": "GITHUB_TOKEN"},
                {"label": "ci", "url": "https://d.test/mcp", "authorization_env": "CI_TOKEN"},
                {"label": "ci-2", "url": "https://e.test/${CI_TOKEN}"},
            ],
        });
        assert_eq!(token_env(&values, 0), "MCP_A_B_2_TOKEN");
        // As it names it, unless something else names it too.
        assert_eq!(token_env(&values, 1), "MCP_A_B_TOKEN");
        assert_eq!(token_env(&values, 2), "GITHUB_TOKEN");
        assert_eq!(token_env(&values, 3), "MCP_CI_TOKEN");
        assert!(is_token_env("MCP_CI_TOKEN") && !is_token_env("GITHUB_TOKEN"));
        assert!(uses(&values, "CI_TOKEN") && !uses(&values, "MCP_CI_TOKEN"));

        let typed = [(1, "one"), (2, ""), (4, "unnamed")];
        let typed = typed.map(|(index, text)| (index, text.to_string())).into();
        assert_eq!(
            typed_tokens(&values, &typed),
            [("MCP_A_B_TOKEN".to_string(), "one".to_string())]
        );
    }

    #[test]
    fn the_keychain_loses_only_the_tokens_no_server_takes_any_more() {
        let text = |text: &str| text.to_string();
        let before = json!({
            "LAN_API_KEY": "lan", "OLD_API_KEY": "old", "OPENAI_API_KEY": "openai",
            "MCP_DOCS_TOKEN": "docs", "MCP_GONE_TOKEN": "gone",
            "GITHUB_TOKEN": "github", "SHARED_TOKEN": "shared",
        });
        let file = json!({"mcp_servers": [
            {"label": "docs", "authorization_env": "MCP_DOCS_TOKEN"},
            {"label": "gh", "authorization_env": "GITHUB_TOKEN"},
            {"label": "shared", "authorization_env": "SHARED_TOKEN"},
            {"label": "openai", "authorization_env": "OPENAI_API_KEY"},
        ]});
        let kept = |values: serde_json::Value, typed: &[(String, String)]| {
            let named = token_envs(&file);
            let before = before.as_object().unwrap();
            let keys = kept_keys(before, typed, &named, &values);
            let mut keys: Vec<_> = keys
                .into_iter()
                .map(|(env, key)| format!("{env}={}", key.as_str().unwrap()))
                .collect();
            keys.sort();
            keys
        };
        // Cleared, removed, and turned to OAuth, but one is named elsewhere.
        assert_eq!(
            kept(
                json!({"mcp_servers": [
                    {"label": "docs", "authorization_env": "MCP_DOCS_TOKEN"},
                    {"label": "gh", "oauth": true},
                    {"label": "other", "url": "https://a.test/mcp?key=${SHARED_TOKEN}"},
                ]}),
                &[
                    (text("MCP_DOCS_TOKEN"), text("new")),
                    (text("OLD_API_KEY"), text("")),
                ],
            ),
            [
                "LAN_API_KEY=lan",
                "MCP_DOCS_TOKEN=new",
                "OPENAI_API_KEY=openai",
                "SHARED_TOKEN=shared",
            ]
        );
        // Nothing changed: only what no server named goes.
        assert_eq!(kept(file.clone(), &[]).len(), 6);
    }

    #[test]
    fn what_is_kept_by_index_moves_with_the_items() {
        let mut kept = [(0, "a"), (1, "b"), (2, "c")].into();
        without_index(&mut kept, 1);
        assert_eq!(kept, [(0, "a"), (1, "c")].into());
    }

    #[test]
    fn a_built_in_tool_is_turned_off_and_on() {
        let off = with_tool(&[], "web_fetch", false).unwrap();
        assert_eq!(off, ["web_fetch"]);
        let both = with_tool(&off, "echo", false).unwrap();
        assert_eq!(
            with_tool(&both, "echo", false).unwrap(),
            ["web_fetch", "echo"]
        );
        assert_eq!(with_tool(&both, "web_fetch", true).unwrap(), ["echo"]);
        assert_eq!(with_tool(&off, "web_fetch", true), None);
    }

    #[test]
    fn models_are_chosen_from_the_registered_ones() {
        let values = json!({
            "providers": {
                "lan": {"disabled_models": ["old*"]},
                "sub": {"enabled": false},
            },
            "models": {
                "free": {},
                "old-1": {"provider": "lan"},
                "qwen/q3@lan": {},
                "qwen/q3@sub": {},
            },
            "presets": {"luna": {"provider": "sub", "model": "gpt"}},
        });
        assert_eq!(model_off(&values, "qwen/q3@lan"), None);
        assert_eq!(model_off(&values, "qwen/q3@sub"), Some("接続先がオフ"));
        assert_eq!(model_off(&values, "old-1"), Some("使わないモデル"));
        assert_eq!(model_off(&values, "free"), None);
        assert_eq!(model_off(&values, "luna"), Some("接続先がオフ"));

        let role = json!({"unset": "メインのモデルと同じ", "unregistered": false});
        let labels = |field, current| -> Vec<String> {
            model_choices(&values, field, current, Some("gpt-main"))
                .into_iter()
                .map(|choice| choice.label)
                .collect()
        };
        let names = [
            "free",
            "old-1（使わないモデル）",
            "q3（lan）",
            "q3（sub）（接続先がオフ）",
            "luna（接続先がオフ）",
        ];
        let shown = labels(&role, Some("luna"));
        assert_eq!(shown[0], "メインのモデルと同じ");
        assert_eq!(shown[1..], names);
        // What the file has stays, though it is not registered.
        assert_eq!(labels(&role, Some("lost"))[6], "lost（見つかりません）");
        assert_eq!(
            labels(&role, Some("default"))[6],
            "default（エージェントのモデル）"
        );
        let agent = json!({"unregistered": true});
        let shown = labels(&agent, Some("gpt-x"));
        assert_eq!(shown[0], "既定（gpt-main）");
        assert_eq!(shown[6], "gpt-x（未登録のため使えません）");
    }
}
