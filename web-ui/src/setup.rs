//! A conversation not started yet: an empty chat whose first message starts
//! the session, with the preset and the working folder chosen under the
//! composer. Sessions may write files and run commands, and approvals are
//! answered as `[agent].approval_mode` says (`auto` unless set).

use crate::{
    api,
    app::{App, Message},
    chat,
};
use naui::{
    Align, ComboBox, DialogButtons, DialogResponse, EventResponse, Key, KeyEvent, Label,
    Orientation, Padding, Sizing, Stack, TextArea, TextColor, TextInput, TextStyle,
};
use serde_json::{json, Value};
use std::{cell::Cell, rc::Rc};

/// What the workspace field accepts, as the server allows it.
fn workspace_note(options: &Value) -> &'static str {
    if limited(options) {
        "作業フォルダは起動したフォルダからの相対パスです（空欄は起動したフォルダ）。最初のメッセージを送ると変えられません。"
    } else {
        "作業フォルダの ~ はホームディレクトリです。最初のメッセージを送ると変えられません。"
    }
}

/// Whether the server limits workspaces to the folder it started in, in
/// which case the field takes a path relative to it.
fn limited(options: &Value) -> bool {
    options["workspace_root"].is_string()
}

/// How the workspace field shows the folder `path` of an earlier session:
/// relative to the server's folder when the server limits workspaces to it.
pub fn workspace_field(options: &Value, path: &str) -> String {
    let Some(root) = options["workspace_root"].as_str() else {
        return path.to_string();
    };
    match path.strip_prefix(root) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            rest.trim_start_matches('/').to_string()
        }
        _ => String::new(),
    }
}

