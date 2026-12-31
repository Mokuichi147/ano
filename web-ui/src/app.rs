//! The page: a sidebar with the sessions and what ano keeps (the feed,
//! objectives, routines, spaces, what it remembers), and beside it either the
//! form that starts a session, a page, or the session itself.

use crate::{
    api,
    chat::{self, Chat},
    devices::{self, session_path, Place, Remote, Sharing, Spot},
    home, settings, setup,
};
use naui::{
    Align, DialogButtons, DialogResponse, Orientation, Scroll, Sizing, Stack, Tasks, TextColor, Ui,
    Widget, Window,
};
use serde_json::Value;
use std::{
    cell::{Cell, Ref, RefCell},
    collections::HashMap,
    future::Future,
    rc::{Rc, Weak},
};

pub struct App {
    pub ui: Ui,
    pub window: Window,
    tasks: Tasks,
    /// Starting a session, the sessions, and what ano keeps.
    pub sidebar: naui::Sidebar,
    /// What goes over the page: the settings.
    pages: naui::PageStack,
    /// What the settings page holds, while it is shown.
    settings: RefCell<Option<Stack>>,
    /// The voice page, while it is over the conversation. Never together
    /// with the settings.
    #[cfg(target_os = "ios")]
    voice: RefCell<Option<Rc<crate::voice::Voice>>>,
    /// What the sidebar's items do, in their order.
    entries: RefCell<Vec<Entry>>,
    /// The sessions on this device, most recently used first.
    sessions: RefCell<Vec<Value>>,
    /// The user's other devices, with their sessions.
    remotes: RefCell<Vec<Remote>>,
    /// Shows how it stands with the shared settings, while the settings
    /// page is there.
    on_sharing: RefCell<Option<Box<dyn Fn()>>>,
    /// Has the settings page, while it is there, show what another device
    /// changed; whether it holds changes of the user that are not saved.
    on_settings: RefCell<Option<Box<dyn Fn() -> bool>>>,
    /// The devices whose settings the user was asked about.
    asked_which: RefCell<Vec<Place>>,
    /// The dialog that offers a restart is open.
    offering_restart: Cell<bool>,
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
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    toolbar: naui::Toolbar,
    /// Holds the form or the session.
    content: Stack,
    /// Shows what the Swift side reports as a problem.
    #[cfg(target_os = "ios")]
    _problems: crate::host::Subscription,
    /// Shows on the toolbar whether replies are read aloud.
    #[cfg(target_os = "ios")]
    _reading: crate::host::Subscription,
    /// What this device and the others offer for new sessions, once read.
    options: RefCell<Vec<(Place, Rc<Value>)>>,
    /// Where the last session was started and how, for the next one.
    last: RefCell<Option<Choice>>,
    chat: RefCell<Option<Rc<Chat>>>,
    /// The form that starts a session, while it is there.
    form: RefCell<Weak<setup::Draft>>,
    /// What came back from conversations not shown then, for their composers
    /// when they are, by the session's path.
    drafts: RefCell<HashMap<String, String>>,
    /// Whether the session shown runs a turn, to list the sessions again
    /// when it ends.
    running: Cell<bool>,
    /// Counts the views shown in `content`, so a view whose contents arrive
    /// after a later one was asked for is dropped.
    view: Cell<u64>,
}

/// How many folders are offered as those worked in lately.
const RECENT_SPOTS: usize = 6;

/// The device, working folder, and preset of a session.
#[derive(Debug, Clone)]
pub struct Choice {
    pub place: Place,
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

fn session_key(path: &str) -> String {
    format!("session:{path}")
}

/// What the toolbar's items do, in their order: settings at the end.
/// Home and the sessions are in the sidebar.
#[derive(Clone, Copy)]
enum ToolbarAction {
    /// Talking with the agent, in the app.
    #[cfg(target_os = "ios")]
    Voice,
    /// Reading replies aloud, in the app.
    #[cfg(target_os = "ios")]
    Speaker,
    /// Deleting the session shown, in the browser, where a phone cannot open
    /// the sidebar's menu.
    #[cfg(target_arch = "wasm32")]
    Delete,
    Settings,
}

const TOOLBAR: &[ToolbarAction] = &[
    #[cfg(target_os = "ios")]
    ToolbarAction::Voice,
    #[cfg(target_os = "ios")]
    ToolbarAction::Speaker,
    #[cfg(target_arch = "wasm32")]
    ToolbarAction::Delete,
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
            ToolbarAction::Voice => naui::ToolbarItem::new(
                naui::ToolbarIcon::Microphone,
                "音声対話：声で話しかけ、返答を声で聞きます",
            ),
            #[cfg(target_os = "ios")]
            ToolbarAction::Speaker => crate::device::speaker_item(speaker),
            #[cfg(target_arch = "wasm32")]
            ToolbarAction::Delete => naui::ToolbarItem::new(
                naui::ToolbarIcon::Delete,
                "削除：このセッションと保存した会話を削除します",
            )
            .enabled(false),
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

/// How long the first view waits for the sessions of the other devices, one
/// of which may be the last used. A device that is off takes longer to be
/// given up on.
const REMOTES_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);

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
    // Settings go over the session, and back to it.
    let pages = ui.page_stack()?;
    pages.set_root(&content);
    window.set_child(&pages);

