//! What only the iOS app has: the page of its connection (where ano sends
//! the model's requests, with the API key in the keychain) and of reading
//! replies aloud, the voice buttons beside the composer, and the page shown
//! when ano cannot start.

use crate::{
    api,
    app::App,
    host::{self, Subscription},
};
use naui::{
    Align, Button, Checkbox, ComboBox, Label, Orientation, Padding, PasswordInput, ProgressBar,
    Sizing, Slider, Stack, TextColor, TextInput, TextStyle,
};
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

/// What the `api` provider points at, as the page offers it.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Local,
    OpenAi,
    Claude,
}

const KINDS: [Kind; 3] = [Kind::Local, Kind::OpenAi, Kind::Claude];

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Kind::Local => "ローカル AI",
            Kind::OpenAi => "OpenAI",
            Kind::Claude => "Claude",
        }
    }

    /// The environment variable of the API key. Each kind has its own, so
    /// an OpenAI key is not sent to another server.
    fn key_name(self) -> &'static str {
        match self {
            Kind::Local => "LOCAL_AI_API_KEY",
            Kind::OpenAi => "OPENAI_API_KEY",
            Kind::Claude => "ANTHROPIC_API_KEY",
        }
    }

    /// The kind that the config file's `values` use.
    fn of(values: &Value) -> Self {
        let api = &values["providers"]["api"];
        if api["wire_api"] == "anthropic" {
            return Kind::Claude;
        }
        match api["base_url"].as_str() {
            Some(url) if !url.contains("api.openai.com") => Kind::Local,
            _ => Kind::OpenAi,
        }
    }
}

/// `192.168.1.10:1234` and the like, as the URL of an API.
fn normalized(address: &str) -> Result<String, String> {
    let mut text = address.trim().to_string();
    if !text.is_empty() && !text.contains("://") {
        text = format!("http://{text}");
    }
    while text.ends_with('/') {
        text.pop();
    }
    let rest = text
        .strip_prefix("http://")
        .or_else(|| text.strip_prefix("https://"))
        .filter(|rest| !rest.is_empty() && !rest.starts_with([':', '/']))
        .ok_or("アドレスを 192.168.1.10:1234 のように入力してください")?;
    Ok(if rest.contains('/') {
        text
    } else {
        format!("{text}/v1")
    })
}

struct Connection {
    app: Rc<App>,
    first_run: bool,
    kind: ComboBox,
    local: Stack,
    address: TextInput,
    chat_completions: Checkbox,
    key: PasswordInput,
    model: TextInput,
    models: ComboBox,
    listed: RefCell<Vec<String>>,
    save: Button,
    fetch: Button,
    status: Label,
    /// The API keys in the keychain, by environment variable.
    keys: RefCell<serde_json::Map<String, Value>>,
}

/// The page of the app's own settings. `first_run`: no config file exists
/// yet, so the page says where to start.
pub async fn show(app: &Rc<App>, first_run: bool) {
    let view = app.begin_view();
    let settings = api::get("/api/settings").await;
    if !app.is_view(view) {
        return;
    }
    let built = settings
        .map_err(|error| naui::Error::new("read the settings", error))
        .and_then(|settings| build(app, &settings, first_run));
    match built {
        Ok(page) => app.put_page(&page, crate::app::PAGE_WIDTH),
        Err(error) => crate::failure::show_failure(app, &error.to_string()),
    }
}

/// The button on the settings page that opens this page.
pub fn entry(app: &Rc<App>) -> naui::Result<Button> {
    let button = app.ui.button("接続先と読み上げ…")?;
    let app = Rc::clone(app);
    button.on_click(move || {
        let app = Rc::clone(&app);
        app.clone().spawn(async move { show(&app, false).await });
    });
    Ok(button)
}

