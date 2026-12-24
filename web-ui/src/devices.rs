//! Where ano works: on this device, or on another of the user's, whose
//! `ano web` this one hands requests on to. A session there is the same to
//! the page but for where its requests go, which a [`Place`] says.
//!
//! The settings page's part for the devices is here too. A change to them
//! takes effect at once: they are not in the config file.

use crate::{api, app::App};
use naui::{
    Align, Button, ButtonRole, Label, Orientation, Padding, Sizing, Stack, TextColor, TextInput,
    TextStyle, ToolbarIcon,
};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

/// This device, or one of the others.
#[derive(Debug, Clone, Default)]
pub struct Place {
    /// Empty for this device.
    id: String,
    name: String,
}

/// The same device, whatever it is called now.
impl PartialEq for Place {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Place {
    pub fn here() -> Self {
        Self::default()
    }

    /// The device as `/api/devices` describes it.
    fn of_device(device: &Value) -> Self {
        let text = |field: &str| device[field].as_str().unwrap_or_default().to_string();
        Self {
            id: text("id"),
            name: text("name"),
        }
    }

    /// Where `session` is, as [`Place::mark`] left it.
    pub fn of(session: &Value) -> Self {
        Self::of_device(&session["device"])
    }

    pub fn is_here(&self) -> bool {
        self.id.is_empty()
    }

    pub fn name(&self) -> &str {
        if self.is_here() {
            "このデバイス"
        } else {
            &self.name
        }
    }

    /// The path of `path` (such as `sessions`) in the API of the ano there.
    pub fn api(&self, path: &str) -> String {
        if self.is_here() {
            format!("/api/{path}")
        } else {
            format!("/api/devices/{}/api/{path}", self.id)
        }
    }

    /// [`Place::api`] about the folder `folder` there.
    pub fn api_about(&self, path: &str, folder: &str) -> String {
        let folder = utf8_percent_encode(folder, NON_ALPHANUMERIC);
        self.api(&format!("{path}?path={folder}"))
    }

    /// Note in `session`, as the ano there describes it, where it is.
    pub fn mark(&self, mut session: Value) -> Value {
        if !self.is_here() && session.is_object() {
            session["device"] = json!({"id": self.id, "name": self.name});
        }
        session
    }
}

/// Where a session works.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Spot {
    pub place: Place,
    /// Its full path; empty for the folder the ano there started in, until it
    /// has said which that is.
    pub folder: String,
    /// Empty for the one checked out.
    pub branch: String,
}

/// The API path of `session`, which also tells it apart from all others.
pub fn session_path(session: &Value) -> String {
    let id = session["id"].as_str().unwrap_or_default();
    Place::of(session).api(&format!("sessions/{id}"))
}

/// Another device, and what was last heard from it.
pub struct Remote {
    pub place: Place,
    pub url: String,
    /// Its sessions, most recently used first.
    pub sessions: Vec<Value>,
    /// Why it could not be reached the last time.
    pub problem: Option<String>,
    /// A session ran there when it was lost, so it is asked again.
    pub lost_running: bool,
    /// Its sessions are being listed.
    pub listing: bool,
    /// Its settings are to be the same as here.
    pub share: bool,
    pub sharing: Sharing,
    /// To be asked again, as something changed here while it was, or the
    /// user said whose settings count (`prefer` of [`share`]).
    pub share_again: Option<Prefer>,
    /// Its characters are those of this device, as far as is known.
    pub same_characters: bool,
}

/// Whose settings count where two devices differ, when the user said so:
/// `here` or `there`.
pub type Prefer = Option<&'static str>;

/// How it stands with the settings a device has in common with this one.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Sharing {
    /// Not looked at since the device was last out of reach.
    #[default]
    Unknown,
    /// Being brought to agree.
    Asking,
    /// The same, but for the variables with keys and tokens not set there,
    /// for what is not sent there for the key in its URL, and for what that
    /// device has its own of.
    Done {
        unset: Vec<String>,
        keys_in_urls: Vec<String>,
        own_there: Vec<String>,
    },
    /// Different in these, and the user has yet to say which count.
    Differ(Vec<String>),
    Failed(String),
    /// Kept apart.
    Off,
}

