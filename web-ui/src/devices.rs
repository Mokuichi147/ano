//! Where ano works: on this device, or on another of the user's, whose
//! `ano web` this one hands requests on to. A session there is the same to
//! the page but for where its requests go, which a [`Place`] says.
//!
//! The settings page's part for the devices is here too. A change to them
//! takes effect at once: they are not in the config file.

use crate::{api, app::App};
use naui::{
    Align, Button, Label, Orientation, Padding, Sizing, Stack, TextColor, TextInput, TextStyle,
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
        }
    }

    /// It cannot be reached, so nothing is known of what runs there.
    pub fn lose(&mut self, problem: String) {
        self.problem = Some(problem);
        for session in &mut self.sessions {
            self.lost_running |= session["running"] == true;
            session["running"] = json!(false);
            session["waiting_approval"] = json!(false);
        }
    }
}

/// The settings page's list of the devices, with a form to add one.
pub fn settings(app: &Rc<App>) -> naui::Result<Stack> {
    let ui = &app.ui;
    let page = ui.stack(Orientation::Vertical)?;
    page.set_spacing(10.0);
    page.set_align(Align::Fill);
    let title = ui.label("デバイス")?;
    title.set_style(TextStyle::Subtitle);
    page.append(&title);
    page.append(&note(
        app,
        "ほかのデバイスで動く ano に接続すると、そのデバイスのフォルダで作業できます。接続先のデバイスで次のように ano web を起動し、表示された URL のホスト名を、そのデバイスのアドレスに置き換えて登録します。変更はすぐに反映されます。",
        TextColor::Secondary,
    )?);
    let command = note(
        app,
        "ano web --bind 0.0.0.0:8787 --keep-token --workspace 作業フォルダ",
        TextColor::Secondary,
    )?;
    command.set_selectable(true);
    page.append(&command);
    let rows = ui.stack(Orientation::Vertical)?;
    rows.set_spacing(10.0);
    rows.set_align(Align::Fill);
    page.append(&rows);
    let panel = Rc::new(Panel {
        app: Rc::clone(app),
        rows,
        editing: RefCell::new(None),
        busy: Cell::new(false),
    });
    panel.render();
    page.append(&Panel::form(&panel, None)?);
    Ok(page)
}

struct Panel {
    app: Rc<App>,
    rows: Stack,
    /// The id of the device whose form shows.
    editing: RefCell<Option<String>>,
    busy: Cell<bool>,
}

impl Panel {
    fn render(self: &Rc<Self>) {
        self.rows.clear();
        for index in 0..self.app.remotes().len() {
            match self.row(index) {
                Ok(row) => self.rows.append(&row),
                Err(error) => crate::platform::log_error(&error.to_string()),
            }
        }
    }