fn build(app: &Rc<App>, settings: &Value, first_run: bool) -> naui::Result<Stack> {
    let ui = &app.ui;
    let page = ui.stack(Orientation::Vertical)?;
    page.set_spacing(12.0);
    page.set_padding(Padding::all(16.0));
    page.set_align(Align::Fill);
    let heading = ui.label("接続先と読み上げ")?;
    heading.set_style(TextStyle::Title);
    page.append(&heading);
    if first_run {
        let intro = ui.label(
            "ano が使う AI の接続先を設定してください。同じネットワークの LM Studio や Ollama、または OpenAI・Claude の API を使えます。",
        )?;
        intro.set_wrap(true);
        page.append(&intro);
    }
    page.append(&connection(app, settings, first_run)?);
    page.append(&speech(app)?);
    Ok(page)
}

/// A part of the page under `title`: what goes in the stack shows in the
/// frame.
fn section(app: &App, title: &str) -> naui::Result<(naui::Group, Stack)> {
    let frame = app.ui.group(title)?;
    frame.set_sizing(Sizing::fill_width());
    let section = app.ui.stack(Orientation::Vertical)?;
    section.set_spacing(8.0);
    section.set_align(Align::Fill);
    frame.set_child(&section);
    Ok((frame, section))
}

fn note(app: &App, text: &str) -> naui::Result<Label> {
    let label = app.ui.label(text)?;
    label.set_wrap(true);
    label.set_style(TextStyle::Caption);
    label.set_color(TextColor::Secondary);
    Ok(label)
}

fn connection(app: &Rc<App>, settings: &Value, first_run: bool) -> naui::Result<naui::Group> {
    let ui = &app.ui;
    let values = &settings["values"];
    let (frame, section) = section(app, "接続先")?;

    let kind = ui.combo_box()?;
    let labels: Vec<&str> = KINDS.iter().map(|kind| kind.label()).collect();
    kind.set_items(&labels);
    section.append(&kind);

    let local = ui.stack(Orientation::Vertical)?;
    local.set_spacing(8.0);
    local.set_align(Align::Fill);
    let address = ui.text_input("")?;
    address.set_placeholder("192.168.1.10:1234");
    let chat_completions = ui.checkbox("Chat Completions API を使う")?;
    local.append(&address);
    local.append(&chat_completions);
    local.append(&note(
        app,
        "同じネットワークの LM Studio（1234）や Ollama（11434）などに接続します。サーバー側で、ほかの機器からの接続を許可してください。",
    )?);
    section.append(&local);

    let key = ui.password_input()?;
    section.append(&key);

    let model_heading = ui.label("モデル")?;
    model_heading.set_style(TextStyle::Heading);
    section.append(&model_heading);
    let model = ui.text_input("")?;
    model.set_placeholder("モデル名");
    section.append(&model);
    let models = ui.combo_box()?;
    models.set_visible(false);
    section.append(&models);

    let buttons = ui.flow()?;
    buttons.set_spacing(8.0, 8.0);
    let save = ui.button("保存して使い始める")?;
    let fetch = ui.button("接続してモデルの一覧を取得")?;
    buttons.append(&save);
    buttons.append(&fetch);
    section.append(&buttons);
    let status = ui.label("")?;
    status.set_wrap(true);
    status.set_selectable(true);
    section.append(&status);
    section.append(&note(
        app,
        "API キーはこの端末のキーチェーンに保存し、端末の外へは移しません。",
    )?);

    let keys = host::native(json!({"op": "keychain.load"}));
    let this = Rc::new(Connection {
        app: Rc::clone(app),
        first_run,
        kind: kind.clone(),
        local,
        address,
        chat_completions,
        key,
        model,
        models: models.clone(),
        listed: RefCell::new(Vec::new()),
        save: save.clone(),
        fetch: fetch.clone(),
        status,
        keys: RefCell::new(keys.as_object().cloned().unwrap_or_default()),
    });
    // Until there is a config file, start from a local AI.
    let current = if settings["exists"] == true {
        Kind::of(values)
    } else {
        Kind::Local
    };
    if settings["exists"] == true {
        let api = &values["providers"]["api"];
        if current == Kind::Local {
            this.address
                .set_text(api["base_url"].as_str().unwrap_or_default());
        }
        this.chat_completions
            .set_checked(api["wire_api"] == "chat_completions");
        this.model
            .set_text(values["agent"]["model"].as_str().unwrap_or_default());
    }
    select(&kind, KINDS.iter().position(|kind| *kind == current));
    this.kind_changed();
    kind.on_select({
        let this = Rc::clone(&this);
        move |_| this.kind_changed()
    });
    models.on_select({
        let this = Rc::clone(&this);
        move |index| {
            let name = this.listed.borrow().get(index).cloned();
            if let Some(name) = name {
                this.model.set_text(&name);
            }
        }
    });
    save.on_click({
        let this = Rc::clone(&this);
        move || {
            let this = Rc::clone(&this);
            this.app.clone().spawn(async move {
                if this.save().await {
                    // ano started again: follow it from the start.
                    crate::platform::reload();
                }
            });
        }
    });
    fetch.on_click({
        let this = Rc::clone(&this);
        move || {
            let this = Rc::clone(&this);
            this.app
                .clone()
                .spawn(async move { this.fetch_models().await });
        }
    });
    Ok(frame)
}

