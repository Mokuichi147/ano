//! Choosing where a session works: the device, a folder on it, and a branch
//! when the folder is in a repository.

use crate::{
    api,
    app::{folder_name, App},
    chat,
    devices::{Place, Spot},
};
use naui::{
    Align, Button, DialogButtons, DialogResponse, EditableComboBox, Label, Length, List, ListRow,
    Orientation, Padding, Sheet, Sizing, Stack, TextColor, TextInput, ToolbarIcon,
};
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

/// How much of a folder's path shows: its end, which tells where it is.
const PATH_SHOWN: usize = 28;

/// Shown in place of the branches where there are none.
const NO_BRANCHES: &str = "Git 管理外のフォルダ";

/// One row of the list.
#[derive(Clone)]
struct Row {
    /// Empty for the folder the others are in.
    name: String,
    path: String,
    repository: bool,
}

struct Browser {
    app: Rc<App>,
    sheet: Sheet,
    /// Where the user started.
    start: Spot,
    places: Vec<Place>,
    place: RefCell<Place>,
    /// Goes to the folder the shown one is in.
    up: Button,
    path: Label,
    /// The row with those two, in whose place a new folder is named.
    head: Stack,
    naming: Stack,
    name: TextInput,
    create: Button,
    /// A folder is being made.
    creating: Cell<bool>,
    list: List,
    width: f64,
    rows: RefCell<Rc<Vec<Row>>>,
    /// The folder the list shows the insides of, as the server describes it.
    shown: RefCell<Value>,
    /// The folder sessions there are limited to, if any.
    root: RefCell<Option<String>>,
    note: Label,
    branch: EditableComboBox,
    branch_row: Stack,
    /// Counts the folders asked for, so only the last shows.
    asked: Cell<u64>,
    /// Counts the folders whose branches were asked for.
    looked: Cell<u64>,
}

/// Let the user choose where to work, beginning at `start`, and call
/// `picked` with that.
pub fn choose(app: &Rc<App>, start: &Spot, picked: impl Fn(Spot) + 'static) {
    if let Err(error) = open(app, start, picked) {
        crate::platform::log_error(&error.to_string());
    }
}

