//! A conversation not started yet: an empty chat whose first message starts
//! the session. Under the composer, where the session then says where it
//! works and with which preset, both can be chosen. Sessions may write files
//! and run commands, and approvals are answered as `[agent].approval_mode`
//! says (`auto` unless set).

use crate::{
    api,
    app::{append_capped_centered, default_folder, folder_name, may_work_in, App, Choice, Message},
    chat,
    devices::{Place, Spot},
    folders,
};
use naui::{
    Align, ComboBox, DialogButtons, DialogResponse, EventResponse, Key, KeyEvent, Label,
    Orientation, Padding, Sizing, Stack, TextArea, TextColor, TextStyle,
};
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

/// The last of the places offered, which lets the user choose any.
const ELSEWHERE: &str = "ほかの場所を選ぶ…";

pub struct Draft {
    prompt: TextArea,
    send: naui::Button,
    /// Where to work: here, or where the user worked lately.
    whereabouts: ComboBox,
    /// The place of each item of `whereabouts` but the last, and what they
    /// are called.
    spots: RefCell<Vec<Spot>>,
    names: RefCell<Vec<String>>,
    spot: RefCell<Spot>,
    /// What the device offers; `None` until it has said.
    options: RefCell<Option<Rc<Value>>>,
    /// The device is being asked.
    asking: Cell<bool>,
    /// Counts the devices asked, so only the last counts.
    asked: Cell<u64>,
    /// The branch checked out in the folder, once it is read.
    checked_out: RefCell<Option<String>>,
    /// Counts the folders whose branch was asked for.
    looked: Cell<u64>,
    preset: ComboBox,
    /// The character to talk as, shown when there are several.
    character: ComboBox,
    /// The id and the name of each of its items.
    characters: RefCell<Vec<(String, String)>>,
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
    let whereabouts = ui.combo_box()?;
    whereabouts.set_tooltip(Some(
        "作業する場所（最初のメッセージを送ると変えられません）",
    ));
    let character = crate::character::character_box(app)?;
    let choices = chat::choice_row(app)?;
    choices.append(&character);
    choices.append(&preset);
    choices.append(&whereabouts);
    if app.is_narrow() {
        // What is left of the row, cutting a long name off.
        whereabouts.set_sizing(Sizing::fill_width());
    } else {
        let gap = ui.stack(Orientation::Horizontal)?;
        gap.set_sizing(Sizing::fill_width());
        choices.append(&gap);
    }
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
        whereabouts,
        spots: RefCell::new(Vec::new()),
        names: RefCell::new(Vec::new()),
        spot: RefCell::new(Spot {
            place: place.clone(),
            folder: last.workspace.clone(),
            branch: String::new(),
        }),
        options: RefCell::new(options),
        asking: Cell::new(false),
        asked: Cell::new(0),
        checked_out: RefCell::new(None),
        looked: Cell::new(0),
        preset,
        character,
        characters: RefCell::new(Vec::new()),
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
    draft.fill_characters(app, &last.character);
    if draft.options.borrow().is_some() {
        draft.show_device(app, &last);
    } else {
        draft.ask(app);
    }
    // After asking, which takes down what was said before.
    draft.show_message(message);
    app.follow_devices(&draft);
    draft.listen(app);
    if app.known_options(&Place::here()).is_none() {
        // To name the folder of this device among the places.
        let (weak, app) = (Rc::downgrade(&draft), Rc::clone(app));
        app.clone().spawn(async move {
            let read = app.read_options(&Place::here()).await;
            if let (Ok(_), Some(draft)) = (read, weak.upgrade()) {
                draft.fill_spots(&app);
            }
        });
    }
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
    let place = draft.spot.borrow().place.clone();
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
                draft.give_back(&app, text);
            }
        }
    });
}

/// Ask whether to make the branch that `body` names, which is not there,
/// and start on it.
fn confirm_new_branch(app: Rc<App>, draft: Rc<Draft>, mut body: Value, text: String) {
    let Ok(dialog) = app.ui.dialog("ブランチを作成しますか？") else {
        draft.give_back(&app, text);
        return;
    };
    let branch = body["branch"].as_str().unwrap_or_default();
    let from = match draft.checked_out.borrow().as_deref() {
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
            draft.give_back(&app, text.clone());
        }
    });
    dialog.open();
}