impl Connection {
    fn selected(&self) -> Kind {
        self.kind
            .selected()
            .and_then(|index| KINDS.get(index).copied())
            .unwrap_or(Kind::Local)
    }

    fn kind_changed(&self) {
        let kind = self.selected();
        self.local.set_visible(kind == Kind::Local);
        self.key.set_placeholder(if kind == Kind::Local {
            "API キー（必要な場合）"
        } else {
            "API キー"
        });
        let key = self
            .keys
            .borrow()
            .get(kind.key_name())
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        self.key.set_text(&key);
        self.listed.borrow_mut().clear();
        self.models.set_visible(false);
    }

    fn set_status(&self, text: &str, color: TextColor) {
        self.status.set_text(text);
        self.status.set_color(color);
    }

    fn set_busy(&self, busy: bool) {
        self.save.set_enabled(!busy);
        self.fetch.set_enabled(!busy);
    }

    /// `values` with the page's connection; what the page does not show is
    /// kept.
    fn applied(&self, mut values: Value) -> Result<Value, String> {
        if !values.is_object() {
            values = json!({});
        }
        let kind = self.selected();
        // The server gives the provider under `providers.api`, and writes
        // it back in the file's own spelling.
        let providers = values
            .as_object_mut()
            .map(|values| values.entry("providers").or_insert_with(|| json!({})))
            .ok_or("the settings are not a table")?;
        if !providers.is_object() {
            *providers = json!({});
        }
        let api = providers
            .as_object_mut()
            .expect("a table")
            .entry("api")
            .or_insert_with(|| json!({}));
        if !api.is_object() {
            *api = json!({});
        }
        let api = api.as_object_mut().expect("a table");
        api.remove("auth");
        api.insert("api_key_env".into(), json!(kind.key_name()));
        match kind {
            Kind::Local => {
                api.insert("base_url".into(), json!(normalized(&self.address.text())?));
                if self.chat_completions.is_checked() {
                    api.insert("wire_api".into(), json!("chat_completions"));
                } else {
                    api.remove("wire_api");
                }
            }
            Kind::OpenAi => {
                api.remove("base_url");
                api.remove("wire_api");
            }
            Kind::Claude => {
                api.remove("base_url");
                api.insert("wire_api".into(), json!("anthropic"));
            }
        }
        let agent = values
            .as_object_mut()
            .map(|values| values.entry("agent").or_insert_with(|| json!({})))
            .expect("a table");
        if !agent.is_object() {
            *agent = json!({});
        }
        let agent = agent.as_object_mut().expect("a table");
        let model = self.model.text().trim().to_string();
        if model.is_empty() {
            agent.remove("model");
        } else {
            agent.insert("model".into(), json!(model));
        }
        // The connection set here is the one used.
        agent.remove("provider");
        Ok(values)
    }

    /// Write the config file and the keychain, and start ano again with
    /// them. Whether it went well.
    async fn save(&self) -> bool {
        self.set_busy(true);
        self.set_status("保存しています…", TextColor::Secondary);
        let saved = self.try_save().await;
        self.set_busy(false);
        match saved {
            Ok(()) => {
                self.set_status("保存しました", TextColor::Success);
                true
            }
            Err(error) => {
                self.set_status(&error, TextColor::Danger);
                false
            }
        }
    }

