//! The page: a sidebar with the sessions and what ano keeps (the feed,
//! objectives, routines, spaces, what it remembers), and beside it a header
//! with the session's state and controls above either the form that starts a
//! session, a page, or the session itself.

use crate::{
    api,
    chat::{self, Chat},
    home, settings, setup,
};
use naui::{
    Align, Button, DialogButtons, DialogResponse, Label, Length, Orientation, Padding, ProgressBar,
    Scroll, Sizing, Stack, Tasks, TextColor, Ui, Widget, Window,
};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    future::Future,
    rc::Rc,
};

pub struct App {
    pub ui: Ui,
    pub window: Window,
    tasks: Tasks,
    /// The session's folder, model, and state, with its line below; hidden
    /// without a session.
    header: Stack,
    header_divider: naui::Separator,
    summary: Label,
    status: Label,
    /// Moves while a turn runs.
    busy: ProgressBar,
    stop: Button,
    /// Deletes the session shown, in the browser, where a phone cannot open
    /// the sidebar's menu.
    delete: Button,
    /// Starting a session, the sessions, and what ano keeps.
    pub sidebar: naui::Sidebar,
    /// What goes over the page: the settings.
    pages: naui::PageStack,
    /// What the settings page holds, while it is shown.
    settings: RefCell<Option<Stack>>,
    /// What the sidebar's items do, in their order.
    entries: RefCell<Vec<Entry>>,
    /// The sessions, most recently used first.
    sessions: RefCell<Vec<Value>>,
    /// The sessions are to be listed again soon; see `watch_sessions`.
    watching: Cell<bool>,
    /// What `/api/home` returned last.
    home: RefCell<Value>,
    /// The id of the character whose voice replies are read in: that of
    /// the session shown, or the one chosen for the next.
    speaking_as: RefCell<String>,
    /// The character the settings page is to show, asked for from the
    /// sidebar.
    editing_character: RefCell<Option<String>>,
    /// The key of the sidebar's item the content shows, if any.
    shown: RefCell<Option<String>>,
    /// Settings, and in the app reading replies aloud.
    _toolbar: naui::Toolbar,
    /// Holds the form or the session.
    content: Stack,
    /// Shows what the Swift side reports as a problem.
    #[cfg(target_os = "ios")]
    _problems: crate::host::Subscription,
    /// Shows on the toolbar whether replies are read aloud.
    #[cfg(target_os = "ios")]
    _reading: crate::host::Subscription,
    /// What the server offers for new sessions, once read.
    options: RefCell<Option<Rc<Value>>>,
    /// The working folder and preset chosen last, for the next session.
    last: RefCell<Option<Choice>>,
    chat: RefCell<Option<Rc<Chat>>>,
    /// Whether the session shown runs a turn, to list the sessions again
    /// when it ends.
    running: Cell<bool>,
    /// Counts the views shown in `content`, so a view whose contents arrive
    /// after a later one was asked for is dropped.
    view: Cell<u64>,
}

/// The working folder (as the field takes it) and preset of a session.
#[derive(Debug, Clone)]
pub struct Choice {
    pub workspace: String,
    pub preset: String,
    /// The character's id; `main` for the first.
    pub character: String,
}

#[cfg(target_arch = "wasm32")]
pub fn build(ui: &Ui) -> naui::Result<()> {
    // The stylesheet lets the window fill the page.
    let window = ui.window("ano", 1600.0, 600.0)?;
    build_in(ui, &window)?;
    window.show();
    Ok(())
}

/// What a sidebar item does.
pub type Action = Rc<dyn Fn(&Rc<App>)>;

/// An item of the sidebar and what it does: chosen, and from its menu.
pub struct Entry {
    /// Tells it apart across refills, to keep it marked.
    pub key: String,
    pub item: naui::SidebarItem,
    pub open: Action,
    /// One for each entry of the item's menu.
    pub menu: Vec<Action>,
}

impl Entry {
    pub fn new(key: String, label: &str, open: impl Fn(&Rc<App>) + 'static) -> Self {
        Self {
            key,
            item: naui::SidebarItem::new(label),
            open: Rc::new(open),
            menu: Vec::new(),
        }
    }

    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.item = self.item.detail(detail);
        self
    }

    pub fn icon(mut self, icon: naui::ToolbarIcon) -> Self {
        self.item = self.item.icon(icon);
        self
    }

    /// Add `label` to the item's menu, doing `f`.
    pub fn action(mut self, label: &str, f: impl Fn(&Rc<App>) + 'static) -> Self {
        let mut menu = std::mem::take(&mut self.item.menu);
        menu.push(naui::PopupItem::new(label));
        self.item = self.item.menu(menu);
        self.menu.push(Rc::new(f));
        self
    }
}

/// The key of starting a session.
const NEW_SESSION: &str = "new";

fn session_key(id: &str) -> String {
    format!("session:{id}")
}

