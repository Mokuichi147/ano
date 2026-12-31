//! What only the iOS app has: the first page, of the connection (where ano
//! sends the model's requests, with the API key in the keychain) and of
//! reading replies aloud, before a config file exists; what the settings page
//! uses of them later (the keychain, reading aloud); and the voice buttons
//! beside the composer.

use crate::{
    api,
    app::App,
    host::{self, Subscription},
};
use naui::{
    Align, Button, ButtonRole, Checkbox, ComboBox, Label, Orientation, Padding, PasswordInput,
    ProgressBar, Sizing, Slider, Stack, TextColor, TextInput, TextStyle,
};
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

/// What a provider points at, as the page offers it.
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

    /// The name a provider set up here gets.
    fn provider_name(self) -> &'static str {
        match self {
            Kind::Local => "local",
            Kind::OpenAi => "openai",
            Kind::Claude => "claude",
        }
    }

    /// The kind of `provider`, an entry of `[providers]`.
    fn of(provider: &Value) -> Self {
        if provider["wire_api"] == "anthropic" {
            return Kind::Claude;
        }
        match provider["base_url"].as_str() {
            Some(url) if !url.contains("api.openai.com") => Kind::Local,
            _ => Kind::OpenAi,
        }
    }
}

/// The model of `[agent]` in the config file's `values`, and the provider
/// its entry of `[models]` names.
fn in_use(values: &Value) -> Option<(String, String)> {
    let name = values["agent"]["model"].as_str()?;
    let entry = values["models"].get(name)?;
    if let Some(provider) = entry["provider"].as_str() {
        return Some((name.to_string(), provider.to_string()));
    }
    let (model, provider) = name.rsplit_once('@')?;
    Some((model.to_string(), provider.to_string()))
}

/// The provider of `values` that the connection of `kind` is written to: the
/// one in use when it is of this kind, else one of the kind under its usual
/// name, else a name that is free.
fn provider_for(values: &Value, kind: Kind) -> String {
    let fits = |name: &str| {
        values["providers"]
            .get(name)
            .map(|provider| Kind::of(provider) == kind)
    };
    if let Some((_, provider)) = in_use(values) {
        if fits(&provider) == Some(true) {
            return provider;
        }
    }
    let usual = kind.provider_name();
    std::iter::once(usual.to_string())
        .chain((2..).map(|number| format!("{usual}-{number}")))
        .find(|name| fits(name) != Some(false))
        .expect("a free name")
}