    async fn try_save(&self) -> Result<(), String> {
        let settings = api::get("/api/settings").await?;
        let values = self.applied(settings["values"].clone())?;
        let body = json!({"revision": settings["revision"], "values": values});
        api::put_detailed("/api/settings", &body)
            .await
            .map_err(|(error, _)| error)?;
        let kind = self.selected();
        let key = self.key.text().trim().to_string();
        {
            let mut keys = self.keys.borrow_mut();
            if key.is_empty() {
                keys.remove(kind.key_name());
            } else {
                keys.insert(kind.key_name().into(), json!(key));
            }
        }
        let keys = Value::Object(self.keys.borrow().clone());
        let saved = host::native(json!({"op": "keychain.save", "values": keys}));
        if let Some(error) = saved["error"].as_str() {
            return Err(error.to_string());
        }
        host::restart(Some(host::strings(&keys)), false).await
    }

    async fn fetch_models(&self) {
        if !self.save().await {
            return;
        }
        self.set_busy(true);
        let models = api::get("/api/models").await;
        self.set_busy(false);
        let models = match models {
            Ok(models) => models,
            Err(error) => {
                self.set_status(&format!("接続できません: {error}"), TextColor::Danger);
                return;
            }
        };
        let Some(listed) = models["models"].as_array() else {
            self.set_status(
                "この接続先は一覧を返しません。モデル名を入力してください。",
                TextColor::Secondary,
            );
            return;
        };
        let listed: Vec<String> = listed
            .iter()
            .filter_map(|model| model.as_str().map(str::to_string))
            .collect();
        self.set_status(
            &format!("{} 件のモデルがあります", listed.len()),
            TextColor::Success,
        );
        let mut current = self.model.text();
        if self.selected() == Kind::Local && !listed.contains(&current) {
            if let Some(first) = listed.first() {
                self.model.set_text(first);
                current = first.clone();
            }
        }
        let names: Vec<&str> = listed.iter().map(String::as_str).collect();
        self.models.set_items(&names);
        select(
            &self.models,
            listed.iter().position(|name| *name == current),
        );
        self.models.set_visible(!listed.is_empty());
        *self.listed.borrow_mut() = listed;
        if self.first_run {
            self.set_status(
                "モデルを選んだら「保存して使い始める」を押してください",
                TextColor::Secondary,
            );
        }
    }
}

/// The reading aloud: the model, the voice, and how it speaks. The Swift
/// side holds them and reports each change.
struct Speech {
    model: Label,
    progress: ProgressBar,
    prepare: Button,
    cancel: Button,
    automatic: Checkbox,
    voice: ComboBox,
    voices: RefCell<Vec<String>>,
    instructions: TextInput,
    speed: Slider,
    speed_label: Label,
    try_out: Button,
    speaking: Cell<bool>,
    /// The state as last shown, so a change made here is not sent back.
    updating: Cell<bool>,
    _subscription: RefCell<Option<Subscription>>,
}

const SAMPLE: &str = "こんにちは。anoです。今日は何をしましょうか。";

