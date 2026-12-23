//! Choosing a working folder by looking through the folders of the device it
//! is on.

use crate::{api, app::App, devices::Place};
use naui::{
    Align, DialogButtons, DialogResponse, Label, Length, List, ListItem, Orientation, Sizing,
    TextColor,
};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

struct Browser {
    app: Rc<App>,
    place: Place,
    /// The folder shown.
    path: Label,
    list: List,
    note: Label,
    /// What the server said of the folder shown.
    shown: RefCell<Value>,
    /// Counts the folders asked for, so only the last shows.
    asked: Cell<u64>,
}

/// Let the user look through the folders at `place` from `start` (as the
/// server takes a workspace), and call `picked` with the path of the one
/// chosen.
pub fn choose(app: &Rc<App>, place: &Place, start: &str, picked: impl Fn(&str) + 'static) {
    if let Err(error) = open(app, place, start, picked) {
        crate::platform::log_error(&error.to_string());
    }
}

fn open(
    app: &Rc<App>,
    place: &Place,
    start: &str,
    picked: impl Fn(&str) + 'static,
) -> naui::Result<()> {
    let ui = &app.ui;
    let dialog = ui.dialog("作業フォルダを選ぶ")?;
    let width = if app.is_narrow() { 270.0 } else { 440.0 };
    let path = ui.label("読み込んでいます…")?;
    path.set_wrap(true);
    let list = ui.list()?;
    list.set_sizing(
        Sizing::new()
            .width(Length::Fixed(width))
            .height(Length::Fixed(280.0)),
    );
    let note = ui.label("")?;
    note.set_wrap(true);
    note.set_color(TextColor::Secondary);
    note.set_visible(false);
    let content = ui.stack(Orientation::Vertical)?;
    content.set_spacing(8.0);
    content.set_align(Align::Fill);
    content.set_sizing(Sizing::new().width(Length::Fixed(width)));
    content.append(&path);
    content.append(&list);
    content.append(&note);
    dialog.set_child(&content);
    dialog.set_buttons(
        DialogButtons::new()
            .primary("このフォルダを使う")
            .cancel("キャンセル"),
    );
    let browser = Rc::new(Browser {
        app: Rc::clone(app),
        place: place.clone(),
        path,
        list: list.clone(),
        note,
        shown: RefCell::new(Value::Null),
        asked: Cell::new(0),
    });
    // The dialog keeps the browser; the list, inside it, must not.
    list.on_select({
        let browser = Rc::downgrade(&browser);
        move |rows| {
            if let (Some(browser), Some(row)) = (browser.upgrade(), rows.first()) {
                browser.enter(*row);
            }
        }
    });
    browser.show(start.to_string(), !start.is_empty());
    dialog.on_response(move |response| {
        if response != DialogResponse::Primary {
            return;
        }
        if let Some(path) = browser.shown.borrow()["path"].as_str() {
            picked(path);
        }
    });
    dialog.open();
    Ok(())
}

impl Browser {
    /// Go to the folder at `row` of the list, whose first is the one above.
    fn enter(self: &Rc<Self>, row: usize) {
        let path = {
            let shown = self.shown.borrow();
            let above = shown["parent"].as_str();
            match (above, row) {
                (Some(above), 0) => Some(above.to_string()),
                _ => shown["folders"][row - usize::from(above.is_some())]["path"]
                    .as_str()
                    .map(str::to_string),
            }
        };
        if let Some(path) = path {
            self.show(path, false);
        }
    }

    /// Show the folder `path`, or with `or_default` the one the server
    /// starts in when that cannot be read, as one not created yet.
    fn show(self: &Rc<Self>, path: String, or_default: bool) {
        self.asked.set(self.asked.get() + 1);
        let asked = self.asked.get();
        let this = Rc::clone(self);
        self.app.spawn(async move {
            let mut listed = api::get(&this.place.api_about("folders", &path)).await;
            if listed.is_err() && or_default {
                listed = api::get(&this.place.api_about("folders", "")).await;
            }
            if this.asked.get() != asked {
                return;
            }
            match listed {
                Ok(folder) => this.fill(folder),
                Err(error) => {
                    // Still where it was.
                    this.list.clear_selection();
                    this.say(&error, TextColor::Danger);
                }
            }
        });
    }

    fn fill(&self, folder: Value) {
        self.path
            .set_text(&breakable(folder["path"].as_str().unwrap_or("—")));
        let above = folder["parent"]
            .is_string()
            .then(|| ListItem::new("↑ 上のフォルダ"));
        let folders = folder["folders"].as_array().into_iter().flatten();
        let items: Vec<ListItem> = above
            .into_iter()
            .chain(folders.map(|folder| {
                let name = folder["name"].as_str().unwrap_or_default();
                if folder["repository"] == true {
                    ListItem::new(format!("{name}（git）"))
                } else {
                    ListItem::new(name)
                }
            }))
            .collect();
        self.list.set_items(&items);
        // In the browser the first one starts out selected, so choosing it
        // would say nothing.
        self.list.clear_selection();
        if folder["truncated"] == true {
            self.say(
                "フォルダが多いため、一部だけを表示しています。",
                TextColor::Secondary,
            );
        } else {
            self.note.set_visible(false);
        }
        *self.shown.borrow_mut() = folder;
    }

    fn say(&self, text: &str, color: TextColor) {
        self.note.set_text(text);
        self.note.set_color(color);
        self.note.set_visible(true);
    }
}

/// `path` with places to break the line after its separators, for a narrow
/// window: the end is what tells where the user is.
fn breakable(path: &str) -> String {
    path.replace('/', "/\u{200B}").replace('\\', "\\\u{200B}")
}