fn open(app: &Rc<App>, start: &Spot, picked: impl Fn(Spot) + 'static) -> naui::Result<()> {
    let ui = &app.ui;
    let sheet = ui.sheet("作業する場所")?;
    // A phone's whole width but the sheet's margins.
    let margins = if crate::platform::IOS { 40.0 } else { 60.0 };
    let width = (app.window.size().0 - margins).clamp(240.0, 440.0);

    let places = app.places();
    let device = ui.combo_box()?;
    let names: Vec<_> = places.iter().map(Place::name).collect();
    device.set_items(&names);
    let chosen = places.iter().position(|place| *place == start.place);
    device.set_selected(chosen.unwrap_or(0));
    device.set_accessible_label(Some("デバイス"));
    device.set_sizing(Sizing::fill_width());
    device.set_visible(places.len() > 1);

    let up = chat::icon_button(app, ToolbarIcon::Up, "上のフォルダ")?;
    up.set_tooltip(Some("上のフォルダへ移ります"));
    let path = ui.label("")?;
    path.set_color(TextColor::Secondary);
    path.set_sizing(Sizing::fill_width());
    let head = row(app)?;
    let add = chat::icon_button(app, ToolbarIcon::Add, "新しいフォルダ")?;
    add.set_tooltip(Some("ここに新しいフォルダを作ります"));
    head.append(&up);
    head.append(&path);
    head.append(&add);
    let name = ui.text_input("")?;
    name.set_placeholder("新しいフォルダの名前");
    name.set_accessible_label(Some("新しいフォルダの名前"));
    name.set_sizing(Sizing::fill_width());
    let create = ui.button("作成")?;
    let leave = ui.button("やめる")?;
    let naming = row(app)?;
    naming.append(&name);
    naming.append(&create);
    naming.append(&leave);
    naming.set_visible(false);

    let list = ui.list()?;
    list.set_sizing(list_sizing(width, false));
    list.set_row_height(if crate::platform::IOS { 44.0 } else { 34.0 });
    let note = ui.label("")?;
    note.set_wrap(true);
    note.set_visible(false);

    let branch = ui.editable_combo_box()?;
    branch.set_accessible_label(Some("ブランチ"));
    branch.set_tooltip(Some(
        "空欄なら今のブランチのまま作業します。ほかのブランチは、フォルダの今の状態を変えずに、専用の作業フォルダ（git worktree）に取り出します。ない名前を入れると、新しく作ります。",
    ));
    branch.set_sizing(Sizing::fill_width());
    let branch_row = row(app)?;
    branch_row.append(&ui.label("ブランチ")?);
    branch_row.append(&branch);
    branch_row.set_visible(false);

    let content = ui.stack(Orientation::Vertical)?;
    content.set_spacing(10.0);
    content.set_align(Align::Fill);
    content.set_sizing(Sizing::new().width(Length::Fixed(width)));
    content.append(&device);
    content.append(&head);
    content.append(&naming);
    // Above the list, which a phone's keyboard covers while naming a folder.
    content.append(&note);
    content.append(&list);
    content.append(&branch_row);
    sheet.set_child(&content);
    sheet.set_buttons(DialogButtons::new().primary("決定").cancel("キャンセル"));

    let browser = Rc::new(Browser {
        app: Rc::clone(app),
        sheet: sheet.clone(),
        start: start.clone(),
        places,
        place: RefCell::new(start.place.clone()),
        up: up.clone(),
        path,
        head,
        naming,
        name: name.clone(),
        create: create.clone(),
        creating: Cell::new(false),
        list: list.clone(),
        width,
        rows: RefCell::default(),
        shown: RefCell::new(Value::Null),
        root: RefCell::new(None),
        note,
        branch,
        branch_row,
        asked: Cell::new(0),
        looked: Cell::new(0),
    });
    // The sheet keeps the browser until it is answered; what is inside it
    // must not.
    let weak = Rc::downgrade(&browser);
    device.on_select({
        let weak = weak.clone();
        move |index| {
            let Some(browser) = weak.upgrade() else {
                return;
            };
            if let Some(place) = browser.places.get(index) {
                let folder = browser.app.last_folder(place);
                browser.visit(place.clone(), folder);
            }
        }
    });
    up.on_click({
        let weak = weak.clone();
        move || {
            let Some(browser) = weak.upgrade() else {
                return;
            };
            let (above, from) = {
                let shown = browser.shown.borrow();
                let text = |field: &str| shown[field].as_str().map(str::to_string);
                (text("parent"), text("path"))
            };
            if let Some(above) = above {
                browser.show(above, from);
            }
        }
    });
    add.on_click({
        let weak = weak.clone();
        move || {
            if let Some(browser) = weak.upgrade() {
                browser.name_folder(true);
            }
        }
    });
    leave.on_click({
        let weak = weak.clone();
        move || {
            if let Some(browser) = weak.upgrade() {
                browser.name_folder(false);
            }
        }
    });
    name.on_change({
        let create = create.clone();
        move |name| create.set_enabled(!name.trim().is_empty())
    });
    create.on_click({
        let weak = weak.clone();
        move || {
            if let Some(browser) = weak.upgrade() {
                browser.create_folder();
            }
        }
    });
    name.on_submit({
        let weak = weak.clone();
        move |_| {
            if let Some(browser) = weak.upgrade() {
                browser.create_folder();
            }
        }
    });
    list.on_select(move |_| {
        if let Some(browser) = weak.upgrade() {
            browser.offer_branches();
        }
    });
    browser.visit(start.place.clone(), start.folder.clone());
    let held = RefCell::new(Some(browser));
    sheet.on_response(move |response| {
        let Some(browser) = held.take() else { return };
        if response == DialogResponse::Primary {
            if let Some(spot) = browser.chosen() {
                picked(spot);
            }
        }
    });
    sheet.open();
    Ok(())
}