/// Ask whether to create `folder` (as the server resolved the request's
/// workspace) and start there.
fn confirm_new_folder(app: Rc<App>, draft: Rc<Draft>, folder: &str, mut body: Value, text: String) {
    let Ok(dialog) = app.ui.dialog("フォルダを作成しますか？") else {
        draft.give_back(&app, text);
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
            draft.give_back(&app, text.clone());
        }
    });
    dialog.open();
}

impl Draft {
    /// Follow what is chosen in the form.
    fn listen(self: &Rc<Self>, app: &Rc<App>) {
        // The form's own widgets must not keep it.
        let weak = Rc::downgrade(self);
        self.whereabouts.on_select({
            let (weak, app) = (weak.clone(), Rc::clone(app));
            move |index| {
                let Some(draft) = weak.upgrade() else { return };
                let spot = draft.spots.borrow().get(index).cloned();
                match spot {
                    Some(spot) => draft.work_at(&app, spot),
                    None => draft.choose_elsewhere(&app),
                }
            }
        });
        self.character.on_select({
            let (weak, app) = (weak.clone(), Rc::clone(app));
            move |_| {
                if let Some(draft) = weak.upgrade() {
                    draft.show_partner(&app, &draft.character());
                    // The default, which is the character's own model.
                    draft.preset.set_selected(0);
                }
            }
        });
    }

    /// Let the user choose any device, folder, and branch.
    fn choose_elsewhere(self: &Rc<Self>, app: &Rc<App>) {
        // Not what the user works at.
        self.mark_spot();
        let (weak, chosen_app) = (Rc::downgrade(self), Rc::clone(app));
        let start = self.spot.borrow().clone();
        folders::choose(app, &start, move |spot| {
            // The session may have started since.
            if let Some(draft) = weak.upgrade().filter(|draft| !draft.starting.get()) {
                draft.work_at(&chosen_app, spot);
            }
        });
    }

    fn work_at(self: &Rc<Self>, app: &Rc<App>, spot: Spot) {
        let moved = spot.place != self.spot.borrow().place;
        *self.spot.borrow_mut() = spot;
        if moved || self.options.borrow().is_none() {
            self.ask(app);
        } else {
            self.look_up_branch(app);
        }
    }

    /// Offer the places there are, with the one chosen among them.
    fn fill_spots(&self, app: &App) {
        let chosen = self.spot.borrow().clone();
        let mut spots = app.recent_spots();
        let same = |spot: &Spot| spot.place == chosen.place && spot.folder == chosen.folder;
        match spots.iter_mut().find(|spot| same(spot)) {
            Some(spot) => spot.branch.clone_from(&chosen.branch),
            None => spots.insert(0, chosen.clone()),
        }
        let checked_out = self.checked_out.borrow();
        let branch = Some(chosen.branch.as_str())
            .filter(|branch| !branch.is_empty())
            .or(checked_out.as_deref());
        let mut names: Vec<String> = spots
            .iter()
            .map(|spot| spot_name(&spots, spot, branch.filter(|_| same(spot))))
            .collect();
        names.push(ELSEWHERE.to_string());
        // Filling it again would close it while the user looks at it.
        if *self.names.borrow() != names {
            self.whereabouts.set_items(&names);
            *self.names.borrow_mut() = names;
        }
        *self.spots.borrow_mut() = spots;
        self.mark_spot();
    }

    /// Show the place chosen as the one selected.
    fn mark_spot(&self) {
        let chosen = self.spot.borrow();
        let index = self.spots.borrow().iter().position(|spot| *spot == *chosen);
        let index = index.unwrap_or(0);
        self.whereabouts.set_selected(index);
        if let Some(name) = self.names.borrow().get(index) {
            // On a phone this is read in place of what is selected.
            self.whereabouts
                .set_accessible_label(Some(&format!("作業する場所: {name}")));
        }
    }

    /// The sessions, whose folders are offered, were listed again.
    pub fn sessions_changed(&self, app: &App) {
        self.fill_spots(app);
    }

    /// The devices were changed on the settings page, over the form.
    pub fn devices_changed(self: &Rc<Self>, app: &Rc<App>) {
        let mut places = app.places().into_iter();
        let place = places.find(|place| *place == self.spot.borrow().place);
        let gone = place.is_none();
        match place {
            // As it is called now.
            Some(place) => self.spot.borrow_mut().place = place,
            None => *self.spot.borrow_mut() = Spot::default(),
        }
        // Another ano may answer at another address, and one that could not
        // be reached may be now.
        if (gone || !self.spot.borrow().place.is_here()) && !self.starting.get() {
            self.ask(app);
        } else {
            self.fill_spots(app);
        }
    }

