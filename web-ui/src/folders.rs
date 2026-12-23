//! Choosing where a session works: the device, a folder on it, and a branch
//! when the folder is in a repository.

use crate::{
    api,
    app::{folder_name, App},
    chat::icon_button,
    devices::{Place, Spot},
};
use naui::{
    Align, Button, DialogButtons, DialogResponse, EditableComboBox, Label, Length, Orientation,
    Sheet, Sizing, Stack, TextColor, TextInput, ToolbarIcon, Tree, TreeItem,
};
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

/// What the row of the branch takes, with the space above it.
const BRANCH_ROW: f64 = 40.0;

/// A folder in the tree.
#[derive(Clone, Default, Debug, PartialEq)]
struct Node {
    name: String,
    path: String,
    /// It is in a repository.
    repository: bool,
    expanded: bool,
    /// The folders in it, once they are read.
    children: Option<Vec<Node>>,
    /// There are more in it than were listed.
    truncated: bool,
}

/// The paths of a folder in the tree and those it is in, from the topmost.
/// Its own does not tell it from others: what a link leads to can be in the
/// tree twice.
type Trail = Vec<String>;

struct Browser {
    app: Rc<App>,
    sheet: Sheet,
    /// Where the user started.
    start: Spot,
    places: Vec<Place>,
    place: RefCell<Place>,
    tree: Tree,
    /// The size of the tree.
    size: (f64, f64),
    /// What the tree shows: the topmost folder, once it is read.
    nodes: RefCell<Vec<Node>>,
    /// The folder selected.
    selected: RefCell<Trail>,
    note: Label,
    /// The device and the button to make a folder, in whose place that is
    /// named.
    head: Stack,
    add: Button,
    naming: Stack,
    name: TextInput,
    create: Button,
    /// A folder is being made.
    creating: Cell<bool>,
    branch: EditableComboBox,
    /// Shown for a folder in a repository.
    branch_row: Stack,
    /// The device can work on another branch than the current one.
    branches: Cell<bool>,
    /// Counts the devices looked through, so only the last shows.
    visited: Cell<u64>,
    /// Counts what the user did about the folder selected or to be named.
    moved: Cell<u64>,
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
    let window = app.window.size();
    let width = (window.0 - margins).clamp(240.0, 440.0);
    // What the rest of the sheet leaves.
    let height = (window.1 - 440.0).clamp(200.0, 340.0);

    let places = app.places();
    let device = ui.combo_box()?;
    let names: Vec<_> = places.iter().map(Place::name).collect();
    device.set_items(&names);
    let chosen = places.iter().position(|place| *place == start.place);
    device.set_selected(chosen.unwrap_or(0));
    device.set_accessible_label(Some("デバイス"));
    device.set_sizing(Sizing::fill_width());
    let add = icon_button(app, ToolbarIcon::NewFolder, "新しいフォルダ")?;
    add.set_tooltip(Some("選んだフォルダの中に、新しいフォルダを作ります"));
    let head = row(app)?;
    if places.len() > 1 {
        head.append(&device);
    } else {
        let only = ui.label(start.place.name())?;
        only.set_sizing(Sizing::fill_width());
        head.append(&only);
    }
    head.append(&add);

    let tree = ui.tree()?;
    tree.set_accessible_label(Some("フォルダ"));
    let note = ui.label("")?;
    note.set_wrap(true);
    note.set_visible(false);

    let name = ui.text_input("")?;
    name.set_accessible_label(Some("新しいフォルダの名前"));
    name.set_sizing(Sizing::fill_width());
    let create = ui.button("作成")?;
    let leave = ui.button("やめる")?;
    let naming = row(app)?;
    naming.append(&name);
    naming.append(&create);
    naming.append(&leave);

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
    content.append(&head);
    content.append(&naming);
    content.append(&tree);
    content.append(&note);
    content.append(&branch_row);
    sheet.set_child(&content);
    sheet.set_buttons(DialogButtons::new().primary("決定").cancel("キャンセル"));