/// The list is lower while a folder is named on a phone, whose keyboard
/// leaves little room.
fn list_sizing(width: f64, naming: bool) -> Sizing {
    let height = if naming && crate::platform::IOS {
        132.0
    } else {
        264.0
    };
    Sizing::new()
        .width(Length::Fixed(width))
        .height(Length::Fixed(height))
}

fn row(app: &App) -> naui::Result<Stack> {
    let row = app.ui.stack(Orientation::Horizontal)?;
    row.set_spacing(10.0);
    row.set_align(Align::Center);
    row.set_sizing(Sizing::fill_width());
    Ok(row)
}

impl Browser {
    /// Look through the folders of `place`, with `folder` selected.
    fn visit(self: &Rc<Self>, place: Place, folder: String) {
        *self.place.borrow_mut() = place.clone();
        let asked = self.begin();
        self.branch_row.set_visible(false);
        self.path.set_text("読み込んでいます…");
        self.clear();
        let this = Rc::clone(self);
        self.app.spawn(async move {
            let options = match this.app.known_options(&place) {
                Some(options) => Ok(options),
                None => this.app.read_options(&place).await,
            };
            // The folder may be gone, or no longer one to work in.
            let listed = match &options {
                Ok(_) => match api::get(&place.api_about("folders", &folder)).await {
                    Err(_) if !folder.is_empty() => api::get(&place.api_about("folders", "")).await,
                    listed => listed,
                },
                Err(error) => Err(error.clone()),
            };
            if this.asked.get() != asked {
                return;
            }
            let listed = match listed {
                Ok(listed) => listed,
                Err(error) => {
                    this.path.set_text("");
                    this.say(&error, TextColor::Danger);
                    return;
                }
            };
            let options = options.unwrap_or_default();
            *this.root.borrow_mut() = options["workspace_root"].as_str().map(str::to_string);
            this.branch_row
                .set_visible(options["can_choose_branches"] == true);
            // Among those beside it, which are the likely others.
            let own = listed["path"].as_str().map(str::to_string);
            match listed["parent"].as_str() {
                Some(above) => this.show(above.to_string(), own),
                None => this.fill(listed, None),
            }
        });
    }

    /// Show the insides of the folder `path`, with the one at `select` in it
    /// selected, or itself.
    fn show(self: &Rc<Self>, path: String, select: Option<String>) {
        let asked = self.begin();
        let place = self.place.borrow().clone();
        let this = Rc::clone(self);
        self.app.spawn(async move {
            let listed = api::get(&place.api_about("folders", &path)).await;
            if this.asked.get() != asked {
                return;
            }
            match listed {
                Ok(folder) => this.fill(folder, select.as_deref()),
                // Still where it was.
                Err(error) => this.say(&error, TextColor::Danger),
            }
        });
    }

    /// Ask for the name of a folder to make in the one shown, or no longer.
    fn name_folder(&self, naming: bool) {
        // Not before it is known where.
        let known = !self.shown.borrow().is_null();
        let naming = naming && known;
        self.head.set_visible(!naming);
        self.naming.set_visible(naming);
        self.list.set_sizing(list_sizing(self.width, naming));
        // It would choose another folder than the one being named.
        self.sheet
            .set_button_enabled(DialogResponse::Primary, known && !naming);
        self.name.set_text("");
        self.create.set_enabled(false);
        self.note.set_visible(false);
        if naming {
            self.name.request_focus();
        }
    }

    /// Make the folder named in the one shown, and select it.
    fn create_folder(self: &Rc<Self>) {
        let name = self.name.text().trim().to_string();
        let within = self.shown.borrow()["path"].as_str().map(str::to_string);
        let Some(within) = within.filter(|_| !name.is_empty() && !self.creating.get()) else {
            return;
        };
        self.creating.set(true);
        self.create.set_enabled(false);
        let asked = self.begin();
        let place = self.place.borrow().clone();
        let this = Rc::clone(self);
        self.app.spawn(async move {
            let body = json!({"path": within, "name": name});
            let made = api::post(&place.api("folders"), &body).await;
            this.creating.set(false);
            if this.asked.get() != asked {
                return;
            }
            match made {
                Ok(folder) => {
                    let created = folder["created"].as_str().unwrap_or_default().to_string();
                    if rows_of(&folder).iter().any(|row| row.path == created) {
                        this.fill(folder, Some(&created));
                    } else {
                        // Among more than are listed.
                        this.show(created, None);
                    }
                }
                Err(error) => {
                    this.create.set_enabled(true);
                    this.say(&error, TextColor::Danger);
                }
            }
        });
    }

