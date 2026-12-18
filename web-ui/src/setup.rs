//! The form that starts a session: its working folder, preset, permissions,
//! and approval mode.

use crate::{
    api,
    app::{App, Message},
};
use naui::{
    Align, Button, Checkbox, ComboBox, DialogButtons, DialogResponse, EventResponse, Key, KeyEvent,
    Label, Orientation, Padding, Sizing, Stack, TextColor, TextInput, TextStyle,
};
use serde_json::{json, Map, Value};
use std::{cell::Cell, rc::Rc};

use crate::timeline::APPROVAL_MODES;

/// What the workspace field accepts, as the server allows it.
fn workspace_note(options: &Value) -> &'static str {
    if limited(options) {
        "起動したフォルダからの相対パス（空欄は起動したフォルダ）。エージェントのファイル操作とコマンドはこのフォルダの中で行われます"
    } else {
        "~ はホームディレクトリ。エージェントのファイル操作とコマンドはこのフォルダの中で行われます"
    }
}

/// Whether the server limits workspaces to the folder it started in, in
/// which case the field takes a path relative to it.
fn limited(options: &Value) -> bool {
    options["workspace_root"].is_string()
}

/// What the workspace field starts with: nothing (the folder the server
/// started in) when it takes relative paths, the full path otherwise.
fn workspace_default(options: &Value) -> &str {
    if limited(options) {
        ""
    } else {
        options["default_workspace"].as_str().unwrap_or_default()
    }
}

struct Form {
    options: Rc<Value>,
    workspace: TextInput,
    preset: ComboBox,
    writes: Checkbox,
    exec: Checkbox,
    approval: ComboBox,
    error: Label,
    start: Button,
    /// A request to start a session is under way.
    starting: Cell<bool>,
}

pub fn build(app: &Rc<App>, options: &Rc<Value>, message: Option<Message>) -> naui::Result<Stack> {
    let ui = &app.ui;
    let card = ui.stack(Orientation::Vertical)?;
    card.set_spacing(10.0);
    card.set_sizing(Sizing::fill_width());
    card.set_align(Align::Fill);

    let title = ui.label("新しいセッション")?;
    title.set_style(TextStyle::Title);
    card.append(&title);

    let workspace = ui.text_input(workspace_default(options))?;
    workspace.set_sizing(Sizing::fill_width());
    if limited(options) {
        workspace.set_placeholder("例: projects/app");
    }
    let note = ui.label(workspace_note(options))?;
    note.set_color(TextColor::Secondary);
    note.set_wrap(true);
    card.append(&caption(app, "作業フォルダ")?);
    card.append(&workspace);
    card.append(&note);

    let preset = ui.combo_box()?;
    let mut presets = vec![format!(
        "default — {}",
        options["default_preset"]["summary"]
            .as_str()
            .unwrap_or_default()
    )];
    for preset in options["presets"].as_array().into_iter().flatten() {
        let detail = preset["description"]
            .as_str()
            .or(preset["summary"].as_str())
            .unwrap_or_default();
        presets.push(format!(
            "{} — {detail}",
            preset["name"].as_str().unwrap_or_default()
        ));
    }
    preset.set_items(&presets.iter().map(String::as_str).collect::<Vec<_>>());
    preset.set_selected(0);
    preset.set_sizing(Sizing::fill_width());
    card.append(&caption(app, "プリセット")?);
    card.append(&preset);

    card.append(&caption(app, "権限")?);
    let writes = ui.checkbox("ファイルの書き込み・編集")?;
    let exec = ui.checkbox("コマンドの実行")?;
    card.append(&writes);
    card.append(&exec);

    card.append(&caption(app, "承認モード")?);
    let approval = ui.combo_box()?;
    approval.set_items(&APPROVAL_MODES.map(|(_, label)| label));
    approval.set_sizing(Sizing::fill_width());
    card.append(&approval);

    let error = ui.label("")?;
    error.set_wrap(true);
    error.set_selectable(true);
    card.append(&error);
    let start = ui.button("開始")?;
    start.set_tooltip(Some("作業フォルダの欄で Enter を押しても開始します"));
    card.append(&start);

    let form = Rc::new(Form {
        options: Rc::clone(options),
        workspace,
        preset,
        writes,
        exec,
        approval,
        error,
        start: start.clone(),
        starting: Cell::new(false),
    });
    form.select_approval(options["default_approval_mode"].as_str().unwrap_or("ask"));
    form.show_message(message);
    start.on_click({
        let app = Rc::clone(app);
        let form = Rc::clone(&form);
        move || form.submit(&app)
    });
    form.workspace.on_key_down({
        let app = Rc::clone(app);
        let form = Rc::clone(&form);
        move |event: &KeyEvent| {
            if event.key != Key::Enter {
                return EventResponse::Continue;
            }
            form.submit(&app);
            EventResponse::Handled
        }
    });

    // Center the card in the page.
    let page = ui.stack(Orientation::Vertical)?;
    page.set_align(Align::Center);
    page.set_padding(Padding::all(32.0));
    page.set_sizing(Sizing::fill());
    let frame = ui.group("")?;
    frame.set_padding(Padding::all(16.0));
    frame.set_sizing(Sizing::fill_width().max_width(640.0));
    frame.set_child(&card);
    page.append(&frame);
    Ok(page)
}