    let browser = Rc::new(Browser {
        app: Rc::clone(app),
        sheet: sheet.clone(),
        start: start.clone(),
        places,
        place: RefCell::new(start.place.clone()),
        tree: tree.clone(),
        size: (width, height),
        nodes: RefCell::default(),
        selected: RefCell::default(),
        note,
        head,
        add: add.clone(),
        naming,
        name: name.clone(),
        create: create.clone(),
        creating: Cell::new(false),
        branch,
        branch_row,
        branches: Cell::new(false),
        visited: Cell::new(0),
        moved: Cell::new(0),
        looked: Cell::new(0),
    });
    // The sheet keeps the browser until it is answered; what is inside it
    // must not.
    let weak = Rc::downgrade(&browser);
    let with = move |act: fn(&Rc<Browser>)| {
        let weak = weak.clone();
        move || {
            if let Some(browser) = weak.upgrade() {
                act(&browser);
            }
        }
    };
    add.on_click(with(|browser| browser.name_folder(true)));
    leave.on_click(with(|browser| browser.name_folder(false)));
    create.on_click(with(Browser::create_folder));
    name.on_submit({
        let submit = with(Browser::create_folder);
        move |_| submit()
    });
    name.on_change(move |name| create.set_enabled(!name.trim().is_empty()));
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
    tree.on_expand({
        let weak = weak.clone();
        move |at, expanded| {
            if let Some(browser) = weak.upgrade() {
                browser.expanded(at, expanded);
            }
        }
    });
    tree.on_select(move |at| {
        if let Some(browser) = weak.upgrade() {
            browser.select(at);
        }
    });
    browser.visit(start.place.clone(), start.folder.clone());
    let held = RefCell::new(Some(browser));
    sheet.on_response(move |response| {
        let Some(browser) = held.take() else { return };
        if response == DialogResponse::Primary {
            picked(browser.chosen());
        }
    });
    sheet.open();
    Ok(())
}

fn row(app: &App) -> naui::Result<Stack> {
    let row = app.ui.stack(Orientation::Horizontal)?;
    row.set_spacing(10.0);
    row.set_align(Align::Center);
    row.set_sizing(Sizing::fill_width());
    Ok(row)
}

impl Browser {
    /// Show the folders of `place`, with `folder` selected.
    fn visit(self: &Rc<Self>, place: Place, folder: String) {
        *self.place.borrow_mut() = place.clone();
        self.visited.set(self.visited.get() + 1);
        let visited = self.visited.get();
        self.nodes.borrow_mut().clear();
        self.selected.borrow_mut().clear();
        self.draw();
        self.name_folder(false);
        self.show_branch(false);
        self.say("読み込んでいます…", TextColor::Secondary);
        let this = Rc::clone(self);
        self.app.spawn(async move {
            let options = match this.app.known_options(&place) {
                Some(options) => Ok(options),
                None => this.app.read_options(&place).await,
            };
            let read = match &options {
                Ok(_) => read_down_to(&place, &folder).await,
                Err(error) => Err(error.clone()),
            };
            if this.visited.get() != visited {
                return;
            }
            let (top, selected) = match read {
                Ok(read) => read,
                Err(error) => return this.say(&error, TextColor::Danger),
            };
            let branches = options.is_ok_and(|options| options["can_choose_branches"] == true);
            this.branches.set(branches);
            *this.nodes.borrow_mut() = vec![top];
            *this.selected.borrow_mut() = selected;
            this.name_folder(false);
            this.draw();
            this.show_selected();
            this.offer_branches();
        });
    }

    /// Show the folders as they are known now.
    fn draw(&self) {
        let items: Vec<_> = self.nodes.borrow().iter().map(Node::item).collect();
        self.tree.set_items(&items);
        if let Some(at) = self.selected_at() {
            self.tree.set_selected(&at);
        }
    }

    fn selected_at(&self) -> Option<Vec<usize>> {
        find(&self.nodes.borrow(), &self.selected.borrow())
    }

    fn show_selected(&self) {
        if let Some(at) = self.selected_at() {
            self.tree.scroll_to_item(&at);
        }
    }