impl Sharing {
    /// `answer` as `/api/devices/{id}/share` gives it, for the device `name`.
    fn of(answer: &Result<Value, String>, name: &str) -> Self {
        let answer = match answer {
            Ok(answer) => answer,
            Err(error) => return Self::Failed(error.clone()),
        };
        let names = |field: &str| {
            let names = answer[field].as_array().into_iter().flatten();
            names
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        };
        match answer["status"].as_str() {
            Some("shared") => Self::Done {
                unset: names("unset_there"),
                keys_in_urls: names("keys_in_urls"),
                own_there: names("own_there"),
            },
            Some("differ") => Self::Differ(names("differ")),
            Some("off") => Self::Off,
            _ => Self::Failed(format!(
                "設定を共通にするには、{name} の ano を更新してください"
            )),
        }
    }
}

/// The first of `names`, and how many more there are.
fn some_of(names: &[String]) -> String {
    const SHOWN: usize = 5;
    let mut text = names[..names.len().min(SHOWN)].join("、");
    if names.len() > SHOWN {
        text.push_str(&format!(" ほか {} 件", names.len() - SHOWN));
    }
    text
}

impl Remote {
    /// The device as `/api/devices` describes it, not heard from yet.
    pub fn new(device: &Value) -> Self {
        Self {
            place: Place::of_device(device),
            url: device["url"].as_str().unwrap_or_default().to_string(),
            sessions: Vec::new(),
            problem: None,
            lost_running: false,
            listing: false,
            share: device["share"] != false,
            sharing: Sharing::Unknown,
            share_again: None,
            same_characters: false,
        }
    }

    /// It cannot be reached, so nothing is known of what runs there.
    pub fn lose(&mut self, problem: String) {
        self.problem = Some(problem);
        self.sharing = Sharing::Unknown;
        for session in &mut self.sessions {
            self.lost_running |= session["running"] == true;
            session["running"] = json!(false);
            session["waiting_approval"] = json!(false);
        }
    }
}

/// What to run on a device to be added.
const COMMAND: &str = "ano web --bind 0.0.0.0:8787 --workspace 作業フォルダ";

/// The settings page's list of the devices, which more are added to.
pub fn settings(app: &Rc<App>) -> naui::Result<Stack> {
    let ui = &app.ui;
    let page = ui.stack(Orientation::Vertical)?;
    page.set_spacing(10.0);
    page.set_align(Align::Fill);
    let title = ui.label("デバイス")?;
    title.set_style(TextStyle::Subtitle);
    page.append(&title);
    let rows = ui.stack(Orientation::Vertical)?;
    rows.set_spacing(10.0);
    rows.set_align(Align::Fill);
    page.append(&rows);
    let panel = Rc::new(Panel {
        app: Rc::clone(app),
        rows,
        editing: RefCell::new(Editing::None),
        draft: RefCell::new(String::new()),
        buttons: RefCell::new(Vec::new()),
        busy: Cell::new(false),
    });
    panel.render();
    app.follow_sharing({
        let panel = Rc::downgrade(&panel);
        move || {
            // A form keeps what is typed in it; the rows come after it.
            if let Some(panel) = panel.upgrade() {
                if *panel.editing.borrow() == Editing::None && !panel.busy.get() {
                    panel.render();
                }
            }
        }
    });
    // The rows go with the page, and the panel with them.
    Ok(page)
}

/// Whose form shows.
#[derive(PartialEq)]
enum Editing {
    None,
    /// Of a device to add.
    New,
    /// Of the one with this id.
    Known(String),
}

struct Panel {
    app: Rc<App>,
    /// The devices, and what adds one.
    rows: Stack,
    editing: RefCell<Editing>,
    /// The URL typed for a device to add, kept when the rows are made again.
    draft: RefCell<String>,
    /// Every button shown.
    buttons: RefCell<Vec<Button>>,
    /// A device is being saved or removed. No button works meanwhile.
    busy: Cell<bool>,
}