/// Ask the server for a session with `body`. A folder that does not exist is
/// created once the user agrees.
fn start_session(app: Rc<App>, form: Rc<Form>, body: Value) {
    form.set_starting(true);
    app.clone().spawn(async move {
        match api::post_detailed("/api/sessions", &body).await {
            Ok(status) => app.open_session(&status),
            // Still starting while the user decides.
            Err((_, details)) if details["missing_workspace"].is_string() => {
                let folder = details["missing_workspace"].as_str().unwrap_or_default();
                confirm_new_folder(app, form, folder, body);
            }
            Err((error, _)) => {
                form.show_message(Some(Message::error(error)));
                form.set_starting(false);
            }
        }
    });
}

/// Ask whether to create `folder` (as the server resolved the request's
/// workspace) and start there.
fn confirm_new_folder(app: Rc<App>, form: Rc<Form>, folder: &str, mut body: Value) {
    let Ok(dialog) = app.ui.dialog("フォルダを作成しますか？") else {
        form.set_starting(false);
        return;
    };
    dialog.set_message(&format!(
        "「{folder}」はありません。作成して、このフォルダで始めますか？"
    ));
    dialog.set_buttons(DialogButtons::new().primary("作成").cancel("キャンセル"));
    dialog.on_response(move |response| {
        if response == DialogResponse::Primary {
            body["create_workspace"] = json!(true);
            start_session(Rc::clone(&app), Rc::clone(&form), body.clone());
        } else {
            form.set_starting(false);
        }
    });
    dialog.open();
}

fn caption(app: &App, text: &str) -> naui::Result<Label> {
    let label = app.ui.label(text)?;
    label.set_style(TextStyle::Heading);
    label.set_color(TextColor::Secondary);
    Ok(label)
}

impl Form {
    /// Start a session with what the form says, unless one is starting.
    fn submit(self: &Rc<Self>, app: &Rc<App>) {
        if !self.starting.get() {
            start_session(Rc::clone(app), Rc::clone(self), self.request());
        }
    }

    fn set_starting(&self, starting: bool) {
        self.starting.set(starting);
        self.start.set_enabled(!starting);
    }

    fn select_approval(&self, mode: &str) {
        if let Some(index) = APPROVAL_MODES.iter().position(|(name, _)| *name == mode) {
            self.approval.set_selected(index);
        }
    }

    /// The body of `POST /api/sessions`.
    fn request(&self) -> Value {
        let mut body = Map::new();
        body.insert("workspace".into(), json!(self.workspace.text()));
        body.insert("allow_writes".into(), json!(self.writes.is_checked()));
        body.insert("allow_exec".into(), json!(self.exec.is_checked()));
        let mode = self
            .approval
            .selected()
            .and_then(|index| APPROVAL_MODES.get(index))
            .map_or("ask", |(name, _)| name);
        body.insert("approval_mode".into(), json!(mode));
        if let Some(name) = self
            .preset
            .selected()
            .filter(|index| *index > 0)
            .and_then(|index| self.options["presets"].get(index - 1))
            .and_then(|preset| preset["name"].as_str())
        {
            body.insert("preset".into(), json!(name));
        }
        Value::Object(body)
    }

    fn show_message(&self, message: Option<Message>) {
        match message {
            Some(message) => {
                self.error.set_text(&message.text);
                self.error.set_color(message.color);
            }
            None => self.error.set_text(""),
        }
    }
}