    /// Scroll to the folder at `trail` with what is in it, as drawing the tree
    /// anew leaves the selected one in sight instead.
    fn show_opened(&self, trail: &[String]) {
        let Some(at) = find(&self.nodes.borrow(), trail) else {
            return;
        };
        let inside = node_at(&mut self.nodes.borrow_mut(), &at)
            .filter(|node| node.expanded)
            .map_or(0, |node| node.item().children.len());
        if let Some(last) = inside.checked_sub(1) {
            self.tree.scroll_to_item(&[&at[..], &[last]].concat());
        }
        // Rather this, when there is no room for both.
        self.tree.scroll_to_item(&at);
    }

    /// The user selected the item `at`.
    fn select(self: &Rc<Self>, at: &[usize]) {
        let Some(trail) = trail_to(&self.nodes.borrow(), at) else {
            // Some folder always is.
            if let Some(at) = self.selected_at() {
                self.tree.set_selected(&at);
            }
            return;
        };
        *self.selected.borrow_mut() = trail;
        self.moved.set(self.moved.get() + 1);
        self.say_where();
        self.offer_branches();
    }

    /// The user opened or closed the item `at`.
    fn expanded(self: &Rc<Self>, at: &[usize], expanded: bool) {
        let unread = {
            let mut nodes = self.nodes.borrow_mut();
            let Some(node) = node_at(&mut nodes, at) else {
                return;
            };
            node.expanded = expanded;
            expanded && node.children.is_none()
        };
        let within = |selected: Vec<usize>| selected.len() > at.len() && selected.starts_with(at);
        if !expanded && self.selected_at().is_some_and(within) {
            // What is selected is to be seen.
            self.tree.select(at);
        }
        let trail = trail_to(&self.nodes.borrow(), at);
        if let Some(trail) = trail.filter(|_| unread) {
            self.read(trail);
        }
    }

    /// Read the folders in the one at `trail`, which was opened.
    fn read(self: &Rc<Self>, trail: Trail) {
        self.note.set_visible(false);
        let visited = self.visited.get();
        let place = self.place.borrow().clone();
        let this = Rc::clone(self);
        self.app.spawn(async move {
            let listed = api::get(&place.api_about("folders", folder_of(&trail))).await;
            if this.visited.get() != visited {
                return;
            }
            this.change(&trail, |node| match &listed {
                Ok(folder) => node.fill(folder),
                Err(_) => node.expanded = false,
            });
            this.show_opened(&trail);
            if let Err(error) = &listed {
                this.say(error, TextColor::Danger);
            }
        });
    }

    /// Change the folder at `trail`, and show it so.
    fn change(&self, trail: &[String], change: impl FnOnce(&mut Node)) {
        {
            let mut nodes = self.nodes.borrow_mut();
            let at = find(&nodes, trail);
            let Some(node) = at.and_then(|at| node_at(&mut nodes, &at)) else {
                return;
            };
            change(node);
        }
        self.draw();
    }

    /// Ask for the name of a folder to make in the one selected, or no longer.
    fn name_folder(&self, naming: bool) {
        self.moved.set(self.moved.get() + 1);
        // Not before it is known where.
        let known = !self.selected.borrow().is_empty();
        let naming = naming && known;
        self.add.set_enabled(known);
        self.head.set_visible(!naming);
        self.naming.set_visible(naming);
        self.fit_tree();
        // It would choose another folder than the one being named.
        self.sheet
            .set_button_enabled(DialogResponse::Primary, known && !naming);
        self.name.set_text("");
        self.create.set_enabled(false);
        self.note.set_visible(false);
        if naming {
            self.say_where();
            self.show_selected();
            self.name.request_focus();
        }
    }

    /// Give the tree the room there is.
    fn fit_tree(&self) {
        let (width, height) = self.size;
        let height = if self.naming.is_visible() && crate::platform::IOS {
            // A phone's keyboard leaves little.
            132.0
        } else if self.branch_row.is_visible() {
            // So the folders stay where they are when that comes and goes.
            height - BRANCH_ROW
        } else {
            height
        };
        self.tree.set_sizing(
            Sizing::new()
                .width(Length::Fixed(width))
                .height(Length::Fixed(height)),
        );
    }