/// What the workspace field starts with when nothing was used before: the
/// folder the server started in.
pub fn default_workspace(options: &Value) -> String {
    if limited(options) {
        String::new()
    } else {
        options["default_workspace"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }
}

struct Draft {
    prompt: TextArea,
    send: naui::Button,
    workspace: TextInput,
    preset: ComboBox,
    /// The character to talk as and the id of each item, when there are
    /// several.
    character: Option<(ComboBox, Vec<String>)>,
    note: Label,
    /// A request to start a session is under way.
    starting: Cell<bool>,
}

/// The view, and its composer's text area to focus once it is shown.
pub fn build(
    app: &Rc<App>,
    options: &Rc<Value>,
    message: Option<Message>,
) -> naui::Result<(Stack, TextArea)> {
    let ui = &app.ui;

    let title = ui.label("何をしますか？")?;
    title.set_style(TextStyle::Title);
    let note = ui.label("")?;
    note.set_wrap(true);
    note.set_selectable(true);
    note.set_sizing(Sizing::fill_width().max_width(560.0));
    let last = app.last_choice(options);
    // Who the conversation will be with, once there are characters.
    let partner = ui.label("")?;
    partner.set_style(TextStyle::Subtitle);
    partner.set_color(TextColor::Secondary);
    let show_partner = {
        let (app, partner) = (Rc::clone(app), partner.clone());
        move |id: &str| match crate::character::name_of(&app.home_value(), id) {
            Some(name) => {
                partner.set_text(&format!("{name}と話す"));
                partner.set_visible(true);
            }
            None => partner.set_visible(false),
        }
    };
    show_partner(&last.character);
    let intro = ui.stack(Orientation::Vertical)?;
    intro.set_spacing(10.0);
    intro.set_align(Align::Center);
    intro.set_padding(Padding::all(24.0));
    intro.set_sizing(Sizing::fill());
    intro.append(&partner);
    intro.append(&title);
    intro.append(&note);

    let (prompt, send, composer) = chat::composer(app)?;

    let preset = chat::preset_box(app, options, &last.preset)?;
    let workspace = ui.text_input(&last.workspace)?;
    workspace.set_sizing(Sizing::fill_width());
    workspace.set_placeholder(if limited(options) {
        "作業フォルダ（空欄は起動したフォルダ）"
    } else {
        "作業フォルダ"
    });
    workspace.set_tooltip(Some(workspace_note(options)));
    let character = crate::character::character_box(app, &last.character)?;
    app.speak_as(&last.character);
    let choices = chat::choice_row(app)?;
    if let Some((combo, ids)) = &character {
        let (app, ids, preset) = (Rc::clone(app), ids.clone(), preset.clone());
        combo.on_select(move |index| {
            if let Some(id) = ids.get(index) {
                app.speak_as(id);
                show_partner(id);
                // The default, which is the character's own model.
                preset.set_selected(0);
            }
        });
        choices.append(combo);
    }
    choices.append(&preset);
    choices.append(&workspace);
    choices.append(&send);

    let view = ui.stack(Orientation::Vertical)?;
    view.set_sizing(Sizing::fill());
    view.set_align(Align::Fill);
    view.append(&intro);
    view.append(&ui.separator(Orientation::Horizontal)?);
    view.append(&composer);
    view.append(&choices);

    let draft = Rc::new(Draft {
        prompt: prompt.clone(),
        send: send.clone(),
        workspace,
        preset,
        character,
        note,
        starting: Cell::new(false),
    });
    draft.show_message(message);
    send.on_click({
        let app = Rc::clone(app);
        let draft = Rc::clone(&draft);
        let options = Rc::clone(options);
        move || draft.submit(&app, &options)
    });
    // Enter sends and Shift+Enter breaks the line; a phone's keyboard has
    // no Shift+Enter, so there Return breaks the line.
    if !crate::platform::IOS {
        prompt.on_key_down({
            let app = Rc::clone(app);
            let draft = Rc::clone(&draft);
            let options = Rc::clone(options);
            move |event: &KeyEvent| {
                if event.key != Key::Enter || event.modifiers.shift {
                    return EventResponse::Continue;
                }
                draft.submit(&app, &options);
                EventResponse::Handled
            }
        });
    }
    Ok((view, prompt))
}

/// The body of `POST /api/sessions` for `workspace`, `preset`, and
/// `character`: the session may write files, and run commands where the
/// server can, and its approvals follow the server's default mode.
pub fn new_session(options: &Value, workspace: &str, preset: &str, character: &str) -> Value {
    let mut body = json!({
        "workspace": workspace,
        "allow_writes": true,
        "allow_exec": options["can_run_commands"] != false,
    });
    if preset != chat::DEFAULT_PRESET {
        body["preset"] = json!(preset);
    }
    if !character.is_empty() && character != crate::character::FIRST {
        body["character"] = json!(character);
    }
    body
}

/// Ask the server for a session with `body`, and send `text` in it. A
/// folder that does not exist is created once the user agrees.
fn start_session(app: Rc<App>, draft: Rc<Draft>, body: Value, text: String) {
    draft.set_starting(true);
    app.clone().spawn(async move {
        match api::post_detailed("/api/sessions", &body).await {
            Ok(status) => app.open_session_sending(&status, &text),
            // Still starting while the user decides.
            Err((_, details)) if details["missing_workspace"].is_string() => {
                let folder = details["missing_workspace"].as_str().unwrap_or_default();
                confirm_new_folder(app, draft, folder, body, text);
            }
            Err((error, _)) => {
                draft.show_error(&error);
                draft.set_starting(false);
            }
        }
    });
}

/// Ask whether to create `folder` (as the server resolved the request's
/// workspace) and start there.
fn confirm_new_folder(app: Rc<App>, draft: Rc<Draft>, folder: &str, mut body: Value, text: String) {
    let Ok(dialog) = app.ui.dialog("フォルダを作成しますか？") else {
        draft.set_starting(false);
        return;
    };
    dialog.set_message(&format!(
        "「{folder}」はありません。作成して、このフォルダで始めますか？"
    ));
    dialog.set_buttons(DialogButtons::new().primary("作成").cancel("キャンセル"));
    dialog.on_response(move |response| {
        if response == DialogResponse::Primary {
            body["create_workspace"] = json!(true);
            start_session(
                Rc::clone(&app),
                Rc::clone(&draft),
                body.clone(),
                text.clone(),
            );
        } else {
            draft.set_starting(false);
        }
    });
    dialog.open();
}

impl Draft {
    /// Start a session with the composer's text as its first message,
    /// unless one is starting.
    fn submit(self: &Rc<Self>, app: &Rc<App>, options: &Value) {
        let text = self.prompt.text();
        if text.trim().is_empty() || self.starting.get() {
            return;
        }
        let preset = chat::preset_name(options, self.preset.selected());
        let workspace = self.workspace.text();
        let character = self
            .character
            .as_ref()
            .and_then(|(combo, ids)| combo.selected().and_then(|index| ids.get(index).cloned()))
            .unwrap_or_else(|| crate::character::FIRST.to_string());
        app.remember_choice(&workspace, &preset, &character);
        start_session(
            Rc::clone(app),
            Rc::clone(self),
            new_session(options, &workspace, &preset, &character),
            text,
        );
    }

    fn set_starting(&self, starting: bool) {
        self.starting.set(starting);
        self.send.set_enabled(!starting);
        self.workspace.set_enabled(!starting);
        self.preset.set_enabled(!starting);
        if let Some((combo, _)) = &self.character {
            combo.set_enabled(!starting);
        }
    }

    fn show_error(&self, text: &str) {
        self.note.set_text(text);
        self.note.set_color(TextColor::Danger);
    }

    /// Show `message` under the title, or nothing.
    fn show_message(&self, message: Option<Message>) {
        match message {
            Some(message) => {
                self.note.set_text(&message.text);
                self.note.set_color(message.color);
            }
            None => self.note.set_text(""),
        }
    }
}