impl Panel {
    fn render(self: &Rc<Self>) {
        self.rows.clear();
        self.buttons.borrow_mut().clear();
        let count = self.app.remotes().len();
        let rows = (0..count).map(|index| self.row(index));
        for row in rows.chain([self.adding()]) {
            match row {
                Ok(row) => self.rows.append(&row),
                Err(error) => crate::platform::log_error(&error.to_string()),
            }
        }
    }

    fn edit(self: &Rc<Self>, editing: Editing) {
        *self.editing.borrow_mut() = editing;
        self.render();
    }

    fn button(&self, text: &str) -> naui::Result<Button> {
        let button = self.app.ui.button(text)?;
        self.buttons.borrow_mut().push(button.clone());
        Ok(button)
    }

    fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        for button in &*self.buttons.borrow() {
            button.set_enabled(!busy);
        }
    }

    /// The button that adds a device, or the form it opened.
    fn adding(self: &Rc<Self>) -> naui::Result<Stack> {
        if *self.editing.borrow() == Editing::New {
            return self.form(None);
        }
        let add = self.button("デバイスを追加")?;
        add.set_icon(Some(ToolbarIcon::Add));
        let this = Rc::clone(self);
        add.on_click(move || this.edit(Editing::New));
        let row = self.app.ui.stack(Orientation::Horizontal)?;
        row.append(&add);
        Ok(row)
    }

    fn row(self: &Rc<Self>, index: usize) -> naui::Result<Stack> {
        let (place, url, problem, sharing) = {
            let remotes = self.app.remotes();
            let remote = &remotes[index];
            (
                remote.place.clone(),
                remote.url.clone(),
                remote.problem.clone(),
                remote.sharing.clone(),
            )
        };
        if matches!(&*self.editing.borrow(), Editing::Known(id) if *id == place.id) {
            return self.form(Some((&place, &url)));
        }
        let ui = &self.app.ui;
        let name = ui.label(place.name())?;
        name.set_wrap(true);
        let about = ui.stack(Orientation::Vertical)?;
        about.set_align(Align::Fill);
        about.set_sizing(Sizing::fill_width());
        about.append(&name);
        about.append(&note(&self.app, &url, TextColor::Secondary)?);
        let change = self.button("変更")?;
        change.on_click({
            let (this, id) = (Rc::clone(self), place.id.clone());
            move || this.edit(Editing::Known(id.clone()))
        });
        let remove = self.button("削除")?;
        remove.set_role(ButtonRole::Destructive);
        remove.on_click({
            let (this, place) = (Rc::clone(self), place.clone());
            move || this.confirm_remove(&place)
        });
        // Kept whole beside a long URL.
        for button in [&change, &remove] {
            button.set_sizing(Sizing::new().width(naui::Length::Fixed(64.0)));
        }
        let row = ui.stack(Orientation::Horizontal)?;
        row.set_spacing(10.0);
        row.set_align(Align::Center);
        row.append(&about);
        row.append(&change);
        row.append(&remove);
        let shown = ui.stack(Orientation::Vertical)?;
        shown.set_spacing(4.0);
        shown.set_padding(Padding::all(10.0));
        shown.set_align(Align::Fill);
        shown.append(&row);
        if let Some(problem) = problem {
            shown.append(&note(&self.app, &problem, TextColor::Danger)?);
        }
        match &sharing {
            Sharing::Failed(error) => {
                shown.append(&note(&self.app, error, TextColor::Danger)?);
            }
            Sharing::Done {
                unset,
                keys_in_urls,
                own_there,
            } => {
                if !unset.is_empty() {
                    let text = format!("{} に無いキー: {}", place.name(), some_of(unset));
                    shown.append(&note(&self.app, &text, TextColor::Warning)?);
                }
                if !keys_in_urls.is_empty() {
                    let text = format!("URL にキーがあるので送りません: {}", some_of(keys_in_urls));
                    shown.append(&note(&self.app, &text, TextColor::Secondary)?);
                }
                if !own_there.is_empty() {
                    let text = format!(
                        "{} だけの設定なので変えません: {}",
                        place.name(),
                        some_of(own_there)
                    );
                    shown.append(&note(&self.app, &text, TextColor::Secondary)?);
                }
            }
            Sharing::Differ(names) => {
                let text = format!("設定が違います: {}", some_of(names));
                let text = note(&self.app, &text, TextColor::Warning)?;
                text.set_sizing(Sizing::fill_width());
                let choose = self.button("選ぶ")?;
                choose.set_sizing(Sizing::new().width(naui::Length::Fixed(64.0)));
                let (app, names) = (Rc::clone(&self.app), names.clone());
                choose.on_click(move || ask_which(&app, &place, &names));
                let row = ui.stack(Orientation::Horizontal)?;
                row.set_spacing(10.0);
                row.set_align(Align::Center);
                row.append(&text);
                row.append(&choose);
                shown.append(&row);
            }
            _ => {}
        }
        self.framed(&shown)
    }

    /// The form that changes `device` (with its URL), or adds one.
    fn form(self: &Rc<Self>, device: Option<(&Place, &str)>) -> naui::Result<Stack> {
        let ui = &self.app.ui;
        let row = |label: &str| -> naui::Result<Stack> {
            let name = ui.label(label)?;
            name.set_color(TextColor::Secondary);
            name.set_sizing(Sizing::new().width(naui::Length::Fixed(210.0)));
            let row = ui.stack(Orientation::Vertical)?;
            row.set_spacing(4.0);
            row.set_align(Align::Fill);
            row.set_sizing(Sizing::fill_width());
            row.set_breakpoint(Some(naui::Breakpoint::new(520.0, Orientation::Horizontal)));
            row.append(&name);
            Ok(row)
        };
        let field = |label: &str, text: &str| -> naui::Result<_> {
            let input = ui.text_input(text)?;
            input.set_sizing(Sizing::fill_width());
            input.set_accessible_label(Some(label));
            let row = row(label)?;
            row.append(&input);
            Ok((row, input))
        };
        let form = ui.stack(Orientation::Vertical)?;
        form.set_spacing(8.0);
        form.set_padding(Padding::all(10.0));
        form.set_align(Align::Fill);
        let name = match device {
            Some((place, _)) => {
                let (row, name) = field("名前", place.name())?;
                form.append(&row);
                Some(name)
            }
            // It goes by what it calls itself until it is given another.
            None => {
                let command = ui.label(COMMAND)?;
                command.set_wrap(true);
                command.set_selectable(true);
                command.set_sizing(Sizing::fill_width());
                let row = row("追加するデバイスで実行")?;
                row.append(&command);
                form.append(&row);
                None
            }
        };
        let (url_row, url) = field(
            if device.is_some() {
                "URL"
            } else {
                "表示された URL"
            },
            &device.map_or_else(|| self.draft.borrow().clone(), |(_, url)| url.to_string()),
        )?;
        if device.is_none() {
            let this = Rc::clone(self);
            url.on_change(move |text| *this.draft.borrow_mut() = text.to_string());
        }
        url.set_placeholder("http://192.168.1.10:8787/?token=...");
        form.append(&url_row);
        // A new one shares them, which the form of a known one can change.
        let share = match device {
            Some((place, _)) => {
                let remotes = self.app.remotes();
                let known = remotes.iter().find(|remote| remote.place == *place);
                let share = ui.checkbox("設定を共通にする")?;
                share.set_checked(known.is_none_or(|known| known.share));
                form.append(&share);
                Some(share)
            }
            None => None,
        };
        let status = note(&self.app, "", TextColor::Secondary)?;
        status.set_selectable(true);
        status.set_visible(false);
        let save = self.button(if device.is_some() {
            "変更を保存"
        } else {
            "接続して追加"
        })?;
        save.set_role(ButtonRole::Primary);
        let buttons = ui.stack(Orientation::Horizontal)?;
        buttons.set_spacing(10.0);
        buttons.append(&save);
        let cancel = self.button("キャンセル")?;
        cancel.on_click({
            let this = Rc::clone(self);
            move || {
                this.draft.borrow_mut().clear();
                this.edit(Editing::None);
            }
        });
        buttons.append(&cancel);
        form.append(&buttons);
        form.append(&status);
        let known = device.map(|(place, url)| (place.id.clone(), url.to_string()));
        save.on_click({
            let this = Rc::clone(self);
            move || {
                let share = share.as_ref().map(naui::Checkbox::is_checked);
                this.save(known.clone(), &url, name.as_ref(), share, &status)
            }
        });
        self.framed(&form)
    }

    /// Register the device, or change the one `known` by its id and URL: the
    /// ano at a new URL is asked first, which takes a moment.
    fn save(
        self: &Rc<Self>,
        known: Option<(String, String)>,
        url: &TextInput,
        name: Option<&TextInput>,
        share: Option<bool>,
        status: &Label,
    ) {
        if url.text().trim().is_empty() || self.busy.get() {
            return;
        }
        self.set_busy(true);
        status.set_text("接続しています…");
        status.set_color(TextColor::Secondary);
        status.set_visible(true);
        let (this, status) = (Rc::clone(self), status.clone());
        let url = url.clone();
        let name = name.map(TextInput::text).unwrap_or_default();
        self.app.clone().spawn(async move {
            let mut body = json!({"name": name});
            if let Some(share) = share {
                body["share"] = json!(share);
            }
            // One that is off can be called something else, too.
            if known
                .as_ref()
                .is_none_or(|(_, known)| url.text().trim() != known)
            {
                body["url"] = json!(url.text());
            }
            let saved = match &known {
                Some((id, _)) => api::put_detailed(&format!("/api/devices/{id}"), &body).await,
                None => api::post_detailed("/api/devices", &body).await,
            };
            match saved {
                Ok(_) => {
                    this.app.clone().refresh_devices().await;
                    this.draft.borrow_mut().clear();
                    this.edit(Editing::None);
                }
                Err((error, _)) => {
                    status.set_text(&error);
                    status.set_color(TextColor::Danger);
                }
            }
            this.set_busy(false);
        });
    }

    fn confirm_remove(self: &Rc<Self>, place: &Place) {
        let title = format!("{} の登録を削除しますか？", place.name());
        let Ok(dialog) = self.app.ui.dialog(&title) else {
            return;
        };
        dialog.set_message(
            "このデバイスからは操作できなくなります。接続先のセッションとファイルは、そのまま残ります。",
        );
        dialog.set_buttons(
            naui::DialogButtons::new()
                .primary("削除")
                .cancel("キャンセル"),
        );
        let (this, id) = (Rc::clone(self), place.id.clone());
        dialog.on_response(move |response| {
            if response != naui::DialogResponse::Primary {
                return;
            }
            let (this, id) = (Rc::clone(&this), id.clone());
            this.set_busy(true);
            this.app.clone().spawn(async move {
                if let Err(error) = api::delete(&format!("/api/devices/{id}")).await {
                    this.app.tell("削除できませんでした", &error);
                }
                this.app.clone().refresh_devices().await;
                this.render();
                this.set_busy(false);
            });
        });
        dialog.open();
    }

    fn framed(&self, content: &Stack) -> naui::Result<Stack> {
        let frame = self.app.ui.group("")?;
        frame.set_padding(Padding::all(4.0));
        frame.set_child(content);
        let outer = self.app.ui.stack(Orientation::Vertical)?;
        outer.set_align(Align::Fill);
        outer.append(&frame);
        Ok(outer)
    }
}