    fn show_branch(&self, shown: bool) {
        self.branch_row.set_visible(shown);
        self.fit_tree();
    }

    /// Say where the folder being named is to be.
    fn say_where(&self) {
        let selected = self.selected.borrow();
        self.name.set_placeholder(&format!(
            "{} の中に作る名前",
            folder_name(folder_of(&selected))
        ));
    }

    /// Make the folder named in the one selected, and select it.
    fn create_folder(self: &Rc<Self>) {
        let name = self.name.text().trim().to_string();
        if name.is_empty() || self.creating.replace(true) {
            return;
        }
        self.create.set_enabled(false);
        let within = self.selected.borrow().clone();
        let visited = self.visited.get();
        let moved = self.moved.get();
        let place = self.place.borrow().clone();
        let this = Rc::clone(self);
        self.app.spawn(async move {
            let body = json!({"path": folder_of(&within), "name": name});
            let made = api::post(&place.api("folders"), &body).await;
            this.creating.set(false);
            if this.visited.get() != visited {
                return;
            }
            let named = !this.name.text().trim().is_empty();
            this.create.set_enabled(named);
            let folder = match made {
                Ok(folder) => folder,
                Err(error) => return this.say(&error, TextColor::Danger),
            };
            // Unless the user has gone on to something else.
            let stayed = this.moved.get() == moved;
            let created = folder["created"].as_str().map(str::to_string);
            if let Some(created) = created.clone().filter(|_| stayed) {
                this.selected.borrow_mut().push(created);
            }
            this.change(&within, |node| {
                node.fill(&folder);
                node.expanded = true;
                let Some(created) = created else { return };
                // It may be among more than are listed.
                if !node.children.iter().flatten().any(|it| it.path == created) {
                    node.hold(Node {
                        name: folder_name(&created).to_string(),
                        path: created,
                        repository: node.repository,
                        ..Node::default()
                    });
                }
            });
            if stayed {
                this.name_folder(false);
                this.show_selected();
                this.offer_branches();
            }
        });
    }

    /// Offer the branches of the selected folder, if it is in a repository.
    fn offer_branches(self: &Rc<Self>) {
        self.looked.set(self.looked.get() + 1);
        self.branch.clear();
        self.branch.set_items::<&str>(&[]);
        self.branch.set_enabled(false);
        let folder = folder_of(&self.selected.borrow()).to_string();
        let repository = self.selected_at().is_some_and(|at| {
            node_at(&mut self.nodes.borrow_mut(), &at).is_some_and(|node| node.repository)
        });
        let offered = repository && self.branches.get();
        self.show_branch(offered);
        if !offered {
            return;
        }
        self.branch.set_placeholder("読み込んでいます…");
        let looked = self.looked.get();
        let place = self.place.borrow().clone();
        let this = Rc::clone(self);
        self.app.spawn(async move {
            let branches = api::get(&place.api_about("branches", &folder)).await;
            if this.looked.get() != looked {
                return;
            }
            let names = branches.as_ref().ok().and_then(branch_names);
            let (Ok(branches), Some(names)) = (&branches, names) else {
                return this.show_branch(false);
            };
            this.branch.set_items(&names);
            this.branch
                .set_placeholder(&match branches["current"].as_str() {
                    Some(current) => format!("今のブランチ（{current}）"),
                    None => "今のコミット".to_string(),
                });
            if place == this.start.place && folder == this.start.folder {
                this.branch.set_text(&this.start.branch);
            }
            this.branch.set_enabled(true);
        });
    }

    fn chosen(&self) -> Spot {
        Spot {
            place: self.place.borrow().clone(),
            folder: folder_of(&self.selected.borrow()).to_string(),
            branch: self.branch.text().trim().to_string(),
        }
    }

    fn say(&self, text: &str, color: TextColor) {
        self.note.set_text(text);
        self.note.set_color(color);
        self.note.set_visible(true);
    }
}