fn speech(app: &Rc<App>) -> naui::Result<naui::Group> {
    let ui = &app.ui;
    let (frame, section) = section(app, "読み上げ")?;
    let model = ui.label("")?;
    model.set_wrap(true);
    let progress = ui.progress_bar()?;
    progress.set_sizing(Sizing::fill_width());
    let model_buttons = ui.flow()?;
    model_buttons.set_spacing(8.0, 8.0);
    let prepare = ui.button("")?;
    let cancel = ui.button("中止")?;
    model_buttons.append(&prepare);
    model_buttons.append(&cancel);
    let automatic = ui.checkbox("返答を自動で読み上げる")?;
    section.append(&model);
    section.append(&progress);
    section.append(&model_buttons);
    section.append(&automatic);
    section.append(&note(
        app,
        "音声はこの端末の中で合成します。モデルの取得には約 1.5 GB の通信と空き容量が必要です。",
    )?);

    let voice_heading = ui.label("声")?;
    voice_heading.set_style(TextStyle::Heading);
    section.append(&voice_heading);
    let voice = ui.combo_box()?;
    section.append(&voice);
    let add = ui.file_picker("参照音声を追加…")?;
    section.append(&add);
    let instructions = ui.text_input("")?;
    instructions.set_placeholder("話し方の指示（例: 落ち着いた話し方。）");
    section.append(&instructions);
    let speed_label = ui.label("")?;
    let speed = ui.slider(0.5, 2.0)?;
    speed.set_sizing(Sizing::fill_width());
    section.append(&speed_label);
    section.append(&speed);
    let try_out = ui.button("試しに読み上げる")?;
    section.append(&try_out);
    section.append(&note(
        app,
        "参照音声には、使用許可のある 3〜10 秒ほどの音声を使ってください。参照音声のある声では、返答の途中から文ごとに読み始めます。無い声では、返答が終わってからまとめて読みます。ファイルアプリの「ano › Voices」にも置けます。",
    )?);

    let this = Rc::new(Speech {
        model,
        progress,
        prepare: prepare.clone(),
        cancel: cancel.clone(),
        automatic: automatic.clone(),
        voice: voice.clone(),
        voices: RefCell::new(Vec::new()),
        instructions: instructions.clone(),
        speed: speed.clone(),
        speed_label,
        try_out: try_out.clone(),
        speaking: Cell::new(false),
        updating: Cell::new(false),
        _subscription: RefCell::new(None),
    });
    host::native(json!({"op": "speech.refresh_voices"}));
    this.show(&host::native(json!({"op": "speech.state"})));
    let weak = Rc::downgrade(&this);
    *this._subscription.borrow_mut() = Some(host::listen(move |event| {
        if event["event"] == "speech" {
            if let Some(this) = weak.upgrade() {
                this.show(event);
            }
        }
    }));

    prepare.on_click(|| {
        host::native(json!({"op": "speech.prepare"}));
    });
    cancel.on_click(|| {
        host::native(json!({"op": "speech.cancel_preparation"}));
    });
    automatic.on_toggle({
        let this = Rc::clone(&this);
        move |on| this.set(json!({"automatic": on}))
    });
    voice.on_select({
        let this = Rc::clone(&this);
        move |index| {
            let name = this.voices.borrow().get(index).cloned();
            if let Some(name) = name {
                this.set(json!({"voice": name}));
            }
        }
    });
    add.on_select(|files| {
        for file in files {
            if let Some(path) = file.path() {
                host::native(json!({"op": "speech.add_voice", "path": path}));
            }
        }
    });
    instructions.on_change({
        let this = Rc::clone(&this);
        move |text| this.set(json!({"instructions": text}))
    });
    speed.on_change({
        let this = Rc::clone(&this);
        move |value| {
            // In steps of 0.1, as the Swift side keeps it.
            let value = (value * 10.0).round() / 10.0;
            this.speed_label.set_text(&format!("速さ {value:.1}"));
            this.set(json!({"speed": value}));
        }
    });
    try_out.on_click({
        let this = Rc::clone(&this);
        move || {
            let speaking = this.speaking.get();
            host::native(if speaking {
                json!({"op": "speech.stop"})
            } else {
                json!({"op": "speech.speak", "text": SAMPLE})
            });
        }
    });
    Ok(frame)
}

impl Speech {
    /// Send a change to the Swift side, unless it comes from showing its
    /// state.
    fn set(&self, change: Value) {
        if self.updating.get() {
            return;
        }
        let mut call = change;
        call["op"] = json!("speech.set");
        host::native(call);
    }