    fn begin(&self) -> u64 {
        self.asked.set(self.asked.get() + 1);
        self.asked.get()
    }

    /// There is nothing to choose, for now.
    fn clear(&self) {
        *self.rows.borrow_mut() = Rc::default();
        *self.shown.borrow_mut() = Value::Null;
        self.list.set_rows(&[]);
        self.up.set_enabled(false);
        // Nor where to make one.
        self.name_folder(false);
    }

    fn fill(self: &Rc<Self>, folder: Value, select: Option<&str>) {
        let rows = Rc::new(rows_of(&folder));
        let path = folder["path"].as_str().unwrap_or_default();
        self.path
            .set_text(&shown_path(self.root.borrow().as_deref(), path));
        self.path.set_tooltip(Some(path));
        self.up.set_enabled(folder["parent"].is_string());
        let selected = select
            .and_then(|select| rows.iter().position(|row| row.path == select))
            .unwrap_or(0);
        self.list.set_row_builder(rows.len(), {
            let (app, rows, weak) = (Rc::clone(&self.app), Rc::clone(&rows), Rc::downgrade(self));
            move |index| build_row(&app, &rows[index], &weak)
        });
        self.list.set_selected(selected);
        self.list.scroll_to_row(selected);
        let truncated = folder["truncated"] == true;
        *self.shown.borrow_mut() = folder;
        self.name_folder(false);
        if truncated {
            self.say(
                "フォルダが多いため、一部だけを表示しています。",
                TextColor::Secondary,
            );
        }
        *self.rows.borrow_mut() = rows;
        self.offer_branches();
    }

    /// The row selected; the shown folder itself when the user took the
    /// selection away.
    fn selected(&self) -> Option<Row> {
        let index = self.list.selected().unwrap_or(0);
        self.rows.borrow().get(index).cloned()
    }

    /// Offer the branches of the selected folder, once they are read.
    fn offer_branches(self: &Rc<Self>) {
        self.looked.set(self.looked.get() + 1);
        self.branch.clear();
        self.branch.set_items::<&str>(&[]);
        self.branch.set_enabled(false);
        self.branch.set_placeholder(NO_BRANCHES);
        let Some(row) = self.selected() else { return };
        if !row.repository || !self.branch_row.is_visible() {
            return;
        }
        self.branch.set_placeholder("読み込んでいます…");
        let looked = self.looked.get();
        let place = self.place.borrow().clone();
        let this = Rc::clone(self);
        self.app.spawn(async move {
            let branches = api::get(&place.api_about("branches", &row.path)).await;
            if this.looked.get() != looked {
                return;
            }
            let names = branches.as_ref().ok().and_then(branch_names);
            let (Ok(branches), Some(names)) = (&branches, names) else {
                this.branch.set_placeholder(NO_BRANCHES);
                return;
            };
            this.branch.set_items(&names);
            this.branch
                .set_placeholder(&match branches["current"].as_str() {
                    Some(current) => format!("今のブランチ（{current}）"),
                    None => "今のコミット".to_string(),
                });
            if place == this.start.place && row.path == this.start.folder {
                this.branch.set_text(&this.start.branch);
            }
            this.branch.set_enabled(true);
        });
    }

    fn chosen(&self) -> Option<Spot> {
        Some(Spot {
            place: self.place.borrow().clone(),
            folder: self.selected()?.path,
            branch: self.branch.text().trim().to_string(),
        })
    }

    fn say(&self, text: &str, color: TextColor) {
        self.note.set_text(text);
        self.note.set_color(color);
        self.note.set_visible(true);
    }
}