/// The topmost folder of `place`, opened down to `folder`, and where that
/// is; or the folder the ano there started in when it is gone.
async fn read_down_to(place: &Place, folder: &str) -> Result<(Node, Trail), String> {
    let read = |folder: String| async move { api::get(&place.api_about("folders", &folder)).await };
    // It may also be no longer one to work in.
    let mut listed = match read(folder.to_string()).await {
        Err(_) if !folder.is_empty() => read(String::new()).await?,
        listed => listed?,
    };
    let mut top = Node::of(&listed);
    let mut trail = vec![top.path.clone()];
    while let Some(parent) = listed["parent"].as_str() {
        // What is above may not be readable.
        let Ok(above) = read(parent.to_string()).await else {
            break;
        };
        let below = std::mem::replace(&mut top, Node::of(&above));
        top.hold(below);
        top.expanded = true;
        trail.insert(0, top.path.clone());
        listed = above;
    }
    top.expanded = true;
    Ok((top, trail))
}

impl Node {
    /// The folder the server describes, with those in it.
    fn of(folder: &Value) -> Self {
        let path = folder["path"].as_str().unwrap_or_default();
        let mut node = Self {
            name: folder_name(path).to_string(),
            path: path.to_string(),
            ..Self::default()
        };
        node.fill(folder);
        node
    }

    /// Take the folders in it from the server's description, and keep what is
    /// known of them, and those known that are not listed.
    fn fill(&mut self, folder: &Value) {
        let mut known = self.children.take().unwrap_or_default();
        self.repository = folder["repository"] == true;
        self.truncated = folder["truncated"] == true;
        let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
        let folders = folder["folders"].as_array().into_iter().flatten();
        let children = folders.map(|folder| {
            let path = text(&folder["path"]);
            let mut node = match known.iter().position(|node| node.path == path) {
                Some(at) => known.remove(at),
                None => Self::default(),
            };
            node.name = text(&folder["name"]);
            node.path = path;
            // Those inside a repository are in it too.
            node.repository = self.repository || folder["repository"] == true;
            node
        });
        let mut children: Vec<_> = children.collect();
        children.append(&mut known);
        self.children = Some(children);
    }

    /// Have `child` in it, which may not have been listed.
    fn hold(&mut self, child: Node) {
        let children = self.children.get_or_insert_default();
        match children.iter_mut().find(|node| node.path == child.path) {
            Some(node) => *node = child,
            None => children.push(child),
        }
    }

    fn item(&self) -> TreeItem {
        let remark = |text: &str| TreeItem::new(text).enabled(false);
        let children = self.children.as_deref();
        let mut items: Vec<_> = children
            .unwrap_or_default()
            .iter()
            .map(Self::item)
            .collect();
        // After the folders, whose places in the tree are theirs here.
        match children {
            None => items.push(remark("読み込んでいます…")),
            Some([]) => items.push(remark("フォルダはありません")),
            Some(_) if self.truncated => items.push(remark("ほかは多いため省略しています")),
            Some(_) => {}
        }
        TreeItem::new(&self.name)
            .expanded(self.expanded)
            .children(items)
    }
}

/// The path of the folder at `trail`.
fn folder_of(trail: &[String]) -> &str {
    trail.last().map_or("", String::as_str)
}

/// Where in the tree the folder at `trail` is.
fn find(mut nodes: &[Node], trail: &[String]) -> Option<Vec<usize>> {
    let mut at = Vec::new();
    for path in trail {
        let index = nodes.iter().position(|node| node.path == *path)?;
        nodes = nodes[index].children.as_deref().unwrap_or_default();
        at.push(index);
    }
    (!at.is_empty()).then_some(at)
}

/// The other way around.
fn trail_to(mut nodes: &[Node], at: &[usize]) -> Option<Trail> {
    let mut trail = Trail::new();
    for &index in at {
        let node = nodes.get(index)?;
        nodes = node.children.as_deref().unwrap_or_default();
        trail.push(node.path.clone());
    }
    (!trail.is_empty()).then_some(trail)
}