    fn row(self: &Rc<Self>, index: usize) -> naui::Result<Stack> {
        let (place, url, problem) = {
            let remotes = self.app.remotes();
            let remote = &remotes[index];
            (
                remote.place.clone(),
                remote.url.clone(),
                remote.problem.clone(),
            )
        };
        if self.editing.borrow().as_ref() == Some(&place.id) {
            return Self::form(self, Some((&place, &url)));
        }
        let ui = &self.app.ui;
        let name = ui.label(place.name())?;
        name.set_wrap(true);
        let about = ui.stack(Orientation::Vertical)?;
        about.set_align(Align::Fill);
        about.set_sizing(Sizing::fill_width());
        about.append(&name);
        about.append(&note(&self.app, &url, TextColor::Secondary)?);
        let change = ui.button("変更")?;
        change.on_click({
            let (this, id) = (Rc::clone(self), place.id.clone());
            move || {
                *this.editing.borrow_mut() = Some(id.clone());
                this.render();
            }
        });
        let remove = ui.button("削除")?;
        remove.on_click({
            let this = Rc::clone(self);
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
        self.framed(&shown)
    }

    /// The form that changes `device` (with its URL), or adds one.
    fn form(this: &Rc<Self>, device: Option<(&Place, &str)>) -> naui::Result<Stack> {
        let ui = &this.app.ui;
        let field = |label: &str, text: &str, placeholder: &str| -> naui::Result<_> {
            let input = ui.text_input(text)?;
            input.set_placeholder(placeholder);
            input.set_sizing(Sizing::fill_width());
            input.set_accessible_label(Some(label));
            let name = ui.label(label)?;
            name.set_color(TextColor::Secondary);
            name.set_sizing(Sizing::new().width(naui::Length::Fixed(210.0)));
            let row = ui.stack(Orientation::Vertical)?;
            row.set_spacing(4.0);
            row.set_align(Align::Fill);
            row.set_sizing(Sizing::fill_width());
            row.set_breakpoint(Some(naui::Breakpoint::new(520.0, Orientation::Horizontal)));
            row.append(&name);
            row.append(&input);
            Ok((row, input))
        };
        let (url_row, url) = field(
            "URL",
            device.map_or("", |(_, url)| url),
            "http://192.168.1.10:8787/?token=...",
        )?;
        let (name_row, name) = field(
            "名前",
            device.map_or("", |(place, _)| place.name()),
            "省略すると、接続先が名乗る名前",
        )?;
        let status = note(&this.app, "", TextColor::Secondary)?;
        status.set_selectable(true);
        status.set_visible(false);
        let save = ui.button(if device.is_some() {
            "変更を保存"
        } else {
            "接続して追加"
        })?;
        let buttons = ui.stack(Orientation::Horizontal)?;
        buttons.set_spacing(10.0);
        buttons.append(&save);
        if device.is_some() {
            let cancel = ui.button("キャンセル")?;
            let this = Rc::clone(this);
            cancel.on_click(move || {
                this.editing.borrow_mut().take();
                this.render();
            });
            buttons.append(&cancel);
        }
        let form = ui.stack(Orientation::Vertical)?;
        form.set_spacing(8.0);
        form.set_padding(Padding::all(10.0));
        form.set_align(Align::Fill);
        form.append(&url_row);
        form.append(&name_row);
        form.append(&buttons);
        form.append(&status);
        let known = device.map(|(place, url)| (place.id.clone(), url.to_string()));
        save.on_click({
            let (this, save) = (Rc::clone(this), save.clone());
            move || this.save(known.clone(), &url, &name, &save, &status)
        });
        this.framed(&form)
    }

    /// Register the device, or change the one `known` by its id and URL: the
    /// ano at a new URL is asked first, which takes a moment.
    fn save(
        self: &Rc<Self>,
        known: Option<(String, String)>,
        url: &TextInput,
        name: &TextInput,
        button: &Button,
        status: &Label,
    ) {
        if url.text().trim().is_empty() || self.busy.replace(true) {
            return;
        }
        button.set_enabled(false);
        status.set_text("接続しています…");
        status.set_color(TextColor::Secondary);
        status.set_visible(true);
        let (this, button, status) = (Rc::clone(self), button.clone(), status.clone());
        let (url, name) = (url.clone(), name.clone());
        self.app.clone().spawn(async move {
            let mut body = json!({"name": name.text()});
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
            this.busy.set(false);
            button.set_enabled(true);
            match saved {
                Ok(device) => {
                    if known.is_some() {
                        this.editing.borrow_mut().take();
                    } else {
                        url.set_text("");
                        name.set_text("");
                        let name = device["name"].as_str().unwrap_or_default();
                        status.set_text(&format!("{name} を追加しました"));
                    }
                    this.app.clone().refresh_devices().await;
                    this.render();
                }
                Err((error, _)) => {
                    status.set_text(&error);
                    status.set_color(TextColor::Danger);
                }
            }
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
            this.app.clone().spawn(async move {
                if let Err(error) = api::delete(&format!("/api/devices/{id}")).await {
                    this.app.tell("削除できませんでした", &error);
                }
                this.app.clone().refresh_devices().await;
                this.render();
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