/// Ask whose settings count where those of `place` differ in `names`.
fn ask_which(app: &Rc<App>, place: &Place, names: &[String]) {
    let name = place.name();
    let Ok(dialog) = app.ui.dialog(&format!("{name} と設定が違います")) else {
        return;
    };
    dialog.set_message(&some_of(names));
    dialog.set_buttons(
        naui::DialogButtons::new()
            .primary("このデバイスに合わせる")
            .secondary(format!("{name} に合わせる"))
            .cancel("あとで"),
    );
    let (app, place) = (Rc::clone(app), place.clone());
    dialog.on_response(move |response| {
        let prefer = match response {
            naui::DialogResponse::Primary => "here",
            naui::DialogResponse::Secondary => "there",
            _ => return,
        };
        let (app, place) = (Rc::clone(&app), place.clone());
        app.clone()
            .spawn(async move { share(&app, &place, Some(prefer)).await });
    });
    dialog.open();
}

/// Have the device `place` and this one agree on their settings. `prefer`
/// says which count where they differ and never agreed; without it, the user
/// is asked, once.
pub async fn share(app: &Rc<App>, place: &Place, prefer: Prefer) {
    let mut prefer = prefer;
    while app.begin_sharing(place, prefer) {
        match share_once(app, place, prefer).await {
            Some(again) => prefer = again,
            None => break,
        }
    }
}