/// The folder the server describes, and then those in it.
fn rows_of(folder: &Value) -> Vec<Row> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    // Those inside a repository are in it too.
    let inside = folder["repository"] == true;
    let itself = Row {
        name: String::new(),
        path: text(&folder["path"]),
        repository: inside,
    };
    let folders = folder["folders"].as_array().into_iter().flatten();
    std::iter::once(itself)
        .chain(folders.map(|folder| Row {
            name: text(&folder["name"]),
            path: text(&folder["path"]),
            repository: inside || folder["repository"] == true,
        }))
        .collect()
}

/// Choosing the row chooses its folder; the button at its end goes into it.
fn build_row(app: &Rc<App>, row: &Row, browser: &Weak<Browser>) -> naui::Result<ListRow> {
    let ui = &app.ui;
    let content = ui.stack(Orientation::Horizontal)?;
    content.set_spacing(8.0);
    content.set_align(Align::Center);
    content.set_padding(Padding::symmetric(2.0, 8.0));
    content.set_sizing(Sizing::fill_width());
    if row.name.is_empty() {
        let label = ui.label("このフォルダ")?;
        label.set_sizing(Sizing::fill_width());
        content.append(&label);
        return Ok(ListRow::new(&content));
    }
    let label = ui.label(&row.name)?;
    label.set_sizing(Sizing::fill_width());
    content.append(&label);
    let into = ui.button("")?;
    into.set_icon(Some(ToolbarIcon::Forward));
    into.set_accessible_label(Some(&format!("{} の中を見る", row.name)));
    into.set_tooltip(Some("このフォルダの中を見ます"));
    into.on_click({
        let (browser, path) = (browser.clone(), row.path.clone());
        move || {
            if let Some(browser) = browser.upgrade() {
                browser.show(path.clone(), None);
            }
        }
    });
    content.append(&into);
    Ok(ListRow::new(&content))
}

/// `path` as seen from the folder the user is limited to, or its end when
/// that is long.
fn shown_path(root: Option<&str>, path: &str) -> String {
    let above = root.map_or("", |root| {
        let root = root.trim_end_matches(['/', '\\']);
        &root[..root.len() - folder_name(root).len()]
    });
    let path = path.strip_prefix(above).unwrap_or(path);
    if path.chars().count() <= PATH_SHOWN {
        return path.to_string();
    }
    let separators = path.char_indices().filter(|(_, c)| matches!(c, '/' | '\\'));
    let tail = separators
        .map(|(at, _)| &path[at..])
        .find(|tail| tail.chars().count() < PATH_SHOWN);
    match tail {
        Some(tail) => format!("…{tail}"),
        // One long name, which the label cuts off.
        None => folder_name(path).to_string(),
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
    use serde_json::json;

    #[test]
    fn a_path_shows_from_the_folder_sessions_are_limited_to() {
        assert_eq!(shown_path(Some("/Users/me/src"), "/Users/me/src"), "src");
        assert_eq!(
            shown_path(Some("/Users/me/src"), "/Users/me/src/team/app"),
            "src/team/app"
        );
        assert_eq!(shown_path(Some("/"), "/usr"), "/usr");
        assert_eq!(shown_path(Some(r"C:\src"), r"C:\src\app"), r"src\app");
        assert_eq!(shown_path(None, "/usr/local"), "/usr/local");
    }

    #[test]
    fn a_long_path_shows_its_end() {
        assert_eq!(
            shown_path(None, "/Users/somebody/projects/company/app"),
            "…/projects/company/app"
        );
        let name = "a".repeat(40);
        assert_eq!(shown_path(None, &format!("/{name}")), name);
    }

    #[test]
    fn folders_in_a_repository_have_its_branches() {
        let folder = |inside: bool| {
            json!({"path": "/src", "repository": inside, "folders": [
                {"name": "app", "path": "/src/app", "repository": true},
                {"name": "notes", "path": "/src/notes", "repository": false},
            ]})
        };
        let repository = |inside| {
            let rows = rows_of(&folder(inside));
            rows.iter().map(|row| row.repository).collect::<Vec<_>>()
        };
        assert_eq!(repository(false), [false, true, false]);
        assert_eq!(repository(true), [true, true, true]);
    }
}
