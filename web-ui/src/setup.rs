//! A conversation not started yet: an empty chat whose first message starts
//! the session, with the device, the working folder, and the branch chosen
//! above the composer, and the preset under it. Sessions may write files and run commands, and approvals are
//! answered as `[agent].approval_mode` says (`auto` unless set).

use crate::{
    api,
    app::{append_capped_centered, App, Choice, Message},
    chat,
    devices::Place,
    folders,
};
use naui::{
    Align, ComboBox, DialogButtons, DialogResponse, EditableComboBox, EventResponse, Key, KeyEvent,
    Label, Orientation, Padding, Sizing, Stack, TextArea, TextColor, TextInput, TextStyle,
};
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

/// How long after the folder was last typed in its branches are read.
const TYPING: Duration = Duration::from_millis(500);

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
    // A whole drive ends in the separator itself.
    match path.strip_prefix(root.trim_end_matches(['/', '\\'])) {
        // The device may be one with Windows.
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            rest.trim_start_matches(['/', '\\']).to_string()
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

pub struct Draft {
    prompt: TextArea,
    send: naui::Button,
    /// The device to start on, shown when there are several.
    device: ComboBox,
    /// The place of each item of `device`.
    places: RefCell<Vec<Place>>,
    place: RefCell<Place>,
    /// What the device offers; `None` until it has said.
    options: RefCell<Option<Rc<Value>>>,
    /// The device is being asked.
    asking: Cell<bool>,
    /// Counts the devices asked, so only the last counts.
    asked: Cell<u64>,
    workspace: TextInput,
    /// Looks through the folders.
    browse: naui::Button,
    /// The branch to work on: empty for the one checked out. Shown when the
    /// folder is in a repository.
    branch: EditableComboBox,
    /// The row that holds it and the device on a phone.
    second_row: Option<Stack>,
    /// What the server said of the folder's branches.
    branches: RefCell<Value>,
    /// Counts the folders whose branches were asked for.
    looked: Cell<u64>,
    preset: ComboBox,
    /// The character to talk as and the id of each item, when there are
    /// several.
    character: Option<(ComboBox, Vec<String>)>,
    /// Names the character, over the title.
    partner: Label,
    note: Label,
    /// A request to start a session is under way.
    starting: Cell<bool>,
    /// What was dictated since: it follows the first message.
    later: RefCell<Vec<String>>,
    /// The number of the view this is shown in.
    #[cfg(target_os = "ios")]
    shown: u64,
    #[cfg(target_os = "ios")]
    composer: u64,
    /// Sends what was dictated into the composer.
    #[cfg(target_os = "ios")]
    dictated: RefCell<Option<crate::host::Subscription>>,
}

/// The view, and its composer's text area to focus once it is shown. It
/// starts on the device `place`, whose `options` it reads when not given.
pub fn build(
    app: &Rc<App>,
    place: &Place,
    options: Option<Rc<Value>>,
    message: Option<Message>,
) -> naui::Result<(Stack, TextArea)> {
    let ui = &app.ui;

    let title = ui.label("何をしますか？")?;
    title.set_style(TextStyle::Title);
    let note = ui.label("")?;
    note.set_wrap(true);
    note.set_selectable(true);
    let known = options.clone().unwrap_or_default();
    let last = app.last_choice(place, &known);
    // Who the conversation will be with, once there are characters.
    let partner = ui.label("")?;
    partner.set_style(TextStyle::Subtitle);
    partner.set_color(TextColor::Secondary);
    let intro = ui.stack(Orientation::Vertical)?;
    intro.set_spacing(10.0);
    intro.set_align(Align::Center);
    intro.set_padding(Padding::all(24.0));
    intro.set_sizing(Sizing::fill());
    intro.append(&partner);
    intro.append(&title);
    append_capped_centered(ui, &intro, &note, 560.0)?;

    let (prompt, send, composer) = chat::composer(app, None)?;

    let preset = chat::preset_box(app, &known, &last.preset)?;
    let workspace = ui.text_input("")?;
    workspace.set_sizing(Sizing::fill_width());
    let browse = chat::icon_button(app, naui::ToolbarIcon::Open, "作業フォルダを一覧から選ぶ")?;
    browse.set_tooltip(Some("作業フォルダを一覧から選びます"));
    let branch = ui.editable_combo_box()?;
    branch.set_accessible_label(Some("ブランチ"));
    branch.set_tooltip(Some(
        "作業するブランチ（空欄は今のブランチ）。ほかのブランチは、フォルダの今の状態を変えずに、専用の作業フォルダ（git worktree）に取り出して作業します。ない名前を入れると、新しく作ります。",
    ));
    branch.set_visible(false);
    let character = crate::character::character_box(app, &last.character)?;
    let device = ui.combo_box()?;
    device.set_tooltip(Some("作業するデバイス（設定の「デバイス」で追加できます）"));

    // Where to work, over the composer: in two rows on a phone, whose width
    // has no room for all of it.
    let row = |top: f64| -> naui::Result<Stack> {
        let row = chat::choice_row(app)?;
        row.set_padding(Padding {
            top,
            bottom: 0.0,
            ..chat::choice_padding()
        });
        Ok(row)
    };
    let folder = row(12.0)?;
    let second_row = if app.is_narrow() {
        let second = row(8.0)?;
        branch.set_sizing(Sizing::fill_width());
        folder.append(&workspace);
        folder.append(&browse);
        second.append(&device);
        second.append(&branch);
        Some(second)
    } else {
        branch.set_sizing(Sizing::new().width(naui::Length::Fixed(260.0)));
        folder.append(&device);
        folder.append(&workspace);
        folder.append(&browse);
        folder.append(&branch);
        None
    };

    let choices = chat::choice_row(app)?;
    if let Some((combo, _)) = &character {
        choices.append(combo);
    }
    choices.append(&preset);
    let gap = ui.stack(Orientation::Horizontal)?;
    gap.set_sizing(Sizing::fill_width());
    choices.append(&gap);
    choices.append(&send);

    let view = ui.stack(Orientation::Vertical)?;
    view.set_sizing(Sizing::fill());
    view.set_align(Align::Fill);
    view.append(&intro);
    view.append(&ui.separator(Orientation::Horizontal)?);
    view.append(&folder);
    if let Some(row) = &second_row {
        view.append(row);
    }
    view.append(&composer);
    view.append(&choices);

    let draft = Rc::new(Draft {
        prompt: prompt.clone(),
        send: send.clone(),
        device,
        places: RefCell::new(Vec::new()),
        place: RefCell::new(place.clone()),
        options: RefCell::new(options),
        asking: Cell::new(false),
        asked: Cell::new(0),
        workspace,
        browse,
        branch,
        second_row,
        branches: RefCell::new(Value::Null),
        looked: Cell::new(0),
        preset,
        character,
        partner,
        note,
        starting: Cell::new(false),
        later: RefCell::new(Vec::new()),
        #[cfg(target_os = "ios")]
        shown: app.view_number(),
        #[cfg(target_os = "ios")]
        composer: crate::device::next_composer(),
        #[cfg(target_os = "ios")]
        dictated: RefCell::new(None),
    });
    if draft.options.borrow().is_some() {
        draft.show_place(app, &last);
    } else {
        draft.ask(app);
    }
    // After asking, which takes down what was said before.
    draft.show_message(message);
    draft.fill_devices(app);
    app.follow_devices(&draft);
    draft.listen(app);
    send.on_click({
        let app = Rc::clone(app);
        let draft = Rc::clone(&draft);
        move || draft.submit(&app)
    });
    #[cfg(target_os = "ios")]
    {
        let (weak, app) = (Rc::downgrade(&draft), Rc::clone(app));
        let dictated = crate::device::on_dictated(&prompt, draft.composer, move |text| {
            if let Some(draft) = weak.upgrade() {
                draft.start(&app, text.to_string());
            }
        });
        *draft.dictated.borrow_mut() = Some(dictated);
    }
    // Enter sends and Shift+Enter breaks the line; a phone's keyboard has
    // no Shift+Enter, so there Return breaks the line.
    if !crate::platform::IOS {
        prompt.on_key_down({
            let app = Rc::clone(app);
            let draft = Rc::clone(&draft);
            move |event: &KeyEvent| {
                if event.key != Key::Enter || event.modifiers.shift {
                    return EventResponse::Continue;
                }
                draft.submit(&app);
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

/// Ask the ano on the chosen device for a session with `body`, and send
/// `text` in it. A folder or a branch that does not exist is created once the
/// user agrees.
fn start_session(app: Rc<App>, draft: Rc<Draft>, body: Value, text: String) {
    draft.set_starting(true);
    let place = draft.place.borrow().clone();
    app.clone().spawn(async move {
        match api::post_detailed(&place.api("sessions"), &body).await {
            Ok(status) => draft.hand_over(&app, &place.mark(status), &text),
            // Still starting while the user decides.
            Err((_, details)) if details["missing_workspace"].is_string() => {
                let folder = details["missing_workspace"].as_str().unwrap_or_default();
                confirm_new_folder(app, draft, folder, body, text);
            }
            Err((_, details)) if details["missing_branch"].is_string() => {
                confirm_new_branch(app, draft, body, text);
            }
            Err((error, _)) => {
                draft.show_error(&error);
                draft.give_back(text);
            }
        }
    });
}

/// Ask whether to make the branch that `body` names, which is not there,
/// and start on it.
fn confirm_new_branch(app: Rc<App>, draft: Rc<Draft>, mut body: Value, text: String) {
    let Ok(dialog) = app.ui.dialog("ブランチを作成しますか？") else {
        draft.give_back(text);
        return;
    };
    let branch = body["branch"].as_str().unwrap_or_default();
    let from = match draft.branches.borrow()["current"].as_str() {
        Some(current) => format!("今のブランチ（{current}）"),
        None => "今のコミット".to_string(),
    };
    dialog.set_message(&format!(
        "「{branch}」はありません。{from}から作成して、このブランチで始めますか？"
    ));
    dialog.set_buttons(DialogButtons::new().primary("作成").cancel("キャンセル"));
    dialog.on_response(move |response| {
        if response == DialogResponse::Primary {
            body["create_branch"] = json!(true);
            start_session(
                Rc::clone(&app),
                Rc::clone(&draft),
                body.clone(),
                text.clone(),
            );
        } else {
            draft.give_back(text.clone());
        }
    });
    dialog.open();
}

/// Ask whether to create `folder` (as the server resolved the request's
/// workspace) and start there.
fn confirm_new_folder(app: Rc<App>, draft: Rc<Draft>, folder: &str, mut body: Value, text: String) {
    let Ok(dialog) = app.ui.dialog("フォルダを作成しますか？") else {
        draft.give_back(text);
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
            draft.give_back(text.clone());
        }
    });
    dialog.open();
}

impl Draft {
    /// Follow what is chosen in the form.
    fn listen(self: &Rc<Self>, app: &Rc<App>) {
        // The form's own widgets must not keep it.
        let weak = Rc::downgrade(self);
        self.device.on_select({
            let (weak, app) = (weak.clone(), Rc::clone(app));
            move |index| {
                let Some(draft) = weak.upgrade() else { return };
                let place = draft.places.borrow().get(index).cloned();
                if let Some(place) = place {
                    *draft.place.borrow_mut() = place;
                    draft.ask(&app);
                }
            }
        });
        if let Some((combo, ids)) = &self.character {
            let (weak, app, ids) = (weak.clone(), Rc::clone(app), ids.clone());
            combo.on_select(move |index| {
                if let (Some(draft), Some(id)) = (weak.upgrade(), ids.get(index)) {
                    draft.show_partner(&app, id);
                    // The default, which is the character's own model.
                    draft.preset.set_selected(0);
                }
            });
        }
        self.workspace.on_change({
            let (weak, app) = (weak.clone(), Rc::clone(app));
            move |_| {
                let Some(draft) = weak.upgrade() else { return };
                draft.hide_branches();
                let looked = draft.looked.get();
                let (weak, app) = (weak.clone(), Rc::clone(&app));
                app.clone().ui.tasks().after(TYPING, move || {
                    // Unless it was typed in again.
                    if let Some(draft) = weak.upgrade().filter(|d| d.looked.get() == looked) {
                        draft.look_up_branches(&app);
                    }
                });
            }
        });
        self.browse.on_click({
            let app = Rc::clone(app);
            move || {
                let Some(draft) = weak.upgrade() else { return };
                let place = draft.place.borrow().clone();
                let (weak, chosen_app) = (weak.clone(), Rc::clone(&app));
                folders::choose(&app, &place.clone(), &draft.workspace.text(), move |path| {
                    // Another device may be chosen since.
                    let Some(draft) = weak.upgrade().filter(|d| *d.place.borrow() == place) else {
                        return;
                    };
                    let options = draft.options.borrow().clone().unwrap_or_default();
                    draft.workspace.set_text(&workspace_field(&options, path));
                    draft.look_up_branches(&chosen_app);
                });
            }
        });
    }

    /// Offer the devices there are, keeping the one chosen.
    fn fill_devices(&self, app: &App) {
        let places = app.places();
        let names: Vec<_> = places.iter().map(Place::name).collect();
        self.device.set_items(&names);
        let chosen = places
            .iter()
            .position(|place| *place == *self.place.borrow());
        self.device.set_selected(chosen.unwrap_or(0));
        self.device.set_visible(places.len() > 1);
        *self.places.borrow_mut() = places;
        self.show_second_row();
    }

    /// The devices were changed on the settings page, over the form.
    pub fn devices_changed(self: &Rc<Self>, app: &Rc<App>) {
        self.fill_devices(app);
        let gone = !self.places.borrow().contains(&*self.place.borrow());
        if gone {
            *self.place.borrow_mut() = Place::here();
        }
        // Another ano may answer at another address, and one that could not
        // be reached may be now.
        if (gone || !self.place.borrow().is_here()) && !self.starting.get() {
            self.ask(app);
        }
    }

    /// Ask the chosen device what it offers, and show that.
    fn ask(self: &Rc<Self>, app: &Rc<App>) {
        let place = self.place.borrow().clone();
        self.options.borrow_mut().take();
        self.asking.set(true);
        self.asked.set(self.asked.get() + 1);
        let asked = self.asked.get();
        self.hide_branches();
        self.workspace.set_text("");
        self.workspace.set_placeholder("接続しています…");
        self.workspace.set_enabled(false);
        self.browse.set_enabled(false);
        self.preset.set_enabled(false);
        self.show_message(None);
        self.show_character(app);
        let (draft, app) = (Rc::clone(self), Rc::clone(app));
        app.clone().spawn(async move {
            let options = app.read_options(&place).await;
            if draft.asked.get() != asked {
                return;
            }
            draft.asking.set(false);
            match options {
                Ok(options) => {
                    let last = app.last_choice(&place, &options);
                    *draft.options.borrow_mut() = Some(options);
                    app.note_reach(&place, None);
                    draft.show_place(&app, &last);
                }
                Err(error) => {
                    draft.workspace.set_placeholder("作業フォルダ");
                    draft.show_error(&error);
                    app.note_reach(&place, Some(&error));
                }
            }
        });
    }

    /// Show what the chosen device offers, starting with `last`.
    fn show_place(self: &Rc<Self>, app: &Rc<App>, last: &Choice) {
        let options = self.options.borrow().clone().unwrap_or_default();
        chat::fill_preset_box(&self.preset, &options, &last.preset);
        self.workspace.set_text(&last.workspace);
        self.workspace.set_placeholder(if limited(&options) {
            "作業フォルダ（空欄は起動したフォルダ）"
        } else {
            "作業フォルダ"
        });
        self.workspace.set_tooltip(Some(workspace_note(&options)));
        self.set_starting(self.starting.get());
        self.show_character(app);
        self.look_up_branches(app);
    }

    /// The characters are this device's: on another, the ano there talks as
    /// its own.
    fn show_character(&self, app: &App) {
        let here = self.place.borrow().is_here();
        if let Some((combo, _)) = &self.character {
            combo.set_visible(here);
        }
        if here {
            let character = match &self.character {
                Some(_) => self.character(),
                None => crate::character::FIRST.to_string(),
            };
            self.show_partner(app, &character);
        } else {
            self.partner.set_visible(false);
            app.speak_as("");
        }
    }

    fn show_partner(&self, app: &App, id: &str) {
        app.speak_as(id);
        match crate::character::name_of(&app.home_value(), id) {
            Some(name) => {
                self.partner.set_text(&format!("{name}と話す"));
                self.partner.set_visible(true);
            }
            None => self.partner.set_visible(false),
        }
    }

    /// The id of the character chosen.
    fn character(&self) -> String {
        self.character
            .as_ref()
            .and_then(|(combo, ids)| combo.selected().and_then(|index| ids.get(index).cloned()))
            .unwrap_or_else(|| crate::character::FIRST.to_string())
    }

    /// Offer the branches of the folder, once they are read.
    fn look_up_branches(self: &Rc<Self>, app: &Rc<App>) {
        self.hide_branches();
        let can = self
            .options
            .borrow()
            .as_ref()
            .is_some_and(|options| options["can_choose_branches"] == true);
        if !can {
            return;
        }
        let looked = self.looked.get();
        let place = self.place.borrow().clone();
        let path = place.api_about("branches", &self.workspace.text());
        let draft = Rc::downgrade(self);
        app.spawn(async move {
            // A folder that is not there, or not to be used, has none; the
            // user hears of that when starting.
            let Ok(branches) = api::get(&path).await else {
                return;
            };
            let Some(draft) = draft.upgrade().filter(|d| d.looked.get() == looked) else {
                return;
            };
            let Some(names) = branch_names(&branches) else {
                return;
            };
            draft.branch.set_items(&names);
            draft
                .branch
                .set_placeholder(&match branches["current"].as_str() {
                    Some(current) => format!("今のブランチ（{current}）"),
                    None => "今のコミット".to_string(),
                });
            *draft.branches.borrow_mut() = branches;
            draft.show_branches(true);
        });
    }

    /// Work on the branch checked out, until those of another folder are
    /// read.
    fn hide_branches(&self) {
        self.looked.set(self.looked.get() + 1);
        *self.branches.borrow_mut() = Value::Null;
        self.branch.clear();
        self.show_branches(false);
    }

    fn show_branches(&self, shown: bool) {
        self.branch.set_visible(shown);
        self.show_second_row();
    }

    /// Show the second row while there is something in it.
    fn show_second_row(&self) {
        if let Some(row) = &self.second_row {
            row.set_visible(self.device.is_visible() || self.branch.is_visible());
        }
    }

    /// Start a session with the composer's text as its first message,
    /// unless one is starting.
    fn submit(self: &Rc<Self>, app: &Rc<App>) {
        let text = self.prompt.text();
        if text.trim().is_empty() || self.starting.get() || !self.is_ready(app) {
            return;
        }
        self.set_prompt("");
        self.start(app, text);
    }

    /// Whether the chosen device has said what it offers. Asks it again when
    /// it could not be reached before.
    fn is_ready(self: &Rc<Self>, app: &Rc<App>) -> bool {
        let ready = self.options.borrow().is_some();
        if !ready && !self.asking.get() {
            self.ask(app);
        }
        ready
    }

    /// Start a session with `text`, which is not in the composer.
    fn start(self: &Rc<Self>, app: &Rc<App>, text: String) {
        if self.starting.get() {
            self.later.borrow_mut().push(text);
            return;
        }
        if !self.is_ready(app) {
            self.give_back(text);
            return;
        }
        let options = self.options.borrow().clone().unwrap_or_default();
        let choice = Choice {
            place: self.place.borrow().clone(),
            workspace: self.workspace.text(),
            preset: chat::preset_name(&options, self.preset.selected()),
            character: self.character(),
        };
        let character = if choice.place.is_here() {
            choice.character.as_str()
        } else {
            crate::character::FIRST
        };
        let mut body = new_session(&options, &choice.workspace, &choice.preset, character);
        app.remember_choice(choice);
        let branch = self.branch.text().trim().to_string();
        // Empty where there are none to choose.
        if !branch.is_empty() {
            body["branch"] = json!(branch);
        }
        start_session(Rc::clone(app), Rc::clone(self), body, text);
    }

    /// Go on in the session `status`, which was started with `text`.
    fn hand_over(&self, app: &Rc<App>, status: &Value, text: &str) {
        let carried = self.carried(app);
        app.open_session_sending(status, text, carried.as_ref());
        if let Some(chat) = app.chat() {
            for text in self.later.borrow_mut().drain(..) {
                chat.send_text(&text);
            }
            if carried.is_none() {
                chat.compose(&self.prompt.text());
            }
        }
    }

    /// The composer's text area, when the session can go on with it: on a
    /// phone, where the keyboard and what is dictated stay with it. Not once
    /// the user went to another view.
    #[cfg(target_os = "ios")]
    fn carried(&self, app: &App) -> Option<chat::Carried> {
        if !app.is_view(self.shown) {
            return None;
        }
        // The session listens to the same composer from here on.
        self.dictated.borrow_mut().take();
        Some(chat::Carried {
            prompt: self.prompt.clone(),
            composer: self.composer,
        })
    }

    #[cfg(not(target_os = "ios"))]
    fn carried(&self, _app: &App) -> Option<chat::Carried> {
        None
    }

    /// No session was started: put `text` and what followed it back in the
    /// composer.
    fn give_back(&self, text: String) {
        let mut lines = vec![text];
        lines.append(&mut self.later.borrow_mut());
        lines.push(self.prompt.text());
        lines.retain(|line| !line.is_empty());
        self.set_prompt(&lines.join("\n"));
        self.set_starting(false);
    }

    fn set_prompt(&self, text: &str) {
        #[cfg(target_os = "ios")]
        crate::device::set_prompt(&self.prompt, self.composer, text);
        #[cfg(not(target_os = "ios"))]
        self.prompt.set_text(text);
    }

    fn set_starting(&self, starting: bool) {
        self.starting.set(starting);
        self.send.set_enabled(!starting);
        self.device.set_enabled(!starting);
        let known = self.options.borrow().is_some();
        self.workspace.set_enabled(known && !starting);
        self.browse.set_enabled(known && !starting);
        self.branch.set_enabled(!starting);
        self.preset.set_enabled(known && !starting);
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

/// The names in the server's answer about a folder's branches; `None` where
/// there are none to choose.
fn branch_names(branches: &Value) -> Option<Vec<String>> {
    let branches = branches["branches"].as_array()?;
    let names = branches.iter().filter_map(|branch| branch["name"].as_str());
    Some(names.map(str::to_string).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_shows_as_seen_from_where_the_server_started() {
        let field =
            |root: &str, path: &str| workspace_field(&json!({ "workspace_root": root }), path);
        assert_eq!(field("/src", "/src/app"), "app");
        assert_eq!(field("/src", "/src"), "");
        assert_eq!(field("/src", "/srcs/app"), "");
        assert_eq!(field("/", "/Users/me/app"), "Users/me/app");
        assert_eq!(field("/", "/"), "");
        assert_eq!(field(r"C:\", r"C:\src\app"), r"src\app");
        assert_eq!(workspace_field(&json!({}), "/src/app"), "/src/app");
    }
}