/// With what it is to be done again, if it is.
async fn share_once(app: &Rc<App>, place: &Place, prefer: Prefer) -> Option<Prefer> {
    let path = format!("/api/devices/{}/share", place.id);
    let body = prefer.map_or_else(|| json!({}), |prefer| json!({"prefer": prefer}));
    let answer = api::post_detailed(&path, &body).await;
    let (answer, body) = match answer {
        Ok(answer) => (Ok(answer.clone()), answer),
        // Even then, this device's file may have changed.
        Err((error, body)) => (Err(error), body),
    };
    let sharing = Sharing::of(&answer, place.name());
    let again = app.end_sharing(place, sharing.clone());
    if let Sharing::Differ(names) = &sharing {
        if again.is_none() && app.asks_first_time(place) {
            ask_which(app, place, names);
        }
    }
    let answer = body;
    if answer["changed_here"] == true {
        app.offer_restart();
    }
    // The characters may be others now.
    if answer["status"] == "shared" {
        app.refresh_home().await;
    }
    if answer["restarts_there"] == true {
        let (app, place) = (Rc::clone(app), place.clone());
        app.clone()
            .spawn(async move { app.await_restart(&place).await });
    }
    again
}

fn note(app: &App, text: &str, color: TextColor) -> naui::Result<Label> {
    let label = app.ui.label(text)?;
    label.set_style(TextStyle::Caption);
    label.set_color(color);
    label.set_wrap(true);
    Ok(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_device_answers_about_its_settings_is_told() {
        let of = |answer: Value| Sharing::of(&Ok(answer), "Mac");
        assert_eq!(
            of(
                json!({"status": "shared", "unset_there": ["KEY"], "keys_in_urls": ["MCP サーバー「web」"]})
            ),
            Sharing::Done {
                unset: vec!["KEY".into()],
                keys_in_urls: vec!["MCP サーバー「web」".into()],
                own_there: vec![],
            }
        );
        assert_eq!(
            of(json!({"status": "differ", "differ": ["接続先「lan」"]})),
            Sharing::Differ(vec!["接続先「lan」".into()])
        );
        assert_eq!(of(json!({"status": "off"})), Sharing::Off);
        let Sharing::Failed(text) = of(json!({"status": "old"})) else {
            panic!("an old ano cannot");
        };
        assert!(text.contains("Mac の ano を更新"), "{text}");
        let names: Vec<String> = (1..=7).map(|n| n.to_string()).collect();
        assert_eq!(some_of(&names[..2]), "1、2");
        assert_eq!(some_of(&names), "1、2、3、4、5 ほか 2 件");
    }

    #[test]
    fn a_lost_device_with_a_running_session_is_remembered() {
        let mut remote = Remote::new(&json!({"id": "d1", "name": "Mac"}));
        remote.lose("off".into());
        assert!(!remote.lost_running);
        remote.sessions = vec![json!({"id": "s", "running": true})];
        remote.lose("off".into());
        remote.lose("still off".into());
        assert!(remote.lost_running && remote.sessions[0]["running"] == false);
    }

    #[test]
    fn a_session_is_asked_about_where_it_runs() {
        let here = Place::here();
        let there = Place::of_device(&json!({"id": "d1", "name": "Mac"}));
        let session = json!({"id": "s1"});
        assert_eq!(
            session_path(&here.mark(session.clone())),
            "/api/sessions/s1"
        );
        let marked = there.mark(session);
        assert_eq!(session_path(&marked), "/api/devices/d1/api/sessions/s1");
        assert!(Place::of(&marked) == there && there != here);
        assert_eq!(Place::of(&marked).name(), "Mac");
        assert_eq!(
            there.api_about("branches", "/a b/&c"),
            "/api/devices/d1/api/branches?path=%2Fa%20b%2F%26c"
        );
    }
}