/// What the toolbar's items do, in their order: settings at the end.
/// Home and the sessions are in the sidebar.
#[derive(Clone, Copy)]
enum ToolbarAction {
    /// Reading replies aloud, in the app.
    #[cfg(target_os = "ios")]
    Speaker,
    Settings,
}

const TOOLBAR: &[ToolbarAction] = &[
    #[cfg(target_os = "ios")]
    ToolbarAction::Speaker,
    ToolbarAction::Settings,
];

#[cfg(target_os = "ios")]
use crate::device::SpeakerState;
/// Without the speaker, nothing to show.
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Copy, Default)]
struct SpeakerState;

/// The toolbar's items; the speaker shows whether replies are read aloud,
/// and stops one being read.
fn toolbar_items(
    #[cfg_attr(not(target_os = "ios"), allow(unused))] speaker: SpeakerState,
) -> Vec<naui::ToolbarItem> {
    TOOLBAR
        .iter()
        .map(|action| match action {
            #[cfg(target_os = "ios")]
            ToolbarAction::Speaker => crate::device::speaker_item(speaker),
            ToolbarAction::Settings => naui::ToolbarItem::new(
                naui::ToolbarIcon::Settings,
                "設定：設定ファイルの内容を変更します",
            ),
        })
        .collect()
}

/// The widest the pages other than the conversation get.
pub const PAGE_WIDTH: f64 = 760.0;

/// Between two looks at the sessions while one runs out of sight.
const SESSIONS_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// Put `child` in the vertical `parent` as wide as it, up to `max_width`.
///
/// naui's AppKit backend holds a child that fills and has a maximum to its
/// parent's width as firmly as it holds the parent to its own, so the parent
/// may shrink to the maximum. On macOS the child goes in a row of its own,
/// along which it takes the room without holding anything.
pub fn append_capped(
    #[cfg_attr(not(target_os = "macos"), allow(unused))] ui: &Ui,
    parent: &Stack,
    child: &dyn Widget,
    max_width: f64,
) -> naui::Result<()> {
    child.set_sizing(Sizing::fill_width().max_width(max_width));
    #[cfg(target_os = "macos")]
    {
        let row = ui.stack(Orientation::Horizontal)?;
        row.set_align(Align::Center);
        row.set_sizing(Sizing::fill_width());
        row.append(child);
        parent.append(&row);
    }
    #[cfg(not(target_os = "macos"))]
    parent.append(child);
    Ok(())
}

/// [`append_capped`], with `child` in the middle of `parent`. On macOS it
/// goes in a column that gives way to it, inside one as wide as `parent`.
pub fn append_capped_centered(
    #[cfg_attr(not(target_os = "macos"), allow(unused))] ui: &Ui,
    parent: &Stack,
    child: &dyn Widget,
    max_width: f64,
) -> naui::Result<()> {
    child.set_sizing(Sizing::fill_width().max_width(max_width));
    #[cfg(target_os = "macos")]
    {
        let column = ui.stack(Orientation::Vertical)?;
        column.set_align(Align::Center);
        column.append(child);
        let full = ui.stack(Orientation::Vertical)?;
        full.set_align(Align::Fill);
        full.set_sizing(Sizing::fill_width());
        full.append(&column);
        parent.append(&full);
    }
    #[cfg(not(target_os = "macos"))]
    parent.append(child);
    Ok(())
}

/// Move the toolbar's items to the end of the window's title bar on macOS,
/// where naui puts them at the start of the content. After the sidebar is on
/// the window, which has the toolbar's items put in again.
#[cfg(target_os = "macos")]
fn toolbar_at_end(toolbar: &naui::Toolbar) {
    let native = toolbar.backend().native_toolbar();
    let first = native.items().len().saturating_sub(TOOLBAR.len());
    native.insertItemWithItemIdentifier_atIndex(
        // SAFETY: a constant of AppKit's.
        unsafe { objc2_app_kit::NSToolbarFlexibleSpaceItemIdentifier },
        first as isize,
    );
}