    fn show(&self, state: &Value) {
        self.updating.set(true);
        let phase = state["phase"].as_str().unwrap_or_default();
        let fraction = state["fraction"].as_f64().unwrap_or_default();
        let (text, button) = match phase {
            "notInstalled" => ("モデルがありません", Some("モデルを取得（約 1.5 GB）")),
            "idle" => ("モデル: 取得済み", Some("読み込む")),
            "downloading" => ("", None),
            "loading" => ("読み込んでいます（初回は数分かかります）", None),
            "ready" => ("モデル: 使えます", None),
            "failed" => ("", Some("もう一度")),
            _ => ("", None),
        };
        let text = match phase {
            "downloading" => format!("取得しています {:.0}%", fraction * 100.0),
            "failed" => state["message"]
                .as_str()
                .unwrap_or("失敗しました")
                .to_string(),
            _ => text.to_string(),
        };
        self.model.set_text(&text);
        self.model.set_color(if phase == "failed" {
            TextColor::Danger
        } else {
            TextColor::Default
        });
        self.progress
            .set_visible(phase == "downloading" || phase == "loading");
        self.progress.set_indeterminate(phase == "loading");
        self.progress.set_value(fraction);
        self.prepare.set_visible(button.is_some());
        if let Some(button) = button {
            self.prepare.set_text(button);
        }
        self.cancel.set_visible(phase == "downloading");
        self.automatic
            .set_checked(state["automatic"].as_bool().unwrap_or(false));

        let voices: Vec<(String, String)> = state["voices"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|voice| {
                let name = voice["name"].as_str().unwrap_or_default().to_string();
                let label = match voice["description"].as_str() {
                    Some(description) if !description.is_empty() => {
                        format!("{name}（{description}）")
                    }
                    _ => name.clone(),
                };
                (name, label)
            })
            .collect();
        let current = state["voice"].as_str().unwrap_or_default().to_string();
        let mut names: Vec<String> = voices.iter().map(|(name, _)| name.clone()).collect();
        let mut labels: Vec<String> = voices.into_iter().map(|(_, label)| label).collect();
        if !current.is_empty() && !names.contains(&current) {
            labels.push(format!("{current}（見つかりません）"));
            names.push(current.clone());
        }
        let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        self.voice.set_items(&label_refs);
        select(&self.voice, names.iter().position(|name| *name == current));
        *self.voices.borrow_mut() = names;

        let instructions = state["instructions"].as_str().unwrap_or_default();
        if self.instructions.text() != instructions {
            self.instructions.set_text(instructions);
        }
        let speed = state["speed"].as_f64().unwrap_or(1.0);
        self.speed.set_value(speed);
        self.speed_label.set_text(&format!("速さ {speed:.1}"));
        let speaking = state["speaking"] == true;
        self.speaking.set(speaking);
        self.try_out.set_text(if speaking {
            "止める"
        } else {
            "試しに読み上げる"
        });
        self.try_out
            .set_enabled(speaking || phase != "notInstalled");
        self.updating.set(false);
    }
}

/// Select `index` in `combo`, or nothing.
fn select(combo: &ComboBox, index: Option<usize>) {
    match index {
        Some(index) => combo.set_selected(index),
        None => combo.clear_selection(),
    }
}

/// What the toolbar's speaker shows.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct SpeakerState {
    /// Replies are read aloud as they come.
    pub automatic: bool,
    /// A reply is being read aloud, the pauses between its sentences
    /// included.
    pub reading: bool,
}

impl SpeakerState {
    fn from(state: &Value) -> Self {
        Self {
            automatic: state["automatic"] == true,
            reading: state["reading"] == true,
        }
    }
}

pub fn speaker_state() -> SpeakerState {
    SpeakerState::from(&host::native(json!({"op": "speech.state"})))
}

/// The toolbar's speaker: while a reply is read aloud, a stop button;
/// otherwise reading replies aloud as they come is on (a speaker with
/// waves) or off (crossed out).
pub fn speaker_item(state: SpeakerState) -> naui::ToolbarItem {
    if state.reading {
        naui::ToolbarItem::new(
            naui::ToolbarIcon::Stop,
            "読み上げを止める（返答の読み上げはオンのままです）",
        )
    } else if state.automatic {
        naui::ToolbarItem::new(
            naui::ToolbarIcon::Speaker,
            "返答の読み上げ：オン（押すと止めます）",
        )
    } else {
        naui::ToolbarItem::new(
            naui::ToolbarIcon::SpeakerOff,
            "返答の読み上げ：オフ（押すと、返答を届いた文から読み上げます）",
        )
    }
}