fn node_at<'a>(nodes: &'a mut [Node], at: &[usize]) -> Option<&'a mut Node> {
    let (&first, rest) = at.split_first()?;
    let node = nodes.get_mut(first)?;
    if rest.is_empty() {
        return Some(node);
    }
    node_at(node.children.as_deref_mut()?, rest)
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

    fn src(repository: bool) -> Value {
        json!({"path": "/src", "repository": repository, "folders": [
            {"name": "app", "path": "/src/app", "repository": true},
            {"name": "notes", "path": "/src/notes", "repository": false},
        ]})
    }

    #[test]
    fn folders_in_a_repository_have_its_branches() {
        let repository = |inside| {
            let node = Node::of(&src(inside));
            let children = node.children.unwrap();
            (
                node.repository,
                children[0].repository,
                children[1].repository,
            )
        };
        assert_eq!(repository(false), (false, true, false));
        assert_eq!(repository(true), (true, true, true));
    }

    #[test]
    fn what_is_known_of_folders_stays_when_they_are_read_again() {
        let mut top = Node::of(&src(false));
        let inner =
            json!({"path": "/src/notes", "folders": [{"name": "a", "path": "/src/notes/a"}]});
        let mut notes = Node::of(&inner);
        notes.expanded = true;
        top.hold(notes.clone());
        assert_eq!(top.children.as_ref().unwrap().len(), 2);
        // One that is not listed, such as a hidden one.
        top.hold(Node::of(&json!({"path": "/src/.old"})));

        top.fill(&src(false));
        let mut nodes = [top];
        let trail = |paths: &[&str]| paths.iter().map(|path| path.to_string()).collect::<Trail>();
        let old = trail(&["/src", "/src/.old"]);
        assert_eq!(find(&nodes, &old), Some(vec![0, 2]));
        let a = trail(&["/src", "/src/notes", "/src/notes/a"]);
        assert_eq!(find(&nodes, &a), Some(vec![0, 1, 0]));
        assert_eq!(trail_to(&nodes, &[0, 1, 0]), Some(a));
        assert_eq!(trail_to(&nodes, &[0, 1, 1]), None);
        assert_eq!(trail_to(&nodes, &[]), None);
        assert_eq!(find(&nodes, &[]), None);
        assert_eq!(node_at(&mut nodes, &[0, 1]), Some(&mut notes));
        assert_eq!(node_at(&mut nodes, &[]), None);
        assert_eq!(node_at(&mut nodes, &[0, 1, 0, 0]), None);
    }

    #[test]
    fn a_folder_linked_to_is_told_from_the_link() {
        // The server says where a link leads, not its own path.
        let real = json!({"path": "/a/real", "folders": [{"name": "x", "path": "/a/real/x"}]});
        let mut top = Node::of(&json!({"path": "/a", "folders": [
            {"name": "link", "path": "/a/link"},
            {"name": "real", "path": "/a/real"},
        ]}));
        for node in top.children.iter_mut().flatten() {
            node.fill(&real);
        }
        let nodes = [top];
        for at in [[0, 0, 0], [0, 1, 0]] {
            let trail = trail_to(&nodes, &at).unwrap();
            assert_eq!(folder_of(&trail), "/a/real/x");
            assert_eq!(find(&nodes, &trail), Some(at.to_vec()));
        }
    }

    #[test]
    fn a_folder_can_be_opened_until_it_is_known_to_be_empty() {
        let labels = |node: &Node| {
            let item = node.item();
            let children = item.children.into_iter();
            children
                .map(|item| (item.label, item.enabled))
                .collect::<Vec<_>>()
        };
        let mut top = Node::of(&src(false));
        assert_eq!(labels(&top)[1], ("notes".to_string(), true));
        let app = &top.children.as_ref().unwrap()[0];
        assert_eq!(labels(app), [("読み込んでいます…".to_string(), false)]);
        top.truncated = true;
        assert_eq!(labels(&top).len(), 3);
        let empty = Node::of(&json!({"path": "/src", "folders": []}));
        assert_eq!(
            labels(&empty),
            [("フォルダはありません".to_string(), false)]
        );
    }
}