/// Build the page in `window`, in place of what it showed.
pub fn build_in(ui: &Ui, window: &Window) -> naui::Result<()> {
    let root = ui.stack(Orientation::Vertical)?;
    root.set_sizing(Sizing::fill());
    root.set_align(Align::Fill);

    let header = ui.stack(Orientation::Horizontal)?;
    header.set_spacing(12.0);
    header.set_padding(Padding::symmetric(8.0, 16.0));
    header.set_align(Align::Center);
    let summary = ui.label("")?;
    summary.set_color(TextColor::Secondary);
    summary.set_sizing(Sizing::fill_width());
    let status = ui.label("")?;
    status.set_color(TextColor::Secondary);
    let busy = ui.progress_bar()?;
    busy.set_indeterminate(true);
    busy.set_sizing(Sizing::new().width(Length::Fixed(64.0)));
    busy.set_accessible_label(Some("実行中"));
    let stop = ui.button("停止")?;
    stop.set_tooltip(Some(
        "実行中のターンを止めます（入力欄で Esc でも止まります）",
    ));
    let delete = ui.button("削除")?;
    delete.set_tooltip(Some("このセッションと保存した会話を削除します"));
    header.append(&summary);
    header.append(&status);
    header.append(&busy);
    header.append(&stop);
    header.append(&delete);
    let toolbar = ui.toolbar()?;
    #[cfg(target_os = "ios")]
    let speaker = crate::device::speaker_state();
    #[cfg(not(target_os = "ios"))]
    let speaker = SpeakerState;
    toolbar.set_items(&toolbar_items(speaker));
    window.set_toolbar(&toolbar);
    let sidebar = ui.sidebar()?;
    window.set_sidebar(&sidebar);
    #[cfg(target_os = "macos")]
    toolbar_at_end(&toolbar);

    let content = ui.stack(Orientation::Vertical)?;
    content.set_sizing(Sizing::fill());
    content.set_align(Align::Fill);
    let header_divider = ui.separator(Orientation::Horizontal)?;
    root.append(&header);
    root.append(&header_divider);
    root.append(&content);
    // Settings go over the session, and back to it.
    let pages = ui.page_stack()?;
    pages.set_root(&root);
    window.set_child(&pages);

    let app = Rc::new(App {
        ui: ui.clone(),
        window: window.clone(),
        tasks: ui.tasks(),
        header,
        header_divider,
        summary,
        status,
        busy,
        stop: stop.clone(),
        delete: delete.clone(),
        sidebar: sidebar.clone(),
        entries: RefCell::new(Vec::new()),
        sessions: RefCell::new(Vec::new()),
        watching: Cell::new(false),
        home: RefCell::new(Value::Null),
        speaking_as: RefCell::new(String::new()),
        editing_character: RefCell::new(None),
        shown: RefCell::new(None),
        _toolbar: toolbar.clone(),
        content,
        pages: pages.clone(),
        settings: RefCell::new(None),
        #[cfg(target_os = "ios")]
        _problems: crate::device::show_problems(ui),
        #[cfg(target_os = "ios")]
        _reading: crate::device::on_speaker_change({
            let toolbar = toolbar.clone();
            move |speaker| toolbar.set_items(&toolbar_items(speaker))
        }),
        options: RefCell::new(None),
        last: RefCell::new(None),
        chat: RefCell::new(None),
        running: Cell::new(false),
        view: Cell::new(0),
    });
    app.fill_sidebar();
    app.show_header(None);
    // The callbacks keep the app alive for the page's lifetime.
    stop.on_click({
        let app = Rc::clone(&app);
        move || {
            if let Some(chat) = app.chat() {
                chat.cancel();
            }
        }
    });
    delete.on_click({
        let app = Rc::clone(&app);
        move || {
            if let Some(chat) = app.chat() {
                app.confirm_delete(chat.id(), app.running.get());
            }
        }
    });
    pages.on_back({
        let app = Rc::downgrade(&app);
        move || {
            if let Some(app) = app.upgrade() {
                app.settings.borrow_mut().take();
            }
        }
    });
    // Look the action up first: it may fill the sidebar again.
    sidebar.on_select({
        let app = Rc::clone(&app);
        move |index| {
            // What is chosen shows instead of the settings.
            app.close_settings();
            let open = app
                .entries
                .borrow()
                .get(index)
                .map(|entry| entry.open.clone());
            if let Some(open) = open {
                open(&app);
            }
        }
    });
    sidebar.on_menu_select({
        let app = Rc::clone(&app);
        move |index, path| {
            let action = app.entries.borrow().get(index).and_then(|entry| {
                path.first()
                    .and_then(|first| entry.menu.get(*first))
                    .cloned()
            });
            if let Some(action) = action {
                action(&app);
            }
        }
    });
    toolbar.on_activate({
        let app = Rc::clone(&app);
        move |index| {
            let shown = Rc::clone(&app);
            match TOOLBAR.get(index) {
                #[cfg(target_os = "ios")]
                Some(ToolbarAction::Speaker) => crate::device::toggle_reading(&app.ui),
                Some(ToolbarAction::Settings) => {
                    app.spawn(async move { shown.show_settings().await })
                }
                None => {}
            }
        }
    });
    let started = Rc::clone(&app);
    app.spawn(async move { started.start().await });
    Ok(())
}

impl App {
    pub fn spawn(&self, future: impl Future<Output = ()> + 'static) {
        self.tasks.spawn(future);
    }

    pub fn chat(&self) -> Option<Rc<Chat>> {
        self.chat.borrow().clone()
    }

    /// Let go of the conversation shown, and of its layout for the
    /// window's width.
    fn close_chat(self: &Rc<Self>) {
        self.watch_left();
        if self.chat.borrow_mut().take().is_some() {
            self.window.on_resize(|_| {});
        }
    }