/// The environment variable of the API key of `provider`: the one it has, so
/// a key set on the settings page stays its key, else that of `kind`.
fn key_name(values: &Value, provider: &str, kind: Kind) -> String {
    values["providers"]
        .get(provider)
        .and_then(|provider| provider["api_key_env"].as_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(kind.key_name())
        .to_string()
}

/// Register `model` of `provider` in `values`, and make it that of `[agent]`.
fn choose_model(values: &mut Value, provider: &str, model: &str) {
    let on = |entry: &Value| entry["provider"] == provider;
    let taken = ["models", "presets"]
        .iter()
        .filter_map(|table| values[*table].get(model))
        .any(|entry| !on(entry));
    let name = if taken {
        format!("{model}@{provider}")
    } else {
        model.to_string()
    };
    if values["models"].get(&name).is_none() {
        values["models"][&name] = if taken {
            json!({})
        } else {
            json!({"provider": provider})
        };
    }
    values["agent"]["model"] = json!(name);
}

/// `192.168.1.10:1234` and the like, as the URL of an API.
pub fn normalized(address: &str) -> Result<String, String> {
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

/// The API keys in the keychain, by environment variable.
pub fn load_keys() -> serde_json::Map<String, Value> {
    host::native(json!({"op": "keychain.load"}))
        .as_object()
        .cloned()
        .unwrap_or_default()
}

/// Keep `keys` in the keychain, in place of what it held.
pub fn save_keys(keys: &serde_json::Map<String, Value>) -> Result<(), String> {
    let saved = host::native(json!({"op": "keychain.save", "values": Value::Object(keys.clone())}));
    match saved["error"].as_str() {
        Some(error) => Err(error.to_string()),
        None => {
            UNREAD_KEYS.set(true);
            Ok(())
        }
    }
}

thread_local! {
    /// Whether the keychain has changed since ano, which runs in this
    /// process, started with what it held.
    static UNREAD_KEYS: Cell<bool> = const { Cell::new(false) };
}

/// Start ano again with the config file and the API keys of the keychain,
/// which it reads from its environment only when it starts.
pub async fn restart() -> Result<(), String> {
    let keys = Value::Object(load_keys());
    host::restart(Some(host::strings(&keys)), false).await?;
    UNREAD_KEYS.set(false);
    Ok(())
}

/// [`restart`], only when the keychain has changed since ano started: it
/// stops the turns under way.
pub async fn restart_for_keys() -> Result<(), String> {
    if UNREAD_KEYS.get() {
        restart().await?;
    }
    Ok(())
}

struct Connection {
    app: Rc<App>,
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
    /// The settings as the page was opened.
    values: Value,
}

/// The page shown when no config file exists yet: where to start, with the
/// connection and reading aloud. Later the settings page holds them.
pub async fn show_first_run(app: &Rc<App>) {
    let view = app.begin_view();
    let settings = api::get("/api/settings").await;
    if !app.is_view(view) {
        return;
    }
    let built = settings
        .map_err(|error| naui::Error::new("read the settings", error))
        .and_then(|settings| build(app, &settings));
    match built {
        Ok(page) => app.put_page(&page, crate::app::PAGE_WIDTH),
        Err(error) => crate::failure::show_failure(app, &error.to_string()),
    }
}

fn build(app: &Rc<App>, settings: &Value) -> naui::Result<Stack> {
    let ui = &app.ui;
    let page = ui.stack(Orientation::Vertical)?;
    page.set_spacing(12.0);
    page.set_padding(Padding::all(16.0));
    page.set_align(Align::Fill);
    let heading = ui.label("接続先と読み上げ")?;
    heading.set_style(TextStyle::Title);
    page.append(&heading);
    page.append(&connection(app, settings)?);
    let (frame, section) = section(app, "読み上げ")?;
    section.append(&speech(app)?);
    page.append(&frame);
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

fn connection(app: &Rc<App>, settings: &Value) -> naui::Result<naui::Group> {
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
    address.set_tooltip(Some(
        "同じネットワークの LM Studio（1234）や Ollama（11434）などのアドレス。サーバー側で、ほかの機器からの接続を許可してください",
    ));
    local.append(&address);
    local.append(&chat_completions);
    section.append(&local);

    let key = ui.password_input()?;
    key.set_tooltip(Some(
        "API キーはこの端末のキーチェーンに保存し、端末の外へは移しません",
    ));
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
    save.set_role(ButtonRole::Primary);
    let fetch = ui.button("接続してモデルの一覧を取得")?;
    buttons.append(&save);
    buttons.append(&fetch);
    section.append(&buttons);
    let status = ui.label("")?;
    status.set_wrap(true);
    status.set_selectable(true);
    section.append(&status);

    let this = Rc::new(Connection {
        app: Rc::clone(app),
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
        keys: RefCell::new(load_keys()),
        values: values.clone(),
    });
    // Until a model is in use, start from a local AI.
    let mut current = Kind::Local;
    if let Some((model, provider)) = in_use(values) {
        let provider = &values["providers"][&provider];
        current = Kind::of(provider);
        if current == Kind::Local {
            this.address
                .set_text(provider["base_url"].as_str().unwrap_or_default());
        }
        this.chat_completions
            .set_checked(provider["wire_api"] == "chat_completions");
        this.model.set_text(&model);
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
                if this.model.text().trim().is_empty() {
                    this.set_status(
                        "モデル名を入力するか、一覧から選んでください",
                        TextColor::Danger,
                    );
                    return;
                }
                if this.save().await.is_some() {
                    // ano started again: follow it from the start.
                    this.app.reload();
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
            .get(&key_name(
                &self.values,
                &provider_for(&self.values, kind),
                kind,
            ))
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

    /// `values` with the page's connection, and the name of its provider;
    /// what the page does not show is kept.
    fn applied(&self, mut values: Value) -> Result<(Value, String), String> {
        if !values.is_object() {
            values = json!({});
        }
        for table in ["providers", "models", "agent"] {
            if !values[table].is_object() {
                values[table] = json!({});
            }
        }
        let kind = self.selected();
        let name = provider_for(&values, kind);
        let mut provider = values["providers"]
            .get(&name)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        provider.remove("auth");
        // The connection set here is the one used.
        provider.remove("enabled");
        provider.insert("api_key_env".into(), json!(key_name(&values, &name, kind)));
        match kind {
            Kind::Local => {
                let url = normalized(&self.address.text())?;
                provider.insert("base_url".into(), json!(url));
                if self.chat_completions.is_checked() {
                    provider.insert("wire_api".into(), json!("chat_completions"));
                } else {
                    provider.remove("wire_api");
                }
            }
            Kind::OpenAi => {
                provider.remove("base_url");
                provider.remove("wire_api");
            }
            Kind::Claude => {
                provider.remove("base_url");
                provider.insert("wire_api".into(), json!("anthropic"));
            }
        }
        values["providers"][&name] = Value::Object(provider);
        let model = self.model.text().trim().to_string();
        if model.is_empty() {
            if let Some(agent) = values["agent"].as_object_mut() {
                agent.remove("model");
            }
        } else {
            choose_model(&mut values, &name, &model);
        }
        Ok((values, name))
    }

    /// Write the config file and the keychain, and start ano again with
    /// them. The provider it set up, when it went well.
    async fn save(&self) -> Option<String> {
        self.set_busy(true);
        self.set_status("保存しています…", TextColor::Secondary);
        let saved = self.try_save().await;
        self.set_busy(false);
        match saved {
            Ok(provider) => {
                self.set_status("保存しました", TextColor::Success);
                Some(provider)
            }
            Err(error) => {
                self.set_status(&error, TextColor::Danger);
                None
            }
        }
    }

    async fn try_save(&self) -> Result<String, String> {
        let settings = api::get("/api/settings").await?;
        let (values, provider) = self.applied(settings["values"].clone())?;
        let body = json!({"revision": settings["revision"], "values": values});
        api::put_detailed("/api/settings", &body)
            .await
            .map_err(|(error, _)| error)?;
        let key_name = key_name(&values, &provider, self.selected());
        let key = self.key.text().trim().to_string();
        {
            let mut keys = self.keys.borrow_mut();
            if key.is_empty() {
                keys.remove(&key_name);
            } else {
                keys.insert(key_name, json!(key));
            }
        }
        save_keys(&self.keys.borrow())?;
        restart().await?;
        Ok(provider)
    }

    async fn fetch_models(&self) {
        let Some(provider) = self.save().await else {
            return;
        };
        self.set_busy(true);
        let models = api::get(&format!("/api/models?provider={provider}")).await;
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
        self.set_status(
            "モデルを選んだら「保存して使い始める」を押してください",
            TextColor::Secondary,
        );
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
    /// Says that the character's voice is read in instead.
    character_voice: Label,
    instructions: TextInput,
    speed: Slider,
    speed_label: Label,
    volume: Slider,
    volume_label: Label,
    try_out: Button,
    speaking: Cell<bool>,
    /// The state as last shown, so a change made here is not sent back.
    updating: Cell<bool>,
    _subscription: RefCell<Option<Subscription>>,
}

const SAMPLE: &str = "こんにちは。anoです。今日は何をしましょうか。";

/// What reading aloud is set with, in a stack: on the first page and in
/// the settings. A change takes effect at once, as it is the device's own,
/// not the config file's.
pub fn speech(app: &Rc<App>) -> naui::Result<Stack> {
    let ui = &app.ui;
    let section = ui.stack(Orientation::Vertical)?;
    section.set_spacing(8.0);
    section.set_align(Align::Fill);
    let model = ui.label("")?;
    model.set_wrap(true);
    let progress = ui.progress_bar()?;
    progress.set_sizing(Sizing::fill_width());
    let model_buttons = ui.flow()?;
    model_buttons.set_spacing(8.0, 8.0);
    let prepare = ui.button("")?;
    prepare.set_tooltip(Some(
        "音声はこの端末の中で合成します。約 1.5 GB の通信と空き容量が必要です",
    ));
    let cancel = ui.button("中止")?;
    cancel.set_role(ButtonRole::Destructive);
    model_buttons.append(&prepare);
    model_buttons.append(&cancel);
    let automatic = ui.checkbox("返答を自動で読み上げる")?;
    section.append(&model);
    section.append(&progress);
    section.append(&model_buttons);
    section.append(&automatic);

    let voice_heading = ui.label("声")?;
    voice_heading.set_style(TextStyle::Heading);
    section.append(&voice_heading);
    let voice = ui.combo_box()?;
    section.append(&voice);
    let character_voice = ui.label("")?;
    character_voice.set_wrap(true);
    character_voice.set_color(TextColor::Secondary);
    character_voice.set_visible(false);
    section.append(&character_voice);
    let add = ui.file_picker("参照音声を追加…")?;
    add.set_tooltip(Some(
        "使用許可のある 3〜10 秒ほどの音声を使ってください。ファイルアプリの「ano › Voices」にも置けます",
    ));
    section.append(&add);
    let instructions = ui.text_input("")?;
    instructions.set_placeholder("話し方の指示（例: 落ち着いた話し方。）");
    section.append(&instructions);
    let speed_label = ui.label("")?;
    let speed = ui.slider(0.5, 2.0)?;
    speed.set_sizing(Sizing::fill_width());
    section.append(&speed_label);
    section.append(&speed);
    let volume_label = ui.label("")?;
    let volume = ui.slider(0.0, 3.0)?;
    volume.set_sizing(Sizing::fill_width());
    volume.set_tooltip(Some(
        "100% が元の大きさです。読み上げの途中でも変えられます",
    ));
    section.append(&volume_label);
    section.append(&volume);
    let try_out = ui.button("試しに読み上げる")?;
    section.append(&try_out);

    let this = Rc::new(Speech {
        model,
        progress,
        prepare: prepare.clone(),
        cancel: cancel.clone(),
        automatic: automatic.clone(),
        voice: voice.clone(),
        voices: RefCell::new(Vec::new()),
        character_voice,
        instructions: instructions.clone(),
        speed: speed.clone(),
        speed_label,
        volume: volume.clone(),
        volume_label,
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
    volume.on_change({
        let this = Rc::clone(&this);
        move |value| {
            // In steps of 10%, as the Swift side keeps it.
            let value = (value * 10.0).round() / 10.0;
            this.volume_label.set_text(&volume_text(value));
            this.set(json!({"volume": value}));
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
    Ok(section)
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

        let current = state["voice"].as_str().unwrap_or_default().to_string();
        let (names, labels) = voice_items(state, &current);
        let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        self.voice.set_items(&label_refs);
        select(&self.voice, names.iter().position(|name| *name == current));
        *self.voices.borrow_mut() = names;
        let character = state["character_voice"].as_str().unwrap_or_default();
        self.character_voice.set_visible(!character.is_empty());
        self.character_voice.set_text(&format!(
            "いまはキャラクターの声「{character}」で読み上げます"
        ));

        let instructions = state["instructions"].as_str().unwrap_or_default();
        if self.instructions.text() != instructions {
            self.instructions.set_text(instructions);
        }
        let speed = state["speed"].as_f64().unwrap_or(1.0);
        self.speed.set_value(speed);
        self.speed_label.set_text(&format!("速さ {speed:.1}"));
        let volume = state["volume"].as_f64().unwrap_or(1.0);
        self.volume.set_value(volume);
        self.volume_label.set_text(&volume_text(volume));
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

fn volume_text(volume: f64) -> String {
    format!("音量 {:.0}%", volume * 100.0)
}

/// The voices of `state` (from `speech.state`) as names and labels for a
/// combo box, with `current` at the end when the device has no such voice.
fn voice_items(state: &Value, current: &str) -> (Vec<String>, Vec<String>) {
    let (mut names, mut labels): (Vec<String>, Vec<String>) = state["voices"]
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
        .unzip();
    if !current.is_empty() && !names.iter().any(|name| name == current) {
        labels.push(format!("{current}（見つかりません）"));
        names.push(current.to_string());
    }
    (names, labels)
}

/// Read replies aloud in the character's `voice`, in place of the voice
/// chosen in the settings; empty goes back to that one. The Swift side
/// keeps the settings' voice as it is.
pub fn use_character_voice(voice: &str) {
    host::native(json!({"op": "speech.character", "voice": voice}));
}

/// A choice of the character's voice: the device's own setting first, then
/// the device's voices.
pub struct VoiceChoice {
    combo: ComboBox,
    /// The voice of each item; "" for the device's setting.
    names: Vec<String>,
}

impl VoiceChoice {
    pub fn new(app: &App, current: &str) -> naui::Result<Self> {
        host::native(json!({"op": "speech.refresh_voices"}));
        let state = host::native(json!({"op": "speech.state"}));
        let (voices, labels) = voice_items(&state, current);
        let mut names = vec![String::new()];
        names.extend(voices);
        let mut items = vec!["この端末の設定".to_string()];
        items.extend(labels);
        let combo = app.ui.combo_box()?;
        let item_refs: Vec<&str> = items.iter().map(String::as_str).collect();
        combo.set_items(&item_refs);
        select(&combo, names.iter().position(|name| name == current));
        Ok(Self { combo, names })
    }

    pub fn widget(&self) -> &ComboBox {
        &self.combo
    }

    /// The voice chosen; "" for the device's setting.
    pub fn chosen(&self) -> String {
        self.combo
            .selected()
            .and_then(|index| self.names.get(index).cloned())
            .unwrap_or_default()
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

/// Whether replies are read aloud: when the user has turned it on, or while
/// they talk on the voice page.
pub fn reads_replies() -> bool {
    host::native(json!({"op": "speech.state"}))["reads"] == true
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
                "設定の「この端末 › 読み上げ」で、読み上げのモデル（約 1.5 GB）を取得すると読み上げます。",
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
/// `number`, not 0, tells which of the replies is read.
pub fn speak_button(app: &App, text: &str, number: u64) -> naui::Result<(Button, Subscription)> {
    let button = app.ui.button("")?;
    let mut speaking = host::native(json!({"op": "speech.state"}))["speaking_message"] == number;
    show_speak_button(&button, speaking);
    let text = text.to_string();
    button.on_click(move || {
        let state = host::native(json!({"op": "speech.state"}));
        host::native(if state["speaking_message"] == number {
            json!({"op": "speech.stop"})
        } else {
            json!({"op": "speech.speak", "text": text, "message": number})
        });
    });
    let shown = button.clone();
    let watch = host::listen(move |event| {
        if event["event"] == "speech" && (event["speaking_message"] == number) != speaking {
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

/// A number that tells a composer from the others: see [`on_dictated`].
pub fn next_composer() -> u64 {
    thread_local!(static LAST: std::cell::Cell<u64> = const { std::cell::Cell::new(0) });
    LAST.with(|last| {
        last.set(last.get() + 1);
        last.get()
    })
}

/// Call `send` with what the user dictated into `prompt`, the text area of
/// `composer`, with the keyboard's microphone once they pause, if the settings
/// say so. It was already taken out of the prompt, which may hold what they
/// said since.
pub fn on_dictated(
    prompt: &naui::TextArea,
    composer: u64,
    mut send: impl FnMut(&str) + 'static,
) -> Subscription {
    // Only composers send what is dictated, not the settings' text areas.
    prompt.on_focus_change(move |focused| {
        host::native(json!({
            "op": "keyboard_dictation.composer",
            "composer": composer,
            "focused": focused,
        }));
    });
    host::listen(move |event| {
        if event["event"] == "dictated" && event["composer"] == composer {
            send(event["text"].as_str().unwrap_or_default());
        }
    })
}

/// Set the text of `prompt`, the text area of `composer`, which the user may
/// be dictating into. Dictation
/// would write what it heard again over a text set under it, so it stops
/// first, and starts again when what is dictated is sent by itself.
pub fn set_prompt(prompt: &naui::TextArea, composer: u64, text: &str) {
    host::native(json!({"op": "keyboard_dictation.replacing", "composer": composer}));
    prompt.set_text(text);
    host::native(json!({"op": "keyboard_dictation.replaced", "composer": composer}));
}

/// Whether what was dictated is sent without the send button, and after how
/// long a pause. It takes effect at once, as reading aloud does.
pub fn dictation(app: &App) -> naui::Result<Stack> {
    let state = host::native(json!({"op": "keyboard_dictation.state"}));
    let section = app.ui.stack(Orientation::Vertical)?;
    section.set_spacing(4.0);
    section.set_align(Align::Fill);
    let sends = app.ui.checkbox("音声入力を自動で送信する")?;
    sends.set_checked(state["sends"] == true);
    sends.set_tooltip(Some(
        "キーボードのマイクで話した文だけを送ります。返答の途中に話した分は、作業の区切りで伝わります",
    ));
    section.append(&sends);
    let label = app.ui.label("")?;
    let pause = app.ui.slider(
        state["shortest"].as_f64().unwrap_or(1.0),
        state["longest"].as_f64().unwrap_or(10.0),
    )?;
    pause.set_sizing(Sizing::fill_width());
    let seconds = state["pause"].as_f64().unwrap_or(2.0);
    pause.set_value(seconds);
    pause.set_enabled(state["sends"] == true);
    let show = {
        let label = label.clone();
        move |seconds: f64| {
            label.set_text(&format!(
                "送るまでの時間: 最後の 1 文字から {seconds:.1} 秒"
            ))
        }
    };
    show(seconds);
    sends.on_toggle({
        let pause = pause.clone();
        move |on| {
            pause.set_enabled(on);
            host::native(json!({"op": "keyboard_dictation.set", "sends": on}));
        }
    });
    pause.on_change(move |seconds| {
        let seconds = (seconds * 10.0).round() / 10.0;
        show(seconds);
        host::native(json!({"op": "keyboard_dictation.set", "pause": seconds}));
    });
    section.append(&label);
    section.append(&pause);
    Ok(section)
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