    let app = Rc::new(App {
        ui: ui.clone(),
        window: window.clone(),
        tasks: ui.tasks(),
        sidebar: sidebar.clone(),
        entries: RefCell::new(Vec::new()),
        sessions: RefCell::new(Vec::new()),
        remotes: RefCell::new(Vec::new()),
        on_sharing: RefCell::new(None),
        on_settings: RefCell::new(None),
        asked_which: RefCell::new(Vec::new()),
        offering_restart: Cell::new(false),
        watching: Cell::new(false),
        home: RefCell::new(Value::Null),
        speaking_as: RefCell::new(String::new()),
        editing_character: RefCell::new(None),
        shown: RefCell::new(None),
        toolbar: toolbar.clone(),
        content,
        pages: pages.clone(),
        settings: RefCell::new(None),
        #[cfg(target_os = "ios")]
        voice: RefCell::new(None),
        #[cfg(target_os = "ios")]
        _problems: crate::device::show_problems(ui),
        #[cfg(target_os = "ios")]
        _reading: crate::device::on_speaker_change({
            let toolbar = toolbar.clone();
            move |speaker| toolbar.set_items(&toolbar_items(speaker))
        }),
        options: RefCell::new(Vec::new()),
        last: RefCell::new(None),
        chat: RefCell::new(None),
        form: RefCell::new(Weak::new()),
        drafts: RefCell::new(HashMap::new()),
        running: Cell::new(false),
        view: Cell::new(0),
    });
    app.fill_sidebar();
    // The navigation bar shows the window's title: it needs none.
    if crate::platform::IOS {
        window.set_title("");
    }
    // The callbacks keep the app alive for the page's lifetime.
    pages.on_back({
        let app = Rc::downgrade(&app);
        move || {
            if let Some(app) = app.upgrade() {
                app.settings.borrow_mut().take();
                #[cfg(target_os = "ios")]
                drop(app.take_voice());
                app.offer_delete();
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
                Some(ToolbarAction::Voice) => app.show_voice(),
                #[cfg(target_os = "ios")]
                Some(ToolbarAction::Speaker) => crate::device::toggle_reading(&app.ui),
                #[cfg(target_arch = "wasm32")]
                Some(ToolbarAction::Delete) => {
                    if let Some(chat) = app.chat() {
                        app.confirm_delete(chat.path(), app.running.get());
                    }
                }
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

    /// Keep `text` for the composer of the session at the path `session` when
    /// it is shown again.
    pub fn keep_draft(&self, session: &str, text: &str) {
        self.drafts
            .borrow_mut()
            .insert(session.to_string(), text.to_string());
    }

    /// Let go of the conversation shown, and of its layout for the
    /// window's width.
    fn close_chat(self: &Rc<Self>) {
        self.watch_left();
        if self.chat.borrow_mut().take().is_some() {
            self.window.on_resize(|_| {});
        }
        self.offer_delete();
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

    /// Start: in the iOS app, with the connection when there is neither a
    /// config file nor another device yet; in an app whose ano could not start, with why; otherwise
    /// with the session used last.
    async fn start(self: Rc<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let settings = api::get("/api/settings").await;
            match settings {
                #[cfg(target_os = "ios")]
                Ok(settings) if settings["exists"] == false => {
                    self.read_devices().await;
                    // With another device to work on, it goes without a
                    // connection of its own.
                    if self.remotes.borrow().is_empty() {
                        // The sidebar is the same as later, though nothing
                        // in it is open.
                        Rc::clone(&self).refresh_sidebar().await;
                        crate::device::show_first_run(&self).await;
                        return;
                    }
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
        let current = self.chat().map(|chat| chat.path().to_string());
        let view = self.view.get();
        let (sessions, home) = (api::get("/api/sessions").await, api::get("/api/home").await);
        if let Ok(home) = home {
            self.set_home(home);
        }
        match sessions {
            Ok(Value::Array(sessions)) => *self.sessions.borrow_mut() = sessions,
            Ok(_) => self.sessions.borrow_mut().clear(),
            Err(error) => {
                self.show_setup(Some(Message::error(error)));
                return;
            }
        }
        self.fill_sidebar();
        self.read_devices().await;
        self.list_remotes(Some(REMOTES_WAIT)).await;
        // Something was chosen in the sidebar meanwhile.
        if self.view.get() != view {
            return;
        }
        let open = {
            let sessions = self.all_sessions();
            let open = sessions
                .iter()
                .find(|session| Some(session_path(session)) == current);
            open.or_else(|| last_used(&sessions)).cloned()
        };
        match open {
            Some(open) => {
                self.open_session(&open);
                self.watch_running();
            }
            None => self.show_setup(None),
        }
    }

    /// Fill the sidebar again, as the server has the sessions and the rest
    /// now. What the other devices have follows once they answer.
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
        let app = Rc::clone(&self);
        self.spawn(async move { app.list_remotes(None).await });
    }

    /// The session at `path` is gone. What was heard from its device may be
    /// older, and must not have it opened again.
    pub fn forget_session(&self, path: &str) {
        let stays = |session: &Value| session_path(session) != path;
        self.sessions.borrow_mut().retain(stays);
        for remote in self.remotes.borrow_mut().iter_mut() {
            remote.sessions.retain(stays);
        }
    }

    /// The sessions on this device and the others.
    fn all_sessions(&self) -> Vec<Value> {
        let remotes = self.remotes.borrow();
        let others = remotes.iter().flat_map(|remote| &remote.sessions);
        self.sessions
            .borrow()
            .iter()
            .chain(others)
            .cloned()
            .collect()
    }

    /// The user's other devices.
    pub fn remotes(&self) -> Ref<'_, Vec<Remote>> {
        self.remotes.borrow()
    }

    /// Where a session can be started: this device first.
    pub fn places(&self) -> Vec<Place> {
        std::iter::once(Place::here())
            .chain(
                self.remotes
                    .borrow()
                    .iter()
                    .map(|remote| remote.place.clone()),
            )
            .collect()
    }

    /// Read which devices are registered, keeping what is known of them.
    async fn read_devices(&self) {
        let Ok(Value::Array(devices)) = api::get("/api/devices").await else {
            return;
        };
        let mut remotes = self.remotes.borrow_mut();
        let mut before = std::mem::take(&mut *remotes);
        *remotes = devices
            .iter()
            .map(|device| {
                let mut remote = Remote::new(device);
                let known = before
                    .iter_mut()
                    .find(|known| known.place == remote.place && known.url == remote.url);
                if let Some(known) = known {
                    let sessions = std::mem::take(&mut known.sessions);
                    // It may be called something else now.
                    let place = &remote.place;
                    remote.sessions = sessions.into_iter().map(|s| place.mark(s)).collect();
                    remote.problem = known.problem.take();
                    remote.lost_running = known.lost_running;
                    if remote.share == known.share {
                        remote.sharing = known.sharing.clone();
                        remote.share_again = known.share_again;
                        remote.same_characters = known.same_characters;
                    }
                }
                remote
            })
            .collect();
    }

    /// The devices were changed: read them, and their sessions, again.
    pub async fn refresh_devices(self: Rc<Self>) {
        self.read_devices().await;
        // Another ano may answer there now.
        self.options
            .borrow_mut()
            .retain(|(place, _)| place.is_here());
        self.fill_sidebar();
        let form = self.form.borrow().upgrade();
        if let Some(form) = form {
            form.devices_changed(&self);
        }
        self.list_remotes(Some(REMOTES_WAIT)).await;
    }

    /// Tell `form` when the devices change.
    pub fn follow_devices(&self, form: &Rc<setup::Draft>) {
        *self.form.borrow_mut() = Rc::downgrade(form);
    }

    /// List the sessions of the other devices again, all at once, filling the
    /// sidebar as each answers. Returns when all have, or with `limit` when
    /// that has passed; the rest still follow.
    async fn list_remotes(self: &Rc<Self>, limit: Option<std::time::Duration>) {
        let places: Vec<Place> = self.places().into_iter().skip(1).collect();
        if places.is_empty() {
            return;
        }
        let (done, all_done) = futures_channel::oneshot::channel::<()>();
        let done = Rc::new(RefCell::new(Some(done)));
        let left = Rc::new(Cell::new(places.len()));
        for place in places {
            let (app, done, left) = (Rc::clone(self), Rc::clone(&done), Rc::clone(&left));
            self.spawn(async move {
                app.list_remote(&place).await;
                left.set(left.get() - 1);
                if left.get() == 0 {
                    done.borrow_mut().take();
                }
            });
        }
        if let Some(limit) = limit {
            self.tasks.after(limit, move || {
                done.borrow_mut().take();
            });
        }
        // Dropping the sender is what ends the wait.
        all_done.await.ok();
    }

    /// List the sessions of the device `place` again.
    pub async fn list_remote(self: &Rc<Self>, place: &Place) {
        self.with_remote(place, |remote| remote.listing = true);
        let listed = api::get(&place.api("sessions")).await;
        self.with_remote(place, |remote| {
            remote.listing = false;
            match listed {
                Ok(sessions) => {
                    let sessions = sessions.as_array().cloned().unwrap_or_default();
                    let place = &remote.place;
                    remote.sessions = sessions.into_iter().map(|s| place.mark(s)).collect();
                    remote.problem = None;
                    remote.lost_running = false;
                }
                Err(error) => remote.lose(error),
            }
        });
        self.watch_running();
        // In reach again, or for the first time.
        let unknown = self.remotes.borrow().iter().any(|remote| {
            remote.place == *place && remote.problem.is_none() && remote.sharing == Sharing::Unknown
        });
        if unknown {
            let (app, place) = (Rc::clone(self), place.clone());
            self.spawn(async move { devices::share(&app, &place, None).await });
        }
    }

    /// Whether there is a device whose settings are those of this one.
    pub fn shares_settings(&self) -> bool {
        self.remotes.borrow().iter().any(|remote| remote.share)
    }

    /// Have every device in reach agree with this one on the settings.
    pub fn share_settings(self: &Rc<Self>) {
        let places: Vec<Place> = {
            let remotes = self.remotes.borrow();
            let reached = remotes.iter().filter(|remote| remote.problem.is_none());
            reached.map(|remote| remote.place.clone()).collect()
        };
        for place in places {
            let app = Rc::clone(self);
            self.spawn(async move { devices::share(&app, &place, None).await });
        }
    }

    /// Whether to ask the device `place` for its settings now: not while it
    /// is asked, which it then is once more, nor when they are kept apart.
    pub fn begin_sharing(&self, place: &Place, prefer: devices::Prefer) -> bool {
        let mut remotes = self.remotes.borrow_mut();
        let Some(remote) = remotes.iter_mut().find(|remote| remote.place == *place) else {
            return false;
        };
        if !remote.share {
            return false;
        }
        if remote.sharing == Sharing::Asking {
            remote.share_again = Some(prefer.or(remote.share_again.flatten()));
            return false;
        }
        remote.sharing = Sharing::Asking;
        true
    }

    /// With what `place` is to be asked again, if it is.
    pub fn end_sharing(&self, place: &Place, sharing: Sharing) -> Option<devices::Prefer> {
        let again = {
            let mut remotes = self.remotes.borrow_mut();
            let remote = remotes.iter_mut().find(|remote| remote.place == *place);
            remote.and_then(|remote| {
                match &sharing {
                    Sharing::Done { .. } => remote.same_characters = true,
                    Sharing::Differ(_) | Sharing::Off => remote.same_characters = false,
                    // As they were.
                    _ => {}
                }
                remote.sharing = sharing;
                remote.share_again.take()
            })
        };
        if let Some(show) = &*self.on_sharing.borrow() {
            show();
        }
        self.show_characters();
        #[cfg(target_os = "ios")]
        if let Some(chat) = self.chat() {
            self.speak_in(chat.place(), chat.character());
        }
        again
    }

    /// Call `show` when it stands otherwise with the shared settings.
    pub fn follow_sharing(&self, show: impl Fn() + 'static) {
        *self.on_sharing.borrow_mut() = Some(Box::new(show));
    }

    /// Call `read` when the settings changed under the settings page: see
    /// `on_settings`.
    pub fn follow_settings(&self, read: impl Fn() -> bool + 'static) {
        *self.on_settings.borrow_mut() = Some(Box::new(read));
    }

    /// Whether the user is asked about the settings of `place` for the first
    /// time since the app opened.
    pub fn asks_first_time(&self, place: &Place) -> bool {
        let mut asked = self.asked_which.borrow_mut();
        let first = !asked.contains(place);
        if first {
            asked.push(place.clone());
        }
        first
    }

    /// Whether the characters of `place` are those of this device.
    pub fn shares_characters(&self, place: &Place) -> bool {
        let remotes = self.remotes.borrow();
        place.is_here()
            || remotes
                .iter()
                .any(|remote| remote.place == *place && remote.same_characters)
    }

    /// The settings came from another device; ano reads them as it starts.
    pub fn offer_restart(self: &Rc<Self>) {
        let unsaved = self
            .on_settings
            .borrow()
            .as_ref()
            .is_some_and(|read| read());
        if self.offering_restart.replace(true) {
            return;
        }
        let Ok(dialog) = self.ui.dialog("ほかのデバイスの設定を取り込みました")
        else {
            return self.offering_restart.set(false);
        };
        dialog.set_message(if unsaved {
            "再起動すると反映します。保存していない変更は捨てられ、実行中のターンは止まります。"
        } else {
            "再起動すると反映します。実行中のターンは止まります。"
        });
        dialog.set_buttons(
            naui::DialogButtons::new()
                .primary("再起動")
                .cancel("あとで"),
        );
        let app = Rc::clone(self);
        dialog.on_response(move |response| {
            app.offering_restart.set(false);
            if response != naui::DialogResponse::Primary {
                return;
            }
            let app = Rc::clone(&app);
            app.clone().spawn(async move {
                if let Err(error) = settings::restart(&app).await {
                    app.tell("再起動できませんでした", &error);
                }
            });
        });
        dialog.open();
    }

    /// Read the characters and the rest of the sidebar's top again.
    pub async fn refresh_home(&self) {
        let Ok(home) = api::get("/api/home").await else {
            return;
        };
        let other = home["characters"] != self.home.borrow()["characters"];
        self.set_home(home);
        self.fill_sidebar();
        self.show_characters();
        if other {
            if let Some(read) = &*self.on_settings.borrow() {
                read();
            }
        }
    }

    /// Offer the characters there are now in the form of a new session.
    fn show_characters(&self) {
        // One left behind would have replies read in its character's voice.
        #[cfg(target_os = "ios")]
        let form = self.form();
        #[cfg(not(target_os = "ios"))]
        let form = self.form.borrow().upgrade();
        if let Some(form) = form {
            form.show_character(self);
        }
    }

    /// The ano on `place` starts again with other settings: find it once it
    /// answers, or show that it does not.
    pub async fn await_restart(self: &Rc<Self>, place: &Place) {
        for seconds in [3, 5, 10] {
            self.tasks
                .sleep(std::time::Duration::from_secs(seconds))
                .await;
            self.options
                .borrow_mut()
                .retain(|(known, _)| known != place);
            self.list_remote(place).await;
            let lost = {
                let remotes = self.remotes.borrow();
                let remote = remotes.iter().find(|remote| remote.place == *place);
                remote.is_some_and(|remote| remote.problem.is_some())
            };
            if !lost {
                let form = self.form.borrow().upgrade();
                if let Some(form) = form {
                    form.offers_changed(self, place);
                }
                return;
            }
        }
    }

    /// The device `place` cannot be reached, as `problem` says, or with
    /// `None` can be again.
    pub fn note_reach(self: &Rc<Self>, place: &Place, problem: Option<&str>) {
        let was_lost = self
            .remotes
            .borrow()
            .iter()
            .any(|remote| remote.place == *place && remote.problem.is_some());
        match problem {
            Some(problem) => self.with_remote(place, |remote| remote.lose(problem.to_string())),
            None if was_lost => {
                let (app, place) = (Rc::clone(self), place.clone());
                self.spawn(async move { app.list_remote(&place).await });
            }
            None => {}
        }
    }

    /// Change what is known of the device `place`, and the sidebar when it
    /// shows that.
    fn with_remote(&self, place: &Place, change: impl FnOnce(&mut Remote)) {
        let changed = {
            let mut remotes = self.remotes.borrow_mut();
            // Removed meanwhile.
            let Some(remote) = remotes.iter_mut().find(|remote| remote.place == *place) else {
                return;
            };
            let shown = |remote: &Remote| {
                let sessions: Vec<_> = remote.sessions.iter().map(shown_of).collect();
                (sessions, remote.problem.is_some())
            };
            let before = shown(remote);
            change(remote);
            before != shown(remote)
        };
        if changed {
            self.fill_sidebar();
        }
    }

    /// Say what went wrong, or what is to be known, in a dialog.
    pub fn tell(&self, title: &str, text: &str) {
        if let Ok(dialog) = self.ui.dialog(title) {
            dialog.set_message(text);
            dialog.open();
        }
    }

    /// Whether the window is as narrow as a phone's.
    pub fn is_narrow(&self) -> bool {
        self.window.size().0 < 700.0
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
                for place in app.running_remotes() {
                    let app = Rc::clone(&app);
                    app.clone()
                        .spawn(async move { app.list_remote(&place).await });
                }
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
        let here = self.runs_out_of_sight(&self.sessions.borrow());
        if here || !self.running_remotes().is_empty() {
            self.watch_sessions();
        }
    }

    /// Whether one of `sessions` runs and is not shown.
    fn runs_out_of_sight(&self, sessions: &[Value]) -> bool {
        let shown = self.chat().map(|chat| chat.path().to_string());
        sessions
            .iter()
            .any(|session| session["running"] == true && Some(session_path(session)) != shown)
    }

    /// The other devices with a session that runs out of sight, or that ran
    /// when the device was lost, but for those being asked already.
    fn running_remotes(&self) -> Vec<Place> {
        self.remotes
            .borrow()
            .iter()
            .filter(|remote| !remote.listing)
            .filter(|remote| remote.lost_running || self.runs_out_of_sight(&remote.sessions))
            .map(|remote| remote.place.clone())
            .collect()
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
        let remotes = self.remotes.borrow();
        for remote in remotes.iter() {
            let lost = remote.problem.is_some().then(|| lost_entry(&remote.place));
            let sessions = remote
                .sessions
                .iter()
                .map(|session| session_entry(session, None));
            let entries = lost.into_iter().chain(sessions).collect();
            groups.push((Some(remote.place.name()), entries));
        }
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
        drop(remotes);
        // It offers the folders of the sessions.
        let form = self.form.borrow().upgrade();
        if let Some(form) = form {
            form.sessions_changed(self);
        }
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
                // Opened while the settings were read: not over it, where it
                // would go on listening unseen.
                #[cfg(target_os = "ios")]
                if self.voice().is_some() {
                    return;
                }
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
                self.offer_delete();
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
        self.share_settings();
    }

    /// Open the voice page over the conversation, or over a new one when
    /// something else is shown.
    #[cfg(target_os = "ios")]
    fn show_voice(self: &Rc<Self>) {
        if self.voice().is_some() || self.settings.borrow().is_some() {
            return;
        }
        if self.chat().is_none() && self.form().is_none() {
            // The first run, a failure to start: a page with nothing to go
            // back to it, where no session can start either.
            if self.shown_key().is_none() {
                self.tell(
                    "音声対話を始められません",
                    "先に、いまの画面の案内に沿って ano を使えるようにしてください。",
                );
                return;
            }
            self.show_setup(None);
        }
        let opened = crate::voice::Voice::open(self).and_then(|voice| {
            self.pages.push("音声対話", voice.view())?;
            Ok(voice)
        });
        match opened {
            Ok(voice) => {
                *self.voice.borrow_mut() = Some(Rc::clone(&voice));
                voice.begin();
            }
            Err(error) => crate::platform::log_error(&error.to_string()),
        }
    }

    #[cfg(target_os = "ios")]
    pub fn voice(&self) -> Option<Rc<crate::voice::Voice>> {
        self.voice.borrow().clone()
    }

    /// The name of who the user talks with in what is shown: the character
    /// whose voice replies are read in, or the ano of another device whose
    /// characters are not known here.
    #[cfg(target_os = "ios")]
    pub fn partner(&self) -> String {
        let place = match (self.chat(), self.form()) {
            (Some(chat), _) => chat.place().clone(),
            (None, Some(form)) => form.place(),
            (None, None) => Place::here(),
        };
        let id = self.speaking_as.borrow();
        if !place.is_here() && id.is_empty() {
            return format!("{} の ano", place.name());
        }
        crate::character::name_of(&self.home.borrow(), &id).unwrap_or_else(|| "ano".to_string())
    }

    /// The voice page goes, and with it what it listens to.
    #[cfg(target_os = "ios")]
    fn take_voice(&self) -> Option<Rc<crate::voice::Voice>> {
        let voice = self.voice.borrow_mut().take();
        if let Some(voice) = &voice {
            voice.end();
        }
        voice
    }

    /// The form that starts a session, while it is shown.
    #[cfg(target_os = "ios")]
    pub fn form(&self) -> Option<Rc<setup::Draft>> {
        // One left behind may still be alive.
        let form = self.form.borrow().upgrade();
        form.filter(|form| self.is_view(form.view_number()))
    }

    /// Take the voice page off, showing the conversation under it.
    #[cfg(target_os = "ios")]
    pub fn close_voice(&self) {
        if self.take_voice().is_some() {
            self.pages.pop_all();
        }
    }

    /// Take the settings page, or the voice page, off, showing what is under
    /// it.
    pub fn close_settings(&self) {
        #[cfg(target_os = "ios")]
        self.close_voice();
        if self.settings.borrow_mut().take().is_some() {
            self.pages.pop_all();
            self.offer_delete();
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
            drop(self.take_voice());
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
            // The characters are this device's.
            let last = app.last_choice(&Place::here(), &options);
            app.remember_choice(Choice {
                preset: crate::chat::DEFAULT_PRESET.to_string(),
                character: id.clone(),
                ..last
            });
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
        #[cfg(target_os = "ios")]
        self.close_voice();
        self.close_chat();
        self.show(Some(key));
        self.content.clear();
        let view = self.next_view();
        let app = Rc::clone(self);
        let place = self.last_place();
        self.spawn(async move {
            // The form asks another device itself, once shown: that may take
            // long when it is off.
            let options = if place.is_here() {
                app.options().await.map(Some)
            } else {
                Ok(None)
            };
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
            match setup::build(&app, &place, options, message) {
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

    /// Where a new session starts: on the device chosen last, else on that of
    /// the session used last, else on this one.
    fn last_place(&self) -> Place {
        let last = self.last.borrow().as_ref().map(|last| last.place.clone());
        let last = last.or_else(|| last_used(&self.all_sessions()).map(Place::of));
        // Unless the device was removed since. As it is called now.
        self.places()
            .into_iter()
            .find(|place| Some(place) == last.as_ref())
            .unwrap_or_default()
    }

    /// What a new session on the device `place` starts with: what was chosen
    /// last, else the folder and preset of the session used last there, else
    /// the defaults.
    pub fn last_choice(&self, place: &Place, options: &Value) -> Choice {
        if let Some(choice) = self.last.borrow().clone() {
            if choice.place == *place {
                return choice;
            }
        }
        let session = self
            .all_sessions()
            .into_iter()
            .find(|session| Place::of(session) == *place);
        match session {
            Some(session) => Choice {
                place: place.clone(),
                workspace: chosen_folder(&session)
                    .filter(|path| may_work_in(options, path))
                    .map_or_else(|| default_folder(options), str::to_string),
                // A model the session got from its character is that
                // character's default, not a choice to carry over.
                preset: session["preset"]
                    .as_str()
                    .filter(|preset| {
                        !place.is_here()
                            || crate::character::characters(&self.home.borrow())
                                .iter()
                                .find(|character| character["id"] == session["character"])
                                .is_none_or(|character| character["model"] != *preset)
                    })
                    .unwrap_or(crate::chat::DEFAULT_PRESET)
                    .to_string(),
                character: session["character"]
                    .as_str()
                    .filter(|_| place.is_here())
                    .unwrap_or(crate::character::FIRST)
                    .to_string(),
            },
            None => Choice {
                place: place.clone(),
                workspace: default_folder(options),
                preset: crate::chat::DEFAULT_PRESET.to_string(),
                character: crate::character::FIRST.to_string(),
            },
        }
    }

    /// The folder a new session on the device `place` starts with.
    pub fn last_folder(&self, place: &Place) -> String {
        let options = self.known_options(place).unwrap_or_default();
        self.last_choice(place, &options).workspace
    }

    /// Where the user worked lately, the last first, with at least one folder
    /// of every device.
    pub fn recent_spots(&self) -> Vec<Spot> {
        let mut sessions = self.all_sessions();
        sessions.sort_by_key(|session| std::cmp::Reverse(session["updated_at_unix"].as_u64()));
        let places = self.places();
        let mut spots: Vec<Spot> = Vec::new();
        for session in &sessions {
            let of = Place::of(session);
            // As it is called now, and unless it was removed.
            let Some(place) = places.iter().find(|place| **place == of) else {
                continue;
            };
            let options = self.known_options(place).unwrap_or_default();
            let Some(folder) = chosen_folder(session).filter(|path| may_work_in(&options, path))
            else {
                continue;
            };
            if spots.len() >= RECENT_SPOTS && spots.iter().any(|spot| spot.place == *place) {
                continue;
            }
            let spot = Spot {
                place: place.clone(),
                folder: folder.to_string(),
                branch: String::new(),
            };
            if !spots.contains(&spot) {
                spots.push(spot);
            }
        }
        for place in places {
            if !spots.iter().any(|spot| spot.place == place) {
                let options = self.known_options(&place).unwrap_or_default();
                spots.push(Spot {
                    folder: default_folder(&options),
                    place,
                    branch: String::new(),
                });
            }
        }
        spots
    }

    /// Start the next session as `choice` says.
    pub fn remember_choice(&self, choice: Choice) {
        *self.last.borrow_mut() = Some(choice);
    }

    /// Start the next session on the device `place` with `preset`, in the
    /// folder and as the character chosen last there.
    pub fn remember_preset(&self, place: &Place, preset: &str) {
        let options = self.known_options(place).unwrap_or_default();
        let last = self.last_choice(place, &options);
        self.remember_choice(Choice {
            preset: preset.to_string(),
            ..last
        });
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
        #[cfg(target_os = "ios")]
        if let Some(voice) = self.voice() {
            voice.show_partner();
        }
    }

    /// Read replies aloud as `character` in a session on `place`. The
    /// characters of another device are not known here, unless it shares
    /// them.
    fn speak_in(&self, place: &Place, character: &str) {
        self.speak_as(if self.shares_characters(place) {
            character
        } else {
            ""
        });
    }

    /// What this device offers for new sessions.
    pub async fn options(&self) -> Result<Rc<Value>, String> {
        self.options_of(&Place::here()).await
    }

    /// What the device `place` offers for new sessions, as last read.
    pub async fn options_of(&self, place: &Place) -> Result<Rc<Value>, String> {
        match self.known_options(place) {
            Some(options) => Ok(options),
            None => self.read_options(place).await,
        }
    }

    pub fn known_options(&self, place: &Place) -> Option<Rc<Value>> {
        let options = self.options.borrow();
        let known = options.iter().find(|(known, _)| known == place);
        known.map(|(_, options)| Rc::clone(options))
    }

    /// Ask the device `place` what it offers for new sessions. Another ano
    /// may have been restarted with other settings since the last time.
    pub async fn read_options(&self, place: &Place) -> Result<Rc<Value>, String> {
        let read = Rc::new(api::get(&place.api("options")).await?);
        let mut options = self.options.borrow_mut();
        options.retain(|(known, _)| known != place);
        options.push((place.clone(), Rc::clone(&read)));
        Ok(read)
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

    /// Show session `status` (as the server describes it) and follow it.
    pub fn open_session(self: &Rc<Self>, status: &Value) {
        self.open_session_with(status, None);
    }

    fn open_session_with(self: &Rc<Self>, status: &Value, carried: Option<&chat::Carried>) {
        self.watch_left();
        self.next_view();
        if carried.is_none() {
            // Another conversation than the one talked in.
            #[cfg(target_os = "ios")]
            self.close_voice();
            self.content.clear();
        }
        let character = status["character"].as_str().unwrap_or_default();
        self.speak_in(&Place::of(status), character);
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
                let path = chat.path().to_string();
                if let Some(draft) = self.drafts.borrow_mut().remove(&path) {
                    chat.put_before(&draft);
                }
                *self.chat.borrow_mut() = Some(chat);
                #[cfg(target_os = "ios")]
                if let Some(voice) = self.voice() {
                    voice.show_partner();
                }
                self.offer_delete();
                self.show(Some(session_key(&path)));
                // A session just started is not in the sidebar yet.
                if !self
                    .all_sessions()
                    .iter()
                    .any(|session| session_path(session) == path)
                {
                    let app = Rc::clone(self);
                    self.spawn(async move { app.refresh_sidebar().await });
                }
            }
            Err(error) => self.show_setup(Some(Message::error(error.to_string()))),
        }
    }

    /// Let the toolbar delete only a session that is in view.
    fn offer_delete(&self) {
        #[cfg(target_arch = "wasm32")]
        if let Some(index) = TOOLBAR
            .iter()
            .position(|action| matches!(action, ToolbarAction::Delete))
        {
            let shown = self.chat.borrow().is_some() && self.settings.borrow().is_none();
            self.toolbar.set_item_enabled(index, shown);
        }
    }

    /// Whether the session shown runs a turn.
    pub fn set_running(self: &Rc<Self>, running: bool) {
        // A turn just ended may have named the session, or moved it up.
        if self.running.replace(running) && !running {
            let app = Rc::clone(self);
            self.spawn(async move { app.refresh_sidebar().await });
        }
    }

    /// Ask before deleting the session at `path`, then list the sessions again, and
    /// show another when it was the one shown.
    fn confirm_delete(self: &Rc<Self>, path: &str, running: bool) {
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
        let path = path.to_string();
        dialog.on_response(move |response| {
            if response != DialogResponse::Primary {
                return;
            }
            let (app, path) = (Rc::clone(&app), path.clone());
            app.clone().spawn(async move {
                match api::delete(&path).await {
                    Ok(reply) => {
                        app.forget_session(&path);
                        let left = left_behind(&reply);
                        match left.as_slice() {
                            [] => {}
                            [(title, text)] => app.tell(title, text),
                            // One dialog, as only one can show.
                            several => {
                                let text: Vec<_> = several
                                    .iter()
                                    .map(|(title, text)| format!("{title}\n{text}"))
                                    .collect();
                                app.tell(
                                    "削除しましたが、残ったものがあります",
                                    &text.join("\n\n"),
                                );
                            }
                        }
                    }
                    Err(error) => app.tell("削除できませんでした", &error),
                }
                // The session shown is gone: show the next one, or the form.
                let shown = app.chat().is_some_and(|chat| chat.path() == path);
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

/// What deleting a session left, as the server's `reply` says: what it is,
/// and more about it.
fn left_behind(reply: &Value) -> Vec<(&'static str, String)> {
    let history = reply["warning"]
        .as_str()
        .map(|warning| ("会話の履歴を消せていません", warning.to_string()));
    let worktree = reply["kept_worktree"].is_object().then(|| {
        let text = |field: &str| reply["kept_worktree"][field].as_str().unwrap_or_default();
        (
            "ブランチの作業フォルダを残しました",
            format!("{}\n{}", text("reason"), text("path")),
        )
    });
    history.into_iter().chain(worktree).collect()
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
    let path = session_path(session);
    let opened = session.clone();
    let entry = Entry::new(session_key(&path), title, move |app| {
        app.open_session(&opened)
    });
    let entry = match (doing, character) {
        (Some(doing), Some(name)) => entry.detail(format!("{name} · {doing}")),
        (Some(doing), None) => entry.detail(doing),
        (None, Some(name)) => entry.detail(name),
        (None, None) => entry,
    };
    entry.action("削除", move |app| app.confirm_delete(&path, running))
}

/// Stands over the sessions of the device `place` while it cannot be reached:
/// choosing it tries again.
fn lost_entry(place: &Place) -> Entry {
    let key = format!("lost:{}", place.api(""));
    let place = place.clone();
    Entry::new(key, "接続できません", move |app| {
        let (app, place) = (Rc::clone(app), place.clone());
        app.clone().spawn(async move {
            app.list_remote(&place).await;
            // What is shown stays, and so does the mark on it.
            app.mark_sidebar();
            let problem = app
                .remotes()
                .iter()
                .find(|remote| remote.place == place)
                .and_then(|remote| remote.problem.clone());
            if let Some(problem) = problem {
                app.tell("接続できません", &problem);
            }
        });
    })
    .detail("選ぶと、接続し直します")
    .icon(naui::ToolbarIcon::Warning)
}

/// The folder the user chose for `session`, not where another branch of it is
/// checked out.
fn chosen_folder(session: &Value) -> Option<&str> {
    session["worktree"]["folder"]
        .as_str()
        .or(session["workspace"].as_str())
}

/// The folder the ano that offers `options` started in; empty when it has not
/// said.
pub fn default_folder(options: &Value) -> String {
    options["default_workspace"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// Whether the ano that offers `options` lets sessions work in `path`, as far
/// as is known: it may be limited to a folder and those in it.
pub fn may_work_in(options: &Value, path: &str) -> bool {
    let Some(root) = options["workspace_root"].as_str() else {
        return true;
    };
    // A whole drive ends in the separator itself.
    path.strip_prefix(root.trim_end_matches(['/', '\\']))
        // The device may be one with Windows.
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '\\']))
}

/// The one of `sessions` used last.
fn last_used(sessions: &[Value]) -> Option<&Value> {
    sessions
        .iter()
        .max_by_key(|session| session["updated_at_unix"].as_u64())
}

/// What the sidebar shows of `session`.
fn shown_of(session: &Value) -> [Value; 5] {
    ["id", "title", "running", "waiting_approval", "character"].map(|key| session[key].clone())
}

/// The last part of `path`, the folder's own name.
pub fn folder_name(path: &str) -> &str {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(path)
}