    /// The session shown is about to be left: while its turn runs, only the
    /// sidebar tells how it goes from now on.
    fn watch_left(self: &Rc<Self>) {
        if self.chat().is_some_and(|chat| chat.is_running()) {
            self.watch_sessions();
        }
    }

    /// Show `page` as the content: see [`App::page_scroll`].
    pub fn put_page(&self, page: &dyn Widget, max_width: f64) {
        match self.page_scroll(page, max_width) {
            Ok(scroll) => self.content.append(&scroll),
            Err(_) => self.content.append(page),
        }
    }

    /// `page` scrolling as a whole, no wider than `max_width` and in the
    /// middle of a wider window.
    pub fn page_scroll(&self, page: &dyn Widget, max_width: f64) -> naui::Result<Scroll> {
        let column = self.ui.stack(Orientation::Vertical)?;
        column.set_sizing(Sizing::fill_width());
        column.set_align(Align::Center);
        append_capped_centered(&self.ui, &column, page, max_width)?;
        let scroll = self.ui.scroll()?;
        scroll.set_policy(naui::ScrollPolicy::Never, naui::ScrollPolicy::Auto);
        scroll.set_sizing(Sizing::fill());
        scroll.set_child(&column);
        Ok(scroll)
    }

    /// Start: in the iOS app, with the connection when there is no config
    /// file yet; in an app whose ano could not start, with why; otherwise
    /// with the session used last.
    async fn start(self: Rc<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let settings = api::get("/api/settings").await;
            match settings {
                #[cfg(target_os = "ios")]
                Ok(settings) if settings["exists"] == false => {
                    // The sidebar is the same as later, though nothing in
                    // it is open.
                    Rc::clone(&self).refresh_sidebar().await;
                    crate::device::show_first_run(&self).await;
                    return;
                }
                Ok(_) => {}
                Err(error) => {
                    crate::failure::show_failure(&self, &error);
                    return;
                }
            }
        }
        self.resume().await;
    }

    /// Start a view of the app's own, in place of what the content shows.
    /// The settings over the content go, or they would hide it.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn begin_view(self: &Rc<Self>) -> u64 {
        let view = self.next_view();
        self.close_settings();
        self.close_chat();
        self.show(None);
        self.show_header(None);
        self.content.clear();
        view
    }

    /// The number of the view shown now: see [`App::is_view`].
    #[cfg(target_os = "ios")]
    pub fn view_number(&self) -> u64 {
        self.view.get()
    }

    #[cfg(target_os = "ios")]
    pub fn is_view(&self, view: u64) -> bool {
        self.view.get() == view
    }

    /// Open the session used last (the one this page had open, when it is
    /// still there), or the form when there is none.
    pub async fn resume(self: Rc<Self>) {
        let current = self.chat().map(|chat| chat.id().to_string());
        let (sessions, home) = (api::get("/api/sessions").await, api::get("/api/home").await);
        if let Ok(home) = home {
            self.set_home(home);
        }
        match sessions {
            Ok(Value::Array(sessions)) if !sessions.is_empty() => {
                let open = current
                    .and_then(|id| sessions.iter().find(|session| session["id"] == id.as_str()))
                    .unwrap_or(&sessions[0])
                    .clone();
                *self.sessions.borrow_mut() = sessions;
                self.fill_sidebar();
                self.open_session(&open);
                self.watch_running();
            }
            Ok(_) => {
                self.sessions.borrow_mut().clear();
                self.fill_sidebar();
                self.show_setup(None);
            }
            Err(error) => self.show_setup(Some(Message::error(error))),
        }
    }

    /// Fill the sidebar again, as the server has the sessions and the rest
    /// now.
    pub async fn refresh_sidebar(self: Rc<Self>) {
        let (sessions, home) = (api::get("/api/sessions").await, api::get("/api/home").await);
        if let Ok(Value::Array(sessions)) = sessions {
            *self.sessions.borrow_mut() = sessions;
        }
        if let Ok(home) = home {
            self.set_home(home);
        }
        self.fill_sidebar();
        self.watch_running();
    }

    /// List the sessions again now and then while one that is not shown runs,
    /// so that the sidebar tells when it ends or waits for the user. The one
    /// shown says so itself.
    pub fn watch_sessions(self: &Rc<Self>) {
        if self.watching.replace(true) {
            return;
        }
        let app = Rc::clone(self);
        self.tasks.after(SESSIONS_INTERVAL, move || {
            app.clone().spawn(async move {
                let listed = api::get("/api/sessions").await;
                app.watching.set(false);
                let Ok(Value::Array(sessions)) = listed else {
                    // Out of reach for a moment, or asleep: look again.
                    app.watch_sessions();
                    return;
                };
                // Built again only for what it shows, not to disturb it.
                let changed = {
                    let before = app.sessions.borrow();
                    before.len() != sessions.len()
                        || before
                            .iter()
                            .zip(&sessions)
                            .any(|(before, now)| shown_of(before) != shown_of(now))
                };
                *app.sessions.borrow_mut() = sessions;
                if changed {
                    app.fill_sidebar();
                }
                app.watch_running();
            });
        });
    }

    /// `watch_sessions` while a session that is not shown runs.
    fn watch_running(self: &Rc<Self>) {
        let shown = self.chat().map(|chat| chat.id().to_string());
        let running = self.sessions.borrow().iter().any(|session| {
            session["running"] == true && session["id"].as_str() != shown.as_deref()
        });
        if running {
            self.watch_sessions();
        }
    }

    /// Put what ano keeps, the characters, and starting a session above
    /// the sessions (most recently used first) in the sidebar, and mark
    /// what the content shows.
    fn fill_sidebar(&self) {
        // The fixed items first, then the sessions, which can be many.
        let fixed = home::entries(&self.home.borrow());
        let characters = crate::character::entries(&self.home.borrow());
        // Which character each session is with, once there are several.
        let names = {
            let home = self.home.borrow();
            let several = crate::character::characters(&home).len() > 1;
            move |session: &Value| {
                several
                    .then(|| {
                        crate::character::name_of(
                            &home,
                            session["character"].as_str().unwrap_or_default(),
                        )
                    })
                    .flatten()
            }
        };
        let start = Entry::new(NEW_SESSION.to_string(), "新しいセッション", |app| {
            app.show_setup(None)
        })
        .icon(naui::ToolbarIcon::Add);
        let sessions = std::iter::once(start)
            .chain(
                self.sessions
                    .borrow()
                    .iter()
                    .map(|session| session_entry(session, names(session))),
            )
            .collect::<Vec<_>>();
        let mut groups: Vec<(Option<&str>, Vec<Entry>)> = vec![
            (None, fixed),
            (Some("キャラクター"), characters),
            (Some("セッション"), sessions),
        ];
        // No heading over nothing.
        groups.retain(|(_, entries)| !entries.is_empty());
        let sections = groups
            .iter()
            .map(|(title, entries)| {
                let items = entries.iter().map(|entry| entry.item.clone());
                match title {
                    Some(title) => naui::SidebarSection::new(*title, items),
                    None => naui::SidebarSection::untitled(items),
                }
            })
            .collect::<Vec<_>>();
        *self.entries.borrow_mut() = groups
            .into_iter()
            .flat_map(|(_, entries)| entries)
            .collect();
        self.sidebar.set_sections(&sections);
        self.mark_sidebar();
    }

    /// The key of the sidebar's item the content shows.
    pub fn shown_key(&self) -> Option<String> {
        self.shown.borrow().clone()
    }

    /// Keep what `/api/home` returned, and read replies aloud in the voice
    /// of the character of what is shown, which may have changed.
    fn set_home(&self, home: Value) {
        *self.home.borrow_mut() = home;
        let character = self.speaking_as.borrow().clone();
        self.speak_as(&character);
    }

    /// What `/api/home` returned last.
    pub fn home_value(&self) -> Value {
        self.home.borrow().clone()
    }

    /// Note which sidebar item the content shows, and mark it.
    pub fn show(&self, key: Option<String>) {
        *self.shown.borrow_mut() = key;
        self.mark_sidebar();
    }

    /// Select what the content shows in the sidebar, by its key: the
    /// sessions' order changes as they are used.
    fn mark_sidebar(&self) {
        let shown = self.shown.borrow();
        let index = shown.as_ref().and_then(|key| {
            self.entries
                .borrow()
                .iter()
                .position(|entry| &entry.key == key)
        });
        match index {
            Some(index) => self.sidebar.set_selected(index),
            None => self.sidebar.clear_selection(),
        }
    }

    /// Show `page`, from the sidebar's item `key`, as the content.
    pub fn show_page(self: &Rc<Self>, key: String, page: naui::Result<Stack>) {
        self.next_view();
        self.close_chat();
        self.show(Some(key));
        self.show_header(None);
        self.content.clear();
        match page {
            Ok(page) => self.put_page(&page, PAGE_WIDTH),
            Err(error) => crate::platform::log_error(&error.to_string()),
        }
    }

    /// The settings of the config file, to change and put into effect.
    pub async fn show_settings(self: Rc<Self>) {
        let settings = api::get("/api/settings").await;
        // Over the session, which stays as it is under it; shown again, the page
        // is built again in place.
        let shown = self.settings.borrow().clone();
        let holder = match shown {
            Some(holder) => holder,
            None => {
                let holder = match self.ui.stack(Orientation::Vertical) {
                    Ok(holder) => holder,
                    Err(error) => return crate::platform::log_error(&error.to_string()),
                };
                holder.set_sizing(Sizing::fill());
                holder.set_align(Align::Fill);
                if let Err(error) = self.pages.push("設定", &holder) {
                    return crate::platform::log_error(&error.to_string());
                }
                *self.settings.borrow_mut() = Some(holder.clone());
                holder
            }
        };
        holder.clear();
        let built = match settings {
            Ok(settings) => settings::build(&self, &settings).map(|page| holder.append(&page)),
            Err(error) => self.ui.label(&error).map(|label| {
                label.set_color(TextColor::Danger);
                label.set_selectable(true);
                label.set_wrap(true);
                holder.append(&label);
            }),
        };
        if let Err(error) = built {
            crate::platform::log_error(&error.to_string());
        }
    }

    /// Take the settings page off, showing what is under it.
    pub fn close_settings(&self) {
        if self.settings.borrow_mut().take().is_some() {
            self.pages.pop_all();
        }
    }

    /// Build the screens again, as after ano restarted. On iOS the pages
    /// over them go first: they are on the window's navigation, which would
    /// keep them over the new screens. The screens are built once they have
    /// slid away, as UIKit stops the app when the navigation is built again
    /// while it still moves. Elsewhere the pages go with the screens.
    pub fn reload(&self) {
        #[cfg(target_os = "ios")]
        if !self.pages.is_empty() {
            self.settings.borrow_mut().take();
            self.pages.pop_all();
            self.tasks.after(
                std::time::Duration::from_millis(600),
                crate::platform::reload,
            );
            return;
        }
        crate::platform::reload();
    }

    /// Show an empty conversation, whose first message starts a session,
    /// with `message` above the composer.
    pub fn show_setup(self: &Rc<Self>, message: Option<Message>) {
        self.show_setup_marking(NEW_SESSION.to_string(), message);
    }

    /// Show an empty conversation with the character `id`, as its item in
    /// the sidebar does.
    pub fn show_setup_as(self: &Rc<Self>, id: &str) {
        // Marked at once; the folder and model chosen last stay, once the
        // options say what they are.
        self.show(Some(crate::character::key(id)));
        let (app, id) = (Rc::clone(self), id.to_string());
        self.spawn(async move {
            let options = app.options().await.unwrap_or_default();
            // Something else was chosen while the options were read.
            if app.shown_key() != Some(crate::character::key(&id)) {
                return;
            }
            // The default model, which is the character's own when it has
            // one.
            let last = app.last_choice(&options);
            app.remember_choice(&last.workspace, crate::chat::DEFAULT_PRESET, &id);
            app.show_setup_marking(crate::character::key(&id), None);
        });
    }

    /// Change the character `id` on the settings page.
    pub fn edit_character(self: &Rc<Self>, id: &str) {
        // From the item's menu, the sidebar is still in front on a phone:
        // choosing the item, as a tap does, brings the content forward,
        // with a conversation with the character under the settings.
        let key = crate::character::key(id);
        let index = self
            .entries
            .borrow()
            .iter()
            .position(|entry| entry.key == key);
        if let Some(index) = index {
            self.sidebar.select(index);
        }
        // naui brings the content forward on a phone only for a tap; here
        // the list is in front, and collapsing it shows the content.
        if crate::platform::IOS && self.window.size().0 < 700.0 && !self.sidebar.is_collapsed() {
            self.sidebar.set_collapsed(true);
        }
        self.open_character_settings(id);
    }

    /// Show the settings page with the character `id`, without choosing
    /// anything in the sidebar.
    pub fn open_character_settings(self: &Rc<Self>, id: &str) {
        *self.editing_character.borrow_mut() = Some(id.to_string());
        let app = Rc::clone(self);
        self.spawn(async move { app.show_settings().await });
    }

    /// Which character the settings page shows, once: the one asked for
    /// from the sidebar.
    pub fn take_editing_character(&self) -> Option<String> {
        self.editing_character.borrow_mut().take()
    }

    fn show_setup_marking(self: &Rc<Self>, key: String, message: Option<Message>) {
        self.close_chat();
        self.show(Some(key));
        self.show_header(None);
        self.content.clear();
        let view = self.next_view();
        let app = Rc::clone(self);
        self.spawn(async move {
            let options = app.options().await;
            if app.view.get() != view {
                return;
            }
            let options = match options {
                Ok(options) => options,
                Err(error) => {
                    if let Ok(label) = app.ui.label(&error) {
                        label.set_color(TextColor::Danger);
                        label.set_selectable(true);
                        app.content.append(&label);
                    }
                    return;
                }
            };
            match setup::build(&app, &options, message) {
                Ok((view, prompt)) => {
                    app.content.append(&view);
                    // A phone's keyboard would cover the choices under it.
                    if !crate::platform::IOS {
                        prompt.request_focus();
                    }
                }
                Err(error) => crate::platform::log_error(&error.to_string()),
            }
        });
    }

    fn next_view(&self) -> u64 {
        self.view.set(self.view.get() + 1);
        self.view.get()
    }

    /// What a new session starts with: what was chosen last, else the
    /// folder and preset of the session used last, else the defaults.
    pub fn last_choice(&self, options: &Value) -> Choice {
        if let Some(choice) = self.last.borrow().clone() {
            return choice;
        }
        match self.sessions.borrow().first() {
            Some(session) => Choice {
                workspace: session["workspace"]
                    .as_str()
                    .map(|path| setup::workspace_field(options, path))
                    .unwrap_or_default(),
                // A model the session got from its character is that
                // character's default, not a choice to carry over.
                preset: session["preset"]
                    .as_str()
                    .filter(|preset| {
                        crate::character::characters(&self.home.borrow())
                            .iter()
                            .find(|character| character["id"] == session["character"])
                            .is_none_or(|character| character["model"] != *preset)
                    })
                    .unwrap_or(crate::chat::DEFAULT_PRESET)
                    .to_string(),
                character: session["character"]
                    .as_str()
                    .unwrap_or(crate::character::FIRST)
                    .to_string(),
            },
            None => Choice {
                workspace: setup::default_workspace(options),
                preset: crate::chat::DEFAULT_PRESET.to_string(),
                character: crate::character::FIRST.to_string(),
            },
        }
    }

    /// Start the next session in `workspace` with `preset`, as `character`.
    pub fn remember_choice(&self, workspace: &str, preset: &str, character: &str) {
        *self.last.borrow_mut() = Some(Choice {
            workspace: workspace.to_string(),
            preset: preset.to_string(),
            character: character.to_string(),
        });
    }

    /// Start the next session with `preset`, in the folder and as the
    /// character chosen last.
    pub fn remember_preset(&self, preset: &str) {
        let options = self.options.borrow().clone().unwrap_or_default();
        let last = self.last_choice(&options);
        self.remember_choice(&last.workspace, preset, &last.character);
    }

    /// Read replies aloud in the voice of `character` (an id), or of the
    /// first character when it is not one of them; the device's own voice
    /// when that has none. It is the character of what is shown.
    pub fn speak_as(&self, character: &str) {
        *self.speaking_as.borrow_mut() = character.to_string();
        #[cfg(target_os = "ios")]
        crate::device::use_character_voice(&crate::character::voice_of(
            &self.home.borrow(),
            character,
        ));
    }

    pub async fn options(&self) -> Result<Rc<Value>, String> {
        if let Some(options) = self.options.borrow().clone() {
            return Ok(options);
        }
        let options = Rc::new(api::get("/api/options").await?);
        *self.options.borrow_mut() = Some(Rc::clone(&options));
        Ok(options)
    }

    /// Show session `status`, just started, and send `text` in it.
    /// `carried` is the composer's text area of the view shown now.
    pub fn open_session_sending(
        self: &Rc<Self>,
        status: &Value,
        text: &str,
        carried: Option<&chat::Carried>,
    ) {
        self.open_session_with(status, carried);
        if let Some(chat) = self.chat() {
            chat.send_text(text);
        }
    }

    /// Show what the header says about session `status` again, as after a
    /// change of its preset.
    pub fn show_session_header(&self, status: &Value) {
        self.show_header(Some(status));
    }

    /// Show session `status` (as the server describes it) and follow it.
    pub fn open_session(self: &Rc<Self>, status: &Value) {
        self.open_session_with(status, None);
    }

    fn open_session_with(self: &Rc<Self>, status: &Value, carried: Option<&chat::Carried>) {
        self.watch_left();
        self.next_view();
        if carried.is_none() {
            self.content.clear();
        }
        self.speak_as(status["character"].as_str().unwrap_or_default());
        match Chat::open(self, status, carried) {
            Ok(chat) => {
                self.content.append(chat.view());
                if carried.is_some() {
                    chat.take_carried();
                    self.content.remove(0);
                }
                // On a phone the keyboard would cover half of the conversation
                // just opened, and shrink it after it was scrolled to the end.
                if !crate::platform::IOS {
                    chat.focus();
                }
                self.show_header(Some(status));
                let id = chat.id().to_string();
                *self.chat.borrow_mut() = Some(chat);
                self.show(Some(session_key(&id)));
                // A session just started is not in the sidebar yet.
                if !self
                    .sessions
                    .borrow()
                    .iter()
                    .any(|session| session["id"] == id.as_str())
                {
                    let app = Rc::clone(self);
                    self.spawn(async move { app.refresh_sidebar().await });
                }
            }
            Err(error) => self.show_setup(Some(Message::error(error.to_string()))),
        }
    }

    /// The header for session `status`, or for no session.
    ///
    /// In the app the folder and model go in the navigation bar, which shows
    /// the window's title anyway, and the header only shows while a turn
    /// runs, with its progress and the stop button.
    fn show_header(&self, status: Option<&Value>) {
        self.header.set_visible(status.is_some());
        self.header_divider.set_visible(status.is_some());
        match status {
            Some(status) => {
                let workspace = status["workspace"].as_str();
                let model = status["model"].as_str().unwrap_or_default();
                let folder = workspace.map_or("（作業フォルダなし）", folder_name);
                // Who the conversation is with comes first, as the title on
                // a phone.
                let summary = match crate::character::name_of(
                    &self.home.borrow(),
                    status["character"].as_str().unwrap_or_default(),
                ) {
                    Some(name) => format!("{name}  ·  {folder}  ·  {model}"),
                    None => format!("{folder}  ·  {model}"),
                };
                if crate::platform::IOS {
                    self.window.set_title(&summary);
                    self.summary.set_visible(false);
                } else {
                    self.summary.set_text(&summary);
                    self.summary.set_tooltip(workspace);
                }
                self.show_running(status["running"].as_bool().unwrap_or(false));
                // The app deletes from the sidebar's menu, with a long press.
                self.delete.set_visible(!crate::platform::IOS);
            }
            None => {
                if crate::platform::IOS {
                    self.window.set_title("");
                }
                self.summary.set_text("");
                self.summary.set_tooltip(None);
                self.status.set_text("");
                self.busy.set_visible(false);
                self.stop.set_visible(false);
            }
        }
    }

    pub fn set_running(self: &Rc<Self>, running: bool) {
        // A turn just ended may have named the session, or moved it up.
        if self.running.get() && !running {
            let app = Rc::clone(self);
            self.spawn(async move { app.refresh_sidebar().await });
        }
        self.show_running(running);
    }

    /// Show whether the session shown runs a turn.
    fn show_running(&self, running: bool) {
        self.running.set(running);
        self.status
            .set_text(if running { "実行中…" } else { "待機中" });
        self.busy.set_visible(running);
        self.stop.set_visible(running);
        if crate::platform::IOS {
            self.header.set_visible(running);
            self.header_divider.set_visible(running);
        }
    }

    /// Show what the model is doing while a turn runs.
    pub fn set_activity(&self, text: &str) {
        self.status.set_text(text);
    }

    /// Ask before deleting session `id`, then list the sessions again, and
    /// show another when it was the one shown.
    fn confirm_delete(self: &Rc<Self>, id: &str, running: bool) {
        let Ok(dialog) = self.ui.dialog("このセッションを削除しますか？") else {
            return;
        };
        dialog.set_message(if running {
            "実行中のターンを中断して削除します。保存した会話も消え、元に戻せません。"
        } else {
            "保存した会話も消え、元に戻せません。"
        });
        dialog.set_buttons(DialogButtons::new().primary("削除").cancel("キャンセル"));
        let app = Rc::clone(self);
        let path = format!("/api/sessions/{id}");
        dialog.on_response(move |response| {
            if response != DialogResponse::Primary {
                return;
            }
            let (app, path) = (Rc::clone(&app), path.clone());
            app.clone().spawn(async move {
                let problem = match api::delete(&path).await {
                    Ok(reply) => reply["warning"]
                        .as_str()
                        .map(|warning| ("会話の履歴を消せていません", warning.to_string())),
                    Err(error) => Some(("削除できませんでした", error)),
                };
                if let Some((title, text)) = problem {
                    if let Ok(dialog) = app.ui.dialog(title) {
                        dialog.set_message(&text);
                        dialog.open();
                    }
                }
                // The session shown is gone: show the next one, or the form.
                let shown = app.chat().is_some_and(|chat| path.ends_with(chat.id()));
                if shown {
                    app.resume().await;
                } else {
                    app.refresh_sidebar().await;
                }
            });
        });
        dialog.open();
    }
}