/// Whether replies are read aloud.
pub fn reads_replies() -> bool {
    host::native(json!({"op": "speech.state"}))["automatic"] == true
}

/// While a reply is read aloud, stop it, and leave the rest of the reply
/// unread. Otherwise turn reading replies aloud on or off.
pub fn toggle_reading(ui: &naui::Ui) {
    let state = host::native(json!({"op": "speech.state"}));
    if state["reading"] == true {
        host::native(json!({"op": "speech.interrupt"}));
        return;
    }
    let automatic = state["automatic"] != true;
    host::native(json!({"op": "speech.set", "automatic": automatic}));
    if automatic && state["phase"] == "notInstalled" {
        if let Ok(dialog) = ui.dialog("読み上げのモデルがありません") {
            dialog.set_message(
                "設定の「接続先と読み上げ」で、読み上げのモデル（約 1.5 GB）を取得すると読み上げます。",
            );
            dialog.open();
        }
    }
}

/// Call `on_change` when reading replies aloud is turned on or off, here or
/// in the settings, and when a reply starts or stops being read aloud.
pub fn on_speaker_change(mut on_change: impl FnMut(SpeakerState) + 'static) -> Subscription {
    let mut shown = speaker_state();
    host::listen(move |event| {
        if event["event"] == "speech" {
            let state = SpeakerState::from(event);
            if state != shown {
                shown = state;
                on_change(state);
            }
        }
    })
}

/// Reading replies aloud: the reply to a message sent from here, as it
/// comes.
pub fn begin_reply() {
    host::native(json!({"op": "speech.begin_reply"}));
}

/// The turn ended, with the whole reply or without it.
pub fn end_reply() {
    host::native(json!({"op": "speech.end_reply"}));
}

pub fn reply(text: &str, complete: bool) {
    host::native(json!({"op": "speech.reply", "text": text, "complete": complete}));
}

pub fn stop_speaking() {
    host::native(json!({"op": "speech.stop"}));
}

/// A button that reads `text` aloud, and stops it while it is read; with
/// what keeps its look in step, which lives as long as the button is shown.
pub fn speak_button(app: &App, text: &str) -> naui::Result<(Button, Subscription)> {
    let button = app.ui.button("")?;
    show_speak_button(&button, false);
    let text = text.to_string();
    button.on_click(move || {
        let state = host::native(json!({"op": "speech.state"}));
        host::native(if state["speaking_message"] == true {
            json!({"op": "speech.stop"})
        } else {
            json!({"op": "speech.speak", "text": text, "message": true})
        });
    });
    let shown = button.clone();
    let mut speaking = false;
    let watch = host::listen(move |event| {
        if event["event"] == "speech" && (event["speaking_message"] == true) != speaking {
            speaking = !speaking;
            show_speak_button(&shown, speaking);
        }
    });
    Ok((button, watch))
}

fn show_speak_button(button: &Button, speaking: bool) {
    if speaking {
        button.set_icon(Some(naui::ToolbarIcon::Stop));
        button.set_accessible_label(Some("読み上げを止める"));
        button.set_tooltip(Some("この回答の読み上げを止めます"));
    } else {
        button.set_icon(Some(naui::ToolbarIcon::Speaker));
        button.set_accessible_label(Some("読み上げ"));
        button.set_tooltip(Some("この回答を読み上げます"));
    }
}

/// Problems the Swift side reports, such as a microphone it may not use.
pub fn show_problems(ui: &naui::Ui) -> Subscription {
    let ui = ui.clone();
    host::listen(move |event| {
        if event["event"] != "problem" {
            return;
        }
        let message = event["message"].as_str().unwrap_or_default();
        if let Ok(dialog) = ui.dialog("うまくいきませんでした") {
            dialog.set_message(message);
            dialog.set_buttons(naui::DialogButtons::new().primary("OK"));
            dialog.open();
        }
    })
}