    /// Ask the chosen device what it offers, and show that.
    fn ask(self: &Rc<Self>, app: &Rc<App>) {
        let place = self.spot.borrow().place.clone();
        self.options.borrow_mut().take();
        self.asking.set(true);
        self.asked.set(self.asked.get() + 1);
        let asked = self.asked.get();
        self.forget_branch();
        self.fill_spots(app);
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
                    draft.show_device(&app, &last);
                }
                Err(error) => {
                    draft.show_error(&error);
                    app.note_reach(&place, Some(&error));
                }
            }
        });
    }

    /// Show what the chosen device offers, starting with `last`.
    fn show_device(self: &Rc<Self>, app: &Rc<App>, last: &Choice) {
        let options = self.options.borrow().clone().unwrap_or_default();
        chat::fill_preset_box(&self.preset, &options, &last.preset);
        {
            let mut spot = self.spot.borrow_mut();
            if spot.folder.is_empty() || !may_work_in(&options, &spot.folder) {
                spot.folder = default_folder(&options);
                spot.branch.clear();
            }
        }
        self.set_starting(self.starting.get());
        self.show_character(app);
        self.look_up_branch(app);
    }

    /// The characters are this device's: on another that does not share
    /// them, the ano there talks as its own.
    pub fn show_character(&self, app: &App) {
        self.fill_characters(app, &self.character());
        let here = app.shares_characters(&self.spot.borrow().place);
        let several = self.characters.borrow().len() > 1;
        self.character.set_visible(here && several);
        if here {
            self.show_partner(app, &self.character());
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
        let chosen = self.character.selected();
        chosen
            .and_then(|index| {
                let characters = self.characters.borrow();
                characters.get(index).map(|(id, _)| id.clone())
            })
            .unwrap_or_else(|| crate::character::FIRST.to_string())
    }

    /// Offer the characters there are, with `chosen` selected.
    fn fill_characters(&self, app: &App, chosen: &str) {
        let characters = crate::character::choices(app);
        if characters == *self.characters.borrow() {
            return;
        }
        let names: Vec<&str> = characters.iter().map(|(_, name)| name.as_str()).collect();
        self.character.set_items(&names);
        let selected = characters.iter().position(|(id, _)| id == chosen);
        if !characters.is_empty() {
            self.character.set_selected(selected.unwrap_or(0));
        }
        *self.characters.borrow_mut() = characters;
    }

    /// The device `place` offers something else now, as when its settings
    /// changed.
    pub fn offers_changed(self: &Rc<Self>, app: &Rc<App>, place: &Place) {
        if self.spot.borrow().place == *place && !self.starting.get() {
            self.ask(app);
        }
    }

    /// Say which branch is checked out in the folder, once it is read.
    fn look_up_branch(self: &Rc<Self>, app: &Rc<App>) {
        self.forget_branch();
        self.fill_spots(app);
        let options = self.options.borrow().clone().unwrap_or_default();
        if options["can_choose_branches"] != true {
            return;
        }
        let looked = self.looked.get();
        let spot = self.spot.borrow().clone();
        let path = spot.place.api_about("branches", &spot.folder);
        let (draft, app) = (Rc::downgrade(self), Rc::clone(app));
        app.clone().spawn(async move {
            // A folder that is not there has none; the user hears of that
            // when starting.
            let Ok(branches) = api::get(&path).await else {
                return;
            };
            let Some(draft) = draft.upgrade().filter(|d| d.looked.get() == looked) else {
                return;
            };
            *draft.checked_out.borrow_mut() = branches["current"].as_str().map(str::to_string);
            draft.fill_spots(&app);
        });
    }

    fn forget_branch(&self) {
        self.looked.set(self.looked.get() + 1);
        self.checked_out.borrow_mut().take();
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
            self.give_back(app, text);
            return;
        }
        let options = self.options.borrow().clone().unwrap_or_default();
        let spot = self.spot.borrow().clone();
        let choice = Choice {
            place: spot.place,
            workspace: spot.folder,
            preset: chat::preset_name(&options, self.preset.selected()),
            character: self.character(),
        };
        let character = if app.shares_characters(&choice.place) {
            choice.character.as_str()
        } else {
            crate::character::FIRST
        };
        let mut body = new_session(&options, &choice.workspace, &choice.preset, character);
        app.remember_choice(choice);
        if !spot.branch.is_empty() {
            body["branch"] = json!(spot.branch);
        }
        start_session(Rc::clone(app), Rc::clone(self), body, text);
    }

    /// Start a session with what was said on the voice page.
    #[cfg(target_os = "ios")]
    pub fn say(self: &Rc<Self>, app: &Rc<App>, text: String) {
        self.start(app, text);
    }

    /// The number of the view this is shown in.
    #[cfg(target_os = "ios")]
    pub fn view_number(&self) -> u64 {
        self.shown
    }

    /// Where the session is to run.
    #[cfg(target_os = "ios")]
    pub fn place(&self) -> Place {
        self.spot.borrow().place.clone()
    }

    /// A session is being started.
    #[cfg(target_os = "ios")]
    pub fn is_starting(&self) -> bool {
        self.starting.get()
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
    fn give_back(&self, app: &App, text: String) {
        let mut lines = vec![text];
        lines.append(&mut self.later.borrow_mut());
        lines.push(self.prompt.text());
        lines.retain(|line| !line.is_empty());
        self.set_prompt(&lines.join("\n"));
        self.set_starting(false);
        #[cfg(target_os = "ios")]
        if let Some(voice) = app.voice() {
            voice.fail("会話を始められませんでした。話した言葉は、前の画面の入力欄に戻しました。そちらで理由を確かめてください。");
        }
        #[cfg(not(target_os = "ios"))]
        let _ = app;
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
        self.whereabouts.set_enabled(!starting);
        let known = self.options.borrow().is_some();
        self.preset.set_enabled(known && !starting);
        self.character.set_enabled(!starting);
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

/// What `spot`, one of `spots`, is called, with `branch` when that is known.
fn spot_name(spots: &[Spot], spot: &Spot, branch: Option<&str>) -> String {
    // The device has not said where it starts.
    if spot.folder.is_empty() {
        return spot.place.name().to_string();
    }
    let name = folder_name(&spot.folder);
    let alike = spots.iter().any(|other| {
        other.place == spot.place
            && other.folder != spot.folder
            && folder_name(&other.folder) == name
    });
    let name = if alike {
        // Told apart by the folder each is in.
        let above = spot.folder[..spot.folder.len() - name.len()].trim_end_matches(['/', '\\']);
        chat::place_name(
            &format!("{}/{name}", folder_name(above)),
            branch,
            &spot.place,
        )
    } else {
        chat::place_name(name, branch, &spot.place)
    };
    // Among folders of other devices, this one is named too.
    if spot.place.is_here() && spots.iter().any(|other| !other.place.is_here()) {
        format!("{name} · {}", spot.place.name())
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(folder: &str) -> Spot {
        Spot {
            folder: folder.to_string(),
            ..Spot::default()
        }
    }

    #[test]
    fn folders_of_the_same_name_are_told_apart() {
        let spots = [at("/src/app"), at("/work/app"), at("/src/notes"), at("")];
        let name = |index: usize, branch| spot_name(&spots, &spots[index], branch);
        assert_eq!(name(0, Some("main")), "src/app（main）");
        assert_eq!(name(1, None), "work/app");
        assert_eq!(name(2, None), "notes");
        assert_eq!(name(3, None), "このデバイス");
    }

    #[test]
    fn this_device_is_named_only_beside_others() {
        let mac = Place::of(&json!({"device": {"id": "1", "name": "Mac"}}));
        let there = Spot {
            place: mac,
            ..at("/src/app")
        };
        let spots = [at("/home/notes"), there];
        assert_eq!(spot_name(&spots, &spots[0], None), "notes · このデバイス");
        assert_eq!(spot_name(&spots, &spots[1], None), "app · Mac");
        assert_eq!(spot_name(&spots[..1], &spots[0], None), "notes");
    }

    #[test]
    fn only_folders_in_the_one_the_server_is_limited_to_are_offered() {
        let may = |root: &str, path: &str| may_work_in(&json!({ "workspace_root": root }), path);
        assert!(may("/src", "/src/app"));
        assert!(may("/src", "/src"));
        assert!(!may("/src", "/srcs/app"));
        assert!(may("/", "/Users/me/app"));
        assert!(may(r"C:\", r"C:\src\app"));
        assert!(may_work_in(&json!({}), "/src/app"));
    }
}