/// A line above the form's button.
pub struct Message {
    pub text: String,
    pub color: TextColor,
}

impl Message {
    pub fn error(text: String) -> Self {
        Self {
            text,
            color: TextColor::Danger,
        }
    }
}

/// A session in the sidebar: its title, on one line so that many fit
/// (its folder shows above the session once open), that it runs, and
/// deleting it from the menu.
/// The sidebar's item of `session`, with the name of the character it is
/// with, when the sidebar tells them apart.
fn session_entry(session: &Value, character: Option<String>) -> Entry {
    let title = session["title"]
        .as_str()
        .filter(|title| !title.is_empty())
        .unwrap_or("（まだ会話なし）");
    let running = session["running"] == true;
    let doing = match (session["waiting_approval"] == true, running) {
        (true, _) => Some("承認待ち"),
        (_, true) => Some("実行中"),
        _ => None,
    };
    let id = session["id"].as_str().unwrap_or_default().to_string();
    let opened = session.clone();
    let entry = Entry::new(session_key(&id), title, move |app| {
        app.open_session(&opened)
    });
    let entry = match (doing, character) {
        (Some(doing), Some(name)) => entry.detail(format!("{name} · {doing}")),
        (Some(doing), None) => entry.detail(doing),
        (None, Some(name)) => entry.detail(name),
        (None, None) => entry,
    };
    entry.action("削除", move |app| app.confirm_delete(&id, running))
}

/// What the sidebar shows of `session`.
fn shown_of(session: &Value) -> [&Value; 5] {
    ["id", "title", "running", "waiting_approval", "character"].map(|key| &session[key])
}

/// The last part of `path`, the folder's own name.
pub fn folder_name(path: &str) -> &str {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(path)
}
