//! An open session: the timeline of its events, the composer, and its plan,
//! usage, and settings beside them.

use crate::{
    api,
    app::App,
    devices::{session_path, Place},
    events::EventStream,
    platform,
    timeline::{self, one_line, pretty},
    voice_tags::{hidden, hidden_so_far},
};
use naui::{
    Align, Button, ButtonRole, DialogButtons, DialogResponse, EventResponse, Expander, GridCell,
    Key, KeyEvent, Label, Orientation, Padding, Scroll, ScrollPolicy, Sizing, Stack, TextArea,
    TextColor, TextStyle, Timer, Track, Widget,
};
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    rc::{Rc, Weak},
    time::Duration,
};

/// Within this distance of the timeline's end, new content keeps the end in
/// view.
const FOLLOW_DISTANCE: f64 = 120.0;

pub struct Chat {
    app: Weak<App>,
    path: String,
    view: Stack,
    /// The preset the conversation continues with, under the composer.
    preset: naui::ComboBox,
    /// Holds the session's settings beside the timeline.
    info_box: Stack,
    /// What the server offers, once read: the presets.
    options: RefCell<Option<Rc<Value>>>,
    /// A change of preset is under way.
    choosing: Cell<bool>,
    scroll: Scroll,
    timeline: Stack,
    prompt: TextArea,
    /// The prompt's number: see [`crate::device::on_dictated`].
    #[cfg(target_os = "ios")]
    number: u64,
    /// The row that holds the prompt.
    composer: Stack,
    plan: Stack,
    usage: Label,
    /// The message being generated.
    live: RefCell<Option<Live>>,
    /// The work log since the last message: thinking, tool calls, and
    /// decisions, folded into one row.
    work: RefCell<Option<Work>>,
    /// The thinking being streamed, in the work log.
    thought: RefCell<Option<Thought>>,
    /// Approval requests that wait for an answer, by id.
    approvals: RefCell<HashMap<String, Approval>>,
    running: Cell<bool>,
    /// What the user sent that the server has not taken yet, oldest first,
    /// each with whether its reply is read aloud.
    outbox: RefCell<VecDeque<(String, bool)>>,
    /// Messages sent from here whose turn or place in one has not come.
    awaited: Cell<usize>,
    /// Those of `awaited` that come only after the messages the page starts
    /// over with.
    awaited_after: Cell<usize>,
    /// Messages that wait for the running turn, by id, below the timeline.
    waiting: RefCell<Vec<(String, Label)>>,
    waiting_box: Stack,
    /// Says at the end of the timeline that a turn runs.
    activity: Stack,
    /// What the model is doing, in `activity`.
    doing: Label,
    /// Stops the running turn; shown beside the send button while one runs.
    stop: Button,
    /// A message was sent and its turn has not started yet.
    sending: Cell<bool>,
    /// Stopping the turn was asked and it has not finished yet.
    cancelling: Cell<bool>,
    /// The reply to the message sent from here is read aloud (in the iOS
    /// app, when it reads replies).
    speaking: Cell<bool>,
    /// Sends what was dictated into the composer.
    #[cfg(target_os = "ios")]
    dictated: RefCell<Option<crate::host::Subscription>>,
    stream: RefCell<Option<EventStream>>,
    /// The turns the conversation can go back to before, oldest first.
    turns: RefCell<Vec<Turn>>,
    /// The replies, oldest first.
    replies: RefCell<Vec<Reply>>,
    /// Going back or branching off is under way.
    changing: Cell<bool>,
    /// Where the session runs.
    place: Place,
    /// The id of the character it is with.
    #[cfg(target_os = "ios")]
    character: String,
    /// Says that the device it runs on cannot be reached, in its box.
    lost: (Stack, Label),
    /// Its preset when it was opened.
    opened_with: String,
    /// The name of the character the conversation is with, over each of
    /// its replies; `None` when there are no characters.
    speaker: Option<String>,
}

/// A turn in the timeline.
struct Turn {
    id: String,
    /// Where its message is in the timeline.
    index: usize,
    /// What can be done with the message.
    buttons: Vec<Button>,
}

/// A reply in the timeline.
struct Reply {
    /// How long the timeline was with it at the end.
    end: usize,
    bubble: Stack,
    /// With the tags for the voice, which the reader does not see.
    text: String,
    /// What can be done with it, at the end of its bubble; only the latest
    /// reply shows all of it.
    actions: Option<Stack>,
    copy: Option<Button>,
    /// Keeps the button that reads it aloud showing whether it does. That
    /// button stays when a later reply comes.
    #[cfg(target_os = "ios")]
    speak_watch: Option<crate::host::Subscription>,
    /// Those of `actions` that change the conversation.
    buttons: Vec<Button>,
}

impl Reply {
    /// A later reply comes: leave only what still serves this one.
    fn leave_latest(&mut self) {
        #[cfg(target_os = "ios")]
        let keeps = self.speak_watch.is_some();
        #[cfg(not(target_os = "ios"))]
        let keeps = false;
        if keeps {
            for button in self.copy.iter().chain(&self.buttons) {
                button.set_visible(false);
            }
        } else if let Some(actions) = &self.actions {
            actions.set_visible(false);
        }
        self.buttons.clear();
    }
}

struct Live {
    bubble: Stack,
    label: Label,
    text: String,
}

struct Work {
    expander: Expander,
    body: Stack,
    entries: usize,
}

struct Thought {
    expander: Expander,
    label: Label,
    text: String,
}

struct Approval {
    frame: naui::Group,
    card: Stack,
    buttons: Stack,
    allow: Button,
    deny: Button,
}

/// Tell the voice page, while it is open over `chat`.
#[cfg(target_os = "ios")]
fn tell_voice(chat: &Chat, f: impl FnOnce(&Rc<crate::voice::Voice>)) {
    let app = chat.app.upgrade();
    if let Some(voice) = app.and_then(|app| app.voice()) {
        f(&voice);
    }
}

impl Chat {
    /// Build the view of session `status` and follow its events.
    /// `carried` is the composer's text area of the view shown before, to go
    /// on with: see [`Chat::take_carried`].
    pub fn open(
        app: &Rc<App>,
        status: &Value,
        carried: Option<&Carried>,
    ) -> naui::Result<Rc<Self>> {
        let ui = &app.ui;
        let place = Place::of(status);

        let timeline = ui.stack(Orientation::Vertical)?;
        timeline.set_spacing(10.0);
        timeline.set_padding(Padding::symmetric(20.0, 24.0));
        timeline.set_sizing(Sizing::fill_width());
        timeline.set_align(Align::Fill);
        let scroll = ui.scroll()?;
        scroll.set_policy(ScrollPolicy::Never, ScrollPolicy::Auto);
        scroll.set_sizing(Sizing::fill());
        let waiting_box = ui.stack(Orientation::Vertical)?;
        waiting_box.set_spacing(4.0);
        waiting_box.set_padding(Padding::symmetric(0.0, 24.0));
        waiting_box.set_sizing(Sizing::fill_width());
        waiting_box.set_align(Align::Fill);
        waiting_box.set_visible(false);
        let activity = ui.stack(Orientation::Horizontal)?;
        activity.set_spacing(10.0);
        activity.set_padding(Padding {
            top: 0.0,
            bottom: 20.0,
            start: 24.0,
            end: 24.0,
        });
        activity.set_align(Align::Center);
        activity.set_visible(false);
        let busy = ui.progress_bar()?;
        busy.set_indeterminate(true);
        // iOS shows a spinner in the middle of it, not a bar.
        let width = if platform::IOS { 20.0 } else { 64.0 };
        busy.set_sizing(Sizing::new().width(naui::Length::Fixed(width)));
        busy.set_accessible_label(Some("実行中"));
        let doing = ui.label("")?;
        doing.set_color(TextColor::Secondary);
        activity.append(&busy);
        activity.append(&doing);
        // These stay below what is said, whatever joins that meanwhile.
        let conversation = ui.stack(Orientation::Vertical)?;
        conversation.set_sizing(Sizing::fill_width());
        conversation.set_align(Align::Fill);
        conversation.append(&timeline);
        conversation.append(&activity);
        conversation.append(&waiting_box);
        scroll.set_child(&conversation);

        let (prompt, send, composer) = composer(app, carried)?;
        #[cfg(target_os = "ios")]
        let number = carried.map_or_else(crate::device::next_composer, |carried| carried.composer);
        // The preset changes between turns; the folder stays.
        let preset = ui.combo_box()?;
        preset.set_enabled(false);
        let folder = ui.label(&folder_and_branch(status))?;
        folder.set_color(TextColor::Secondary);
        folder.set_sizing(Sizing::fill_width());
        folder.set_tooltip(status["workspace"].as_str());
        let choices = choice_row(app)?;
        choices.append(&preset);
        choices.append(&folder);
        let stop = icon_button(app, naui::ToolbarIcon::Stop, "停止")?;
        // It cuts the turn off, and stands beside the send button.
        stop.set_role(ButtonRole::Destructive);
        stop.set_tooltip(Some(
            "実行中のターンを止めます（入力欄で Esc でも止まります）",
        ));
        stop.set_visible(false);
        choices.append(&stop);
        choices.append(&send);

        let main = ui.stack(Orientation::Vertical)?;
        main.set_sizing(Sizing::fill());
        main.set_align(Align::Fill);
        main.append(&scroll);
        main.append(&ui.separator(Orientation::Horizontal)?);
        // Over the composer, wherever the reader is in the conversation.
        let lost = ui.label("")?;
        lost.set_color(TextColor::Danger);
        lost.set_wrap(true);
        let lost_box = ui.stack(Orientation::Vertical)?;
        lost_box.set_align(Align::Fill);
        lost_box.set_padding(Padding {
            top: 12.0,
            bottom: 0.0,
            start: SIDE,
            end: SIDE,
        });
        lost_box.append(&lost);
        lost_box.set_visible(false);
        main.append(&lost_box);
        let lost = (lost_box, lost);
        main.append(&composer);
        main.append(&choices);

        let plan = ui.stack(Orientation::Vertical)?;
        plan.set_spacing(4.0);
        plan.set_align(Align::Fill);
        let usage = ui.label("—")?;
        usage.set_wrap(true);
        usage.set_selectable(true);
        let side = ui.stack(Orientation::Vertical)?;
        side.set_spacing(8.0);
        side.set_padding(Padding::symmetric(14.0, 16.0));
        side.set_sizing(Sizing::fill_width());
        side.set_align(Align::Fill);
        side.append(&heading(app, "計画")?);
        side.append(&plan);
        side.append(&heading(app, "使用量")?);
        side.append(&usage);
        side.append(&heading(app, "セッション")?);
        let info_box = ui.stack(Orientation::Vertical)?;
        info_box.set_align(Align::Fill);
        info_box.append(&info(app, status)?);
        side.append(&info_box);
        let side_scroll = ui.scroll()?;
        side_scroll.set_policy(ScrollPolicy::Never, ScrollPolicy::Auto);
        side_scroll.set_sizing(Sizing::fill_height().width(naui::Length::Fixed(300.0)));
        side_scroll.set_child(&side);
        let divider = ui.separator(Orientation::Vertical)?;

        let view = ui.stack(Orientation::Horizontal)?;
        view.set_sizing(Sizing::fill());
        view.append(&main);
        view.append(&divider);
        view.append(&side_scroll);
        narrow_side(app, &divider, &side_scroll)?;

        let chat = Rc::new(Self {
            app: Rc::downgrade(app),
            path: session_path(status),
            view,
            scroll,
            timeline,
            prompt: prompt.clone(),
            #[cfg(target_os = "ios")]
            number,
            composer: composer.clone(),
            preset: preset.clone(),
            info_box,
            options: RefCell::new(None),
            choosing: Cell::new(false),
            plan,
            usage,
            live: RefCell::new(None),
            work: RefCell::new(None),
            thought: RefCell::new(None),
            approvals: RefCell::new(HashMap::new()),
            running: Cell::new(false),
            outbox: RefCell::new(VecDeque::new()),
            awaited: Cell::new(0),
            awaited_after: Cell::new(0),
            waiting: RefCell::new(Vec::new()),
            waiting_box: waiting_box.clone(),
            activity,
            doing,
            stop: stop.clone(),
            sending: Cell::new(false),
            cancelling: Cell::new(false),
            speaking: Cell::new(false),
            #[cfg(target_os = "ios")]
            dictated: RefCell::new(None),
            stream: RefCell::new(None),
            turns: RefCell::new(Vec::new()),
            replies: RefCell::new(Vec::new()),
            changing: Cell::new(false),
            // The characters of another device are not known here.
            speaker: place
                .is_here()
                .then(|| {
                    crate::character::name_of(
                        &app.home_value(),
                        status["character"].as_str().unwrap_or_default(),
                    )
                })
                .flatten(),
            place,
            #[cfg(target_os = "ios")]
            character: status["character"].as_str().unwrap_or_default().to_string(),
            lost,
            opened_with: status["preset"]
                .as_str()
                .unwrap_or(DEFAULT_PRESET)
                .to_string(),
        });
        chat.render_plan(&status["plan"]);
        chat.usage.set_text(&timeline::usage(&status["usage"]));
        chat.set_running(status["running"] == true);
        chat.fill_presets();

        let weak = Rc::downgrade(&chat);
        send.on_click({
            let weak = weak.clone();
            move || {
                if let Some(chat) = weak.upgrade() {
                    chat.submit();
                }
            }
        });
        stop.on_click({
            let weak = weak.clone();
            move || {
                if let Some(chat) = weak.upgrade() {
                    chat.cancel();
                }
            }
        });
        #[cfg(target_os = "ios")]
        {
            let weak = weak.clone();
            *chat.dictated.borrow_mut() =
                Some(crate::device::on_dictated(&prompt, number, move |text| {
                    if let Some(chat) = weak.upgrade() {
                        chat.send_text(text);
                    }
                }));
        }
        // Enter sends and Shift+Enter breaks the line; Esc stops the turn.
        // naui does not pass on the keys of an IME conversion, so Enter that
        // confirms one stays with the IME.
        // A phone's keyboard has no Shift+Enter: Return breaks the line.
        if !platform::IOS {
            prompt.on_key_down({
                let weak = weak.clone();
                move |event: &KeyEvent| {
                    let Some(chat) = weak.upgrade() else {
                        return EventResponse::Continue;
                    };
                    match event.key {
                        Key::Enter if !event.modifiers.shift => chat.submit(),
                        Key::Escape if chat.running.get() => chat.cancel(),
                        _ => return EventResponse::Continue,
                    }
                    EventResponse::Handled
                }
            });
        }
        let stream = EventStream::open(
            &app.ui.tasks(),
            &chat.path,
            {
                let weak = weak.clone();
                move |event| {
                    if let Some(chat) = weak.upgrade() {
                        chat.handle(&event);
                    }
                }
            },
            {
                let (app, path) = (chat.app.clone(), chat.path.clone());
                move || {
                    // The session or the server is gone: show what is there now.
                    if let Some(app) = app.upgrade() {
                        app.forget_session(&path);
                        let resumed = Rc::clone(&app);
                        app.spawn(async move { resumed.resume().await });
                    }
                }
            },
        );
        *chat.stream.borrow_mut() = stream;
        Ok(chat)
    }

    /// Stop reading the reply aloud.
    fn stop_speaking(&self) {
        if self.speaking.replace(false) {
            #[cfg(target_os = "ios")]
            crate::device::stop_speaking();
        }
    }

    pub fn view(&self) -> &Stack {
        &self.view
    }

    /// Move the carried text area here from the view shown before, while both
    /// are in the page. Taken out of the page in between, it would lose the
    /// keyboard, and what the user dictates would stop.
    pub fn take_carried(&self) {
        self.composer.append(&self.prompt);
    }

    /// Put the cursor in the composer, once the view is in the page.
    pub fn focus(&self) {
        self.prompt.request_focus();
    }

    /// The session's path in the API, which tells it apart from all others.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// A turn runs, or its message is on the way.
    pub fn is_running(&self) -> bool {
        self.running.get() || self.sending.get()
    }

    /// Something said here is still to be answered, or is being answered.
    #[cfg(target_os = "ios")]
    pub fn is_busy(&self) -> bool {
        self.is_running() || self.awaited.get() + self.awaited_after.get() > 0
    }

    #[cfg(target_os = "ios")]
    pub fn character(&self) -> &str {
        &self.character
    }

    /// Where the session runs.
    #[cfg(target_os = "ios")]
    pub fn place(&self) -> &Place {
        &self.place
    }

    /// An approval waits for the user.
    #[cfg(target_os = "ios")]
    pub fn needs_answer(&self) -> bool {
        !self.approvals.borrow().is_empty()
    }

    fn set_running(&self, running: bool) {
        self.running.set(running);
        if !running {
            self.cancelling.set(false);
        }
        self.preset
            .set_enabled(!running && !self.choosing.get() && self.options.borrow().is_some());
        self.enable_changes();
        let following = self.following();
        self.doing.set_text("実行中…");
        self.activity.set_visible(running);
        self.stop.set_visible(running);
        if following {
            self.scroll.scroll_to_end();
        }
        if let Some(app) = self.app.upgrade() {
            app.set_running(running);
        }
    }

    /// Put `text`, which was not sent yet, in the composer.
    pub fn compose(&self, text: &str) {
        self.prompt.set_text(text);
    }

    /// Fill the preset choice with what the server offers, selecting the
    /// session's, and switch presets as the user chooses.
    fn fill_presets(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let weak = Rc::downgrade(self);
        let (current, place) = (self.opened_with.clone(), self.place.clone());
        app.clone().spawn(async move {
            let Ok(options) = app.options_of(&place).await else {
                return;
            };
            let Some(chat) = weak.upgrade() else {
                return;
            };
            let names = preset_names(&options);
            chat.preset.set_items(&choice_labels(&options));
            if let Some(index) = names.iter().position(|name| *name == current) {
                chat.preset.set_selected(index);
            }
            *chat.options.borrow_mut() = Some(options);
            chat.preset.set_enabled(!chat.running.get());
            chat.preset.on_select({
                let weak = weak.clone();
                move |index| {
                    if let Some(chat) = weak.upgrade() {
                        chat.choose_preset(index);
                    }
                }
            });
        });
    }

    /// Continue the conversation with the preset at `index`.
    fn choose_preset(self: &Rc<Self>, index: usize) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let Some(options) = self.options.borrow().clone() else {
            return;
        };
        let name = preset_name(&options, Some(index));
        self.choosing.set(true);
        self.preset.set_enabled(false);
        let chat = Rc::clone(self);
        app.clone().spawn(async move {
            let path = format!("{}/preset", chat.path);
            match api::post(&path, &json!({ "preset": name })).await {
                Ok(status) => {
                    let status = chat.place.mark(status);
                    app.remember_preset(&chat.place, &name);
                    chat.info_box.clear();
                    if let Ok(grid) = info(&app, &status) {
                        chat.info_box.append(&grid);
                    }
                }
                Err(error) => {
                    // Show the preset the conversation still has.
                    if let Ok(status) = api::get(&chat.path).await {
                        let current = status["preset"].as_str().unwrap_or(DEFAULT_PRESET);
                        if let Some(index) = preset_names(&options)
                            .iter()
                            .position(|name| name == current)
                        {
                            chat.preset.set_selected(index);
                        }
                    }
                    chat.notice(
                        &format!("モデルを変えられませんでした: {error}"),
                        TextColor::Danger,
                    );
                }
            }
            chat.choosing.set(false);
            chat.preset.set_enabled(!chat.running.get());
        });
    }

    /// Send the composer's text. While a turn runs the server gives it to
    /// the agent between two of its steps, or starts the next turn with it.
    fn submit(self: &Rc<Self>) {
        let text = self.prompt.text();
        if text.trim().is_empty() {
            return;
        }
        // Emptied now, not once it arrived: what is typed from here on is
        // the next message.
        self.set_prompt("");
        self.send_text(&text);
    }

    /// Send `text`, leaving the composer as it is.
    pub fn send_text(self: &Rc<Self>, text: &str) {
        self.stop_speaking();
        // When replies are read aloud, ask for one that sounds right spoken.
        #[cfg(target_os = "ios")]
        let spoken = crate::device::reads_replies();
        #[cfg(not(target_os = "ios"))]
        let spoken = false;
        self.outbox
            .borrow_mut()
            .push_back((text.to_string(), spoken));
        // Where it appears, and that a turn runs, wherever the reader was.
        self.scroll.scroll_to_end();
        self.post_messages();
    }

    /// Post the outbox, one message at a time, so they arrive in order.
    fn post_messages(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        if self.sending.replace(true) {
            return;
        }
        self.enable_changes();
        let chat = Rc::clone(self);
        app.spawn(async move {
            let path = format!("{}/messages", chat.path);
            loop {
                let next = chat.outbox.borrow_mut().pop_front();
                let Some((text, spoken)) = next else { break };
                chat.awaited.set(chat.awaited.get() + 1);
                let body = json!({ "text": text, "spoken": spoken });
                if let Err(error) = api::post(&path, &body).await {
                    chat.settle();
                    chat.notice(&format!("送信できませんでした: {error}"), TextColor::Danger);
                    chat.take_back(text);
                    break;
                }
            }
            chat.sending.set(false);
            chat.enable_changes();
            #[cfg(target_os = "ios")]
            tell_voice(&chat, |voice| voice.follow());
        });
    }

    fn set_prompt(&self, text: &str) {
        #[cfg(target_os = "ios")]
        crate::device::set_prompt(&self.prompt, self.number, text);
        #[cfg(not(target_os = "ios"))]
        self.prompt.set_text(text);
    }

    /// Put `text`, which was not sent, and what was to follow it back in the
    /// composer, before what was typed since.
    fn take_back(&self, text: String) {
        let mut lines = vec![text];
        lines.extend(self.outbox.borrow_mut().drain(..).map(|(text, _)| text));
        self.put_before(&lines.join("\n"));
    }

    /// Put `text` in the composer, before what was typed there.
    pub fn put_before(&self, text: &str) {
        let typed = self.prompt.text();
        let mut lines = vec![text, &typed];
        lines.retain(|line| !line.is_empty());
        self.set_prompt(&lines.join("\n"));
    }

    /// One message has come to its place. False when none was sent from
    /// here.
    fn settle(&self) -> bool {
        let awaited = self.awaited.get();
        self.awaited.set(awaited.saturating_sub(1));
        awaited > 0
    }

    /// Show that `text` waits for the running turn.
    fn show_waiting(&self, app: &App, id: &str, text: &str) {
        const SHOWN: usize = 80;
        let mut shown = text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(SHOWN + 1)
            .collect::<String>();
        if shown.chars().count() > SHOWN {
            shown.pop();
            shown.push('…');
        }
        let following = self.following();
        if let Ok(label) = line(app, &format!("送信待ち: {shown}"), TextColor::Secondary) {
            self.waiting_box.append(&label);
            self.waiting_box.set_visible(true);
            self.waiting.borrow_mut().push((id.to_string(), label));
        }
        if following {
            self.scroll.scroll_to_end();
        }
    }

    fn stop_waiting(&self, id: &str) {
        let mut waiting = self.waiting.borrow_mut();
        if let Some(index) = waiting.iter().position(|(waits, _)| waits == id) {
            self.waiting_box.remove(index);
            waiting.remove(index);
        }
        self.waiting_box.set_visible(!waiting.is_empty());
    }

    /// Nothing waits any more: the page missed what became of it.
    fn forget_waiting(&self) {
        let waited = self.waiting.borrow_mut().drain(..).count();
        self.awaited.set(self.awaited.get().saturating_sub(waited));
        self.waiting_box.clear();
        self.waiting_box.set_visible(false);
    }

    /// Stop the running turn, unless it is not running or already stopping.
    pub fn cancel(self: &Rc<Self>) {
        if !self.running.get() || self.cancelling.get() {
            return;
        }
        let Some(app) = self.app.upgrade() else {
            return;
        };
        self.cancelling.set(true);
        self.stop_speaking();
        let chat = Rc::clone(self);
        app.spawn(async move {
            let path = format!("{}/cancel", chat.path);
            match api::post(&path, &Value::Null).await {
                Ok(reply) if reply["cancelled"] == true => {}
                // The turn had already ended, and its `turn_finished` may
                // not have come yet: take the state from the server.
                Ok(_) => {
                    chat.cancelling.set(false);
                    if let Ok(status) = api::get(&chat.path).await {
                        chat.set_running(status["running"] == true);
                    }
                }
                Err(error) => {
                    chat.cancelling.set(false);
                    chat.notice(&format!("停止できませんでした: {error}"), TextColor::Danger);
                }
            }
        });
    }

    /// Whether the reader is at (or near) the end of the timeline, so new
    /// content should keep it there.
    fn following(&self) -> bool {
        self.scroll.metrics().distance_to_end() < FOLLOW_DISTANCE
    }

    /// Add `widget` to the timeline, keeping the end in view when the reader
    /// was there.
    fn append(&self, widget: &dyn Widget) {
        let following = self.following();
        self.timeline.append(widget);
        if following {
            self.scroll.scroll_to_end();
        }
    }

    /// Add `widget` to the work log, which starts after the last message.
    fn add_work(&self, app: &App, widget: &dyn Widget) {
        let following = self.following();
        let mut work = self.work.borrow_mut();
        if work.is_none() {
            let (Ok(expander), Ok(body)) = (
                app.ui.expander("作業ログ"),
                app.ui.stack(Orientation::Vertical),
            ) else {
                return;
            };
            body.set_spacing(6.0);
            body.set_align(Align::Fill);
            body.set_sizing(Sizing::fill_width());
            expander.set_child(&body);
            expander.set_sizing(Sizing::fill_width());
            self.timeline.append(&expander);
            *work = Some(Work {
                expander,
                body,
                entries: 0,
            });
        }
        let Some(work) = work.as_mut() else { return };
        work.body.append(widget);
        work.entries += 1;
        work.expander
            .set_text(&format!("作業ログ（{}件）", work.entries));
        if following {
            self.scroll.scroll_to_end();
        }
    }

    /// What follows starts a new work log.
    fn end_work(&self) {
        self.work.borrow_mut().take();
        self.thought.borrow_mut().take();
    }

    /// A line of text in the work log.
    fn work_notice(&self, app: &App, text: &str, color: TextColor) {
        if let Ok(label) = line(app, text, color) {
            self.add_work(app, &label);
        }
    }

    /// Show streamed thinking, added to or replacing what came so far.
    fn stream_thought(&self, app: &App, text: &str, append: bool) {
        if self.thought.borrow().is_none() {
            let (Ok(expander), Ok(label)) = (app.ui.expander("思考中…"), app.ui.label(""))
            else {
                return;
            };
            label.set_wrap(true);
            label.set_selectable(true);
            label.set_color(TextColor::Secondary);
            let Ok(capped) = capped(app, &label) else {
                return;
            };
            expander.set_child(&capped);
            expander.set_sizing(Sizing::fill_width());
            self.add_work(app, &expander);
            *self.thought.borrow_mut() = Some(Thought {
                expander,
                label,
                text: String::new(),
            });
        }
        let mut thought = self.thought.borrow_mut();
        let Some(thought) = thought.as_mut() else {
            return;
        };
        if !append {
            thought.text.clear();
        }
        thought.text.push_str(text);
        let following = self.following();
        thought.label.set_text(&thought.text);
        if following {
            self.scroll.scroll_to_end();
        }
    }

    /// The thinking as kept: it completes the streamed one, if any.
    fn show_thought(&self, app: &App, text: &str) {
        if self.thought.borrow().is_none() {
            self.stream_thought(app, text, false);
        }
        if let Some(thought) = self.thought.borrow_mut().take() {
            thought.label.set_text(text);
            thought.expander.set_text("思考");
        }
    }

    /// A line of text in the timeline.
    pub fn notice(&self, text: &str, color: TextColor) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        if let Ok(label) = line(&app, text, color) {
            self.append(&label);
        }
        #[cfg(target_os = "ios")]
        if color == TextColor::Danger {
            tell_voice(self, |voice| voice.report(text));
        }
    }

    fn handle(self: &Rc<Self>, event: &Value) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let text = event["text"].as_str().unwrap_or_default();
        match event["type"].as_str().unwrap_or_default() {
            "user_message" => {
                self.live.borrow_mut().take();
                self.end_work();
                if let Some(id) = event["queued"].as_str() {
                    self.stop_waiting(id);
                }
                // The message sent from here: read its reply aloud.
                if self.settle() {
                    #[cfg(target_os = "ios")]
                    {
                        self.speaking.set(true);
                        crate::device::begin_reply();
                    }
                }
                if let Ok(message) = user_message(&app, text, event["from"].as_str()) {
                    if let Some(turn) = event["turn"].as_str() {
                        self.add_turn(&app, turn, &message);
                    }
                    self.append(&message);
                }
            }
            "message_queued" => {
                self.show_waiting(&app, event["id"].as_str().unwrap_or_default(), text)
            }
            "message_dropped" => {
                self.stop_waiting(event["id"].as_str().unwrap_or_default());
                self.settle();
                self.notice(
                    &format!("送らずに取り消しました: {text}"),
                    TextColor::Secondary,
                );
            }
            "turn_started" => self.set_running(true),
            "rewound" => {
                self.drop_turn(&app, event["turn"].as_str().unwrap_or_default());
                self.render_plan(&event["plan"]);
                // It happens between turns. A page that was disconnected
                // when the last one ended does not hear of that otherwise.
                self.stop_speaking();
                self.forget_waiting();
                self.set_running(false);
                self.awaited
                    .set(self.awaited.get() + self.awaited_after.take());
            }
            // The events that follow are all those the server kept, or what
            // was said before a turn that was taken back, up to `rewound`.
            "reset" => {
                self.timeline.clear();
                self.turns.borrow_mut().clear();
                self.replies.borrow_mut().clear();
                self.live.borrow_mut().take();
                self.end_work();
                self.approvals.borrow_mut().clear();
                self.cancelling.set(false);
                self.forget_waiting();
                let awaited = self.awaited.take();
                // The events that would settle a sent message may be among
                // those dropped.
                let truncated = event["truncated"] == true;
                let progress = &event["progress"];
                let connected = progress.is_object();
                self.awaited_after
                    .set(if truncated || connected { 0 } else { awaited });
                // Connected again, maybe to a server that was restarted and
                // ended the turn: how it is now, which the events that follow
                // lead to.
                if connected {
                    let running = progress["running"] == true;
                    if !running {
                        self.stop_speaking();
                    }
                    self.set_running(running);
                    self.render_plan(&progress["plan"]);
                    self.usage.set_text(&timeline::usage(&progress["usage"]));
                }
                if truncated {
                    self.notice(
                        "古いイベントは保持の上限を超えたため表示されません。",
                        TextColor::Secondary,
                    );
                }
            }
            "delta" => {
                self.doing.set_text("実行中…");
                self.stream_text(&app, text, true);
            }
            "partial" => self.stream_text(&app, text, false),
            "reasoning" => {
                self.doing.set_text("考え中…");
                self.stream_thought(&app, text, true);
            }
            "reasoning_partial" => self.stream_thought(&app, text, false),
            "thinking" => self.show_thought(&app, text),
            "message" => self.show_message(&app, text),
            "agent" => self.agent_event(&app, &event["event"]),
            "approval_requested" => self.ask_approval(&app, event),
            "approval_resolved" => self.resolve_approval(
                &app,
                event["id"].as_str().unwrap_or_default(),
                event["approved"] == true,
            ),
            "turn_finished" => self.finish_turn(event),
            // The device it runs on cannot be reached from this one, or can
            // be again. The session itself goes on there.
            "device_unreachable" => {
                self.lost.1.set_text(&format!(
                    "{} に接続できません。つながると、続きを表示します。",
                    self.place.name()
                ));
                let error = event["error"].as_str();
                self.lost.1.set_tooltip(error);
                self.lost.0.set_visible(true);
                app.note_reach(&self.place, Some(error.unwrap_or_default()));
            }
            "device_reachable" => {
                app.note_reach(&self.place, None);
                if self.lost.0.is_visible() {
                    self.lost.0.set_visible(false);
                    if self.options.borrow().is_none() {
                        self.fill_presets();
                    }
                }
            }
            "closed" => {
                // Replacing the view drops this stream, which must not
                // happen inside its own callback.
                app.forget_session(&self.path);
                let app = Rc::clone(&app);
                app.clone().spawn(async move { app.resume().await });
            }
            _ => {}
        }
        #[cfg(target_os = "ios")]
        tell_voice(self, |voice| voice.follow());
    }

    /// Show streamed `text`, added to or replacing what came so far.
    fn stream_text(&self, app: &App, text: &str, append: bool) {
        self.stream_text_shown(app, text, append);
        #[cfg(target_os = "ios")]
        if let Some(live) = self.live.borrow().as_ref() {
            tell_voice(self, |voice| voice.show_reply(&hidden_so_far(&live.text)));
        }
        #[cfg(target_os = "ios")]
        if self.speaking.get() {
            if let Some(live) = self.live.borrow().as_ref() {
                crate::device::reply(&live.text, false);
            }
        }
    }

    fn stream_text_shown(&self, app: &App, text: &str, append: bool) {
        let mut live = self.live.borrow_mut();
        if live.is_none() {
            self.end_work();
            let (Ok(bubble), Ok(label)) = (self.reply(app), app.ui.label("")) else {
                return;
            };
            label.set_wrap(true);
            label.set_selectable(true);
            bubble.append(&label);
            self.append(&bubble);
            *live = Some(Live {
                bubble,
                label,
                text: String::new(),
            });
        }
        let Some(live) = live.as_mut() else { return };
        if !append {
            live.text.clear();
        }
        live.text.push_str(text);
        let following = self.following();
        live.label.set_text(&hidden_so_far(&live.text));
        if following {
            self.scroll.scroll_to_end();
        }
    }

    /// A reply's bubble, under the name of who says it.
    fn reply(&self, app: &App) -> naui::Result<Stack> {
        let bubble = bubble(app)?;
        self.sign(app, &bubble);
        Ok(bubble)
    }

    /// Put the name of the character the conversation is with at the top
    /// of `bubble`, as a message of someone in a chat app has.
    fn sign(&self, app: &App, bubble: &Stack) {
        let Some(name) = &self.speaker else { return };
        if let Ok(label) = app.ui.label(name) {
            label.set_style(TextStyle::Heading);
            label.set_color(TextColor::Accent);
            bubble.append(&label);
        }
    }

    /// A complete message, its Markdown `text` laid out, with a button that
    /// copies it; it takes the place of the streamed text.
    fn show_message(self: &Rc<Self>, app: &App, text: &str) {
        let shown = hidden(text);
        #[cfg(target_os = "ios")]
        tell_voice(self, |voice| voice.show_reply(&shown));
        #[cfg(target_os = "ios")]
        if self.speaking.get() {
            crate::device::reply(text, true);
        }
        self.end_work();
        let following = self.following();
        let bubble = match self.live.borrow_mut().take() {
            Some(live) => {
                live.bubble.clear();
                self.sign(app, &live.bubble);
                live.bubble
            }
            None => {
                let Ok(bubble) = self.reply(app) else {
                    return;
                };
                self.timeline.append(&bubble);
                bubble
            }
        };
        if let Ok(body) = app.ui.stack(Orientation::Vertical) {
            body.set_sizing(Sizing::fill_width());
            body.set_align(Align::Fill);
            platform::show_markdown(&app.ui, &body, &shown);
            bubble.append(&body);
        }
        if let Some(earlier) = self.replies.borrow_mut().last_mut() {
            earlier.leave_latest();
        }
        self.replies.borrow_mut().push(Reply {
            end: self.timeline.len(),
            bubble,
            text: text.to_string(),
            actions: None,
            copy: None,
            #[cfg(target_os = "ios")]
            speak_watch: None,
            buttons: Vec::new(),
        });
        self.show_reply_actions(app);
        if following {
            self.scroll.scroll_to_end();
        }
    }

    /// Show under the latest reply what can be done with it.
    fn show_reply_actions(self: &Rc<Self>, app: &App) {
        let mut replies = self.replies.borrow_mut();
        #[cfg(target_os = "ios")]
        let place = replies.len() as u64;
        let Some(reply) = replies.last_mut() else {
            return;
        };
        // The same when its button is built again, as after connecting again.
        #[cfg(target_os = "ios")]
        let number = self.number * 1_000_000 + place;
        // Built again, so the read-aloud button follows what is read.
        if reply.actions.take().is_some() {
            reply.bubble.remove(reply.bubble.len() - 1);
        }
        reply.buttons.clear();
        let Ok(row) = app.ui.stack(Orientation::Horizontal) else {
            return;
        };
        row.set_spacing(8.0);
        // The browser allows the clipboard only on https and this computer;
        // elsewhere the reader selects the text.
        if platform::can_copy() {
            if let Ok(copy) = copy_button(app, &hidden(&reply.text)) {
                row.append(&copy);
                reply.copy = Some(copy);
            }
        }
        #[cfg(target_os = "ios")]
        if let Ok((speak, watch)) = crate::device::speak_button(app, &reply.text, number) {
            row.append(&speak);
            reply.speak_watch = Some(watch);
        }
        let end = reply.end;
        // The turn it answers, unless it is from before turns had ids.
        let turn = self
            .turns
            .borrow()
            .iter()
            .rev()
            .find(|turn| turn.index < end)
            .map(|turn| turn.id.clone());
        if let Some(turn) = turn {
            let regenerate = self.change_button(app, REGENERATE, move |chat| {
                chat.go_back(turn.clone(), true);
            });
            if let Ok(regenerate) = regenerate {
                row.append(&regenerate);
                reply.buttons.push(regenerate);
            }
        }
        let fork = self.change_button(app, FORK, move |chat| {
            // Without a turn that came after it, such as one that failed.
            let next = chat
                .turns
                .borrow()
                .iter()
                .find(|turn| turn.index >= end)
                .map(|turn| turn.id.clone());
            chat.fork(next);
        });
        if let Ok(fork) = fork {
            row.append(&fork);
            reply.buttons.push(fork);
        }
        if !row.is_empty() {
            reply.bubble.append(&row);
            reply.actions = Some(row);
        }
    }

    /// Remember that `turn` starts with `message`, which is about to join the
    /// timeline, and put what can be done with it under it.
    fn add_turn(self: &Rc<Self>, app: &App, turn: &str, message: &Stack) {
        let build = || -> naui::Result<Vec<Button>> {
            let row = app.ui.stack(Orientation::Horizontal)?;
            row.set_spacing(8.0);
            let id = turn.to_string();
            let rewind = self.change_button(app, REWIND, {
                let id = id.clone();
                move |chat| chat.go_back(id.clone(), false)
            })?;
            let resend =
                self.change_button(app, RESEND, move |chat| chat.go_back(id.clone(), true))?;
            let buttons = vec![rewind, resend];
            for button in &buttons {
                row.append(button);
            }
            message.append(&row);
            Ok(buttons)
        };
        self.turns.borrow_mut().push(Turn {
            id: turn.to_string(),
            index: self.timeline.len(),
            buttons: build().unwrap_or_default(),
        });
    }

    /// A button that changes the conversation as `f` does, while no turn
    /// runs.
    fn change_button(
        self: &Rc<Self>,
        app: &App,
        look: Look,
        f: impl Fn(&Rc<Self>) + 'static,
    ) -> naui::Result<Button> {
        let button = app
            .ui
            .button(if look.icon.is_some() { "" } else { look.name })?;
        button.set_icon(look.icon);
        button.set_accessible_label(Some(look.name));
        button.set_tooltip(Some(look.tooltip));
        button.set_enabled(self.may_change());
        let weak = Rc::downgrade(self);
        button.on_click(move || {
            if let Some(chat) = weak.upgrade().filter(|chat| chat.may_change()) {
                f(&chat);
            }
        });
        Ok(button)
    }

    /// Whether the conversation can go back or branch off now.
    fn may_change(&self) -> bool {
        !self.is_running() && !self.changing.get()
    }

    /// Let the buttons that change the conversation be pressed only while
    /// they can.
    fn enable_changes(&self) {
        let enabled = self.may_change();
        for turn in self.turns.borrow().iter() {
            for button in &turn.buttons {
                button.set_enabled(enabled);
            }
        }
        for button in self
            .replies
            .borrow()
            .iter()
            .flat_map(|reply| &reply.buttons)
        {
            button.set_enabled(enabled);
        }
    }

    /// Go back to before `turn`: with `resend` to say the same again for
    /// another answer, and otherwise with what was said in the composer.
    /// Asks first when later turns would go too.
    fn go_back(self: &Rc<Self>, turn: String, resend: bool) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let last = self
            .turns
            .borrow()
            .last()
            .is_some_and(|last| last.id == turn);
        if last {
            self.rewind(turn, resend);
            return;
        }
        let (title, action) = if resend {
            ("ここから送り直しますか？", "送り直す")
        } else {
            ("ここまで巻き戻しますか？", "巻き戻す")
        };
        let Ok(dialog) = app.ui.dialog(title) else {
            return;
        };
        dialog.set_message(
            "この発言より後のやり取りも会話から消え、元に戻せません。残しておくには、先に最新の回答の「分岐」を使います。\n\nファイルの変更など、エージェントが済ませた操作は元に戻りません。",
        );
        dialog.set_buttons(DialogButtons::new().primary(action).cancel("キャンセル"));
        let weak = Rc::downgrade(self);
        dialog.on_response(move |response| {
            if response != DialogResponse::Primary {
                return;
            }
            if let Some(chat) = weak.upgrade().filter(|chat| chat.may_change()) {
                chat.rewind(turn.clone(), resend);
            }
        });
        dialog.open();
    }

    fn rewind(self: &Rc<Self>, turn: String, resend: bool) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        self.stop_speaking();
        self.changing.set(true);
        self.enable_changes();
        #[cfg(target_os = "ios")]
        let spoken = resend && crate::device::reads_replies();
        #[cfg(not(target_os = "ios"))]
        let spoken = false;
        if resend {
            // Its message comes back as one sent from here.
            self.awaited.set(self.awaited.get() + 1);
        }
        let chat = Rc::clone(self);
        app.clone().spawn(async move {
            let path = format!("{}/rewind", chat.path);
            let body = json!({ "turn": turn, "resend": resend, "spoken": spoken });
            match api::post(&path, &body).await {
                Ok(_) if resend => {}
                Ok(reply) => {
                    let text = reply["text"].as_str().unwrap_or_default();
                    // The user may have gone elsewhere meanwhile, or come
                    // back since.
                    match app.chat().filter(|shown| shown.path == chat.path) {
                        Some(shown) => {
                            shown.put_before(text);
                            if !platform::IOS {
                                shown.focus();
                            }
                        }
                        None => app.keep_draft(&chat.path, text),
                    }
                }
                Err(error) => {
                    if resend {
                        chat.settle();
                    }
                    let what = if resend {
                        "送り直せませんでした"
                    } else {
                        "巻き戻せませんでした"
                    };
                    chat.notice(&format!("{what}: {error}"), TextColor::Danger);
                }
            }
            chat.changing.set(false);
            chat.enable_changes();
        });
    }

    /// Go on in a new session with a copy of the conversation, or of what it
    /// was before the turn `before`. What was typed here moves there too.
    fn fork(self: &Rc<Self>, before: Option<String>) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        self.changing.set(true);
        self.enable_changes();
        let chat = Rc::clone(self);
        app.clone().spawn(async move {
            let path = format!("{}/fork", chat.path);
            let forked = api::post(&path, &json!({ "before": before })).await;
            chat.changing.set(false);
            chat.enable_changes();
            match forked {
                // The user may have gone elsewhere meanwhile.
                Ok(_) if !app.chat().is_some_and(|shown| Rc::ptr_eq(&shown, &chat)) => {
                    app.refresh_sidebar().await;
                }
                Ok(reply) => {
                    let typed = chat.prompt.text();
                    app.open_session(&chat.place.mark(reply["session"].clone()));
                    if let Some(opened) = app.chat() {
                        opened.put_before(&typed);
                    }
                }
                Err(error) => {
                    chat.notice(&format!("分岐できませんでした: {error}"), TextColor::Danger)
                }
            }
        });
    }

    /// The conversation went back to before `turn`: remove it and what
    /// followed from the timeline.
    fn drop_turn(self: &Rc<Self>, app: &App, turn: &str) {
        let index = {
            let mut turns = self.turns.borrow_mut();
            // Not here when the page connected after it was taken back.
            let Some(position) = turns.iter().position(|shown| shown.id == turn) else {
                return;
            };
            let index = turns[position].index;
            turns.truncate(position);
            index
        };
        self.live.borrow_mut().take();
        self.end_work();
        self.approvals.borrow_mut().clear();
        for index in (index..self.timeline.len()).rev() {
            self.timeline.remove(index);
        }
        self.replies.borrow_mut().retain(|reply| reply.end <= index);
        self.show_reply_actions(app);
    }

    /// A collapsed row whose details show `body`.
    fn detail(&self, app: &App, title: &str, body: &str) {
        let Ok(expander) = app.ui.expander(title) else {
            return;
        };
        expander.set_sizing(Sizing::fill_width());
        if let Ok(label) = code(app, body) {
            expander.set_child(&label);
        }
        self.add_work(app, &expander);
    }

    fn agent_event(&self, app: &Rc<App>, event: &Value) {
        let field = |name: &str| event[name].as_str().unwrap_or_default();
        let target = || match event["server_label"].as_str() {
            Some(server) => format!("{server}:{}", field("tool_name")),
            None => field("name").to_string(),
        };
        match field("type") {
            "plan_updated" => self.render_plan(&event["plan"]),
            "usage_updated" | "execution_stopped" => {}
            "runtime_notice" => self.work_notice(app, field("text"), TextColor::Secondary),
            "local_tool_call" | "mcp_tool_call" => self.detail(
                app,
                &format!("{}  {}", target(), one_line(&event["arguments"], 120)),
                &pretty(&event["arguments"]),
            ),
            "local_tool_result" | "mcp_tool_result" => {
                self.detail(
                    app,
                    &format!("↳ {}  {}", target(), one_line(&event["output"], 120)),
                    &pretty(&event["output"]),
                );
                // Another session started, or runs again.
                if matches!(field("name"), "session_start" | "session_send") {
                    app.watch_sessions();
                }
            }
            "local_tool_blocked" | "mcp_tool_blocked" => self.work_notice(
                app,
                &format!("{} は許可されていないため実行しませんでした", target()),
                TextColor::Warning,
            ),
            "local_tool_approval" | "mcp_approval" => {
                let approved = event["approved"] == true;
                let reason = event["reason"]
                    .as_str()
                    .map(|reason| format!("（{reason}）"))
                    .unwrap_or_default();
                self.work_notice(
                    app,
                    &format!(
                        "承認 {}: {}{reason}",
                        target(),
                        if approved { "許可" } else { "拒否" }
                    ),
                    if approved {
                        TextColor::Secondary
                    } else {
                        TextColor::Warning
                    },
                );
            }
            "mcp_server_unavailable" => self.work_notice(
                app,
                &format!(
                    "MCP サーバー {} に接続できません: {}",
                    field("server_label"),
                    one_line(&event["error"], 300)
                ),
                TextColor::Warning,
            ),
            "tool_search" => self.detail(
                app,
                &format!("tool_search  {}", one_line(&event["query"], 120)),
                &pretty(&event["results"]),
            ),
            "subagent_started" => self.detail(
                app,
                &format!(
                    "サブエージェント開始 {}  {}",
                    field("model"),
                    one_line(&event["task"], 120)
                ),
                &pretty(&event["task"]),
            ),
            "subagent_finished" => match event["error"].as_str() {
                Some(error) => self.work_notice(
                    app,
                    &format!(
                        "サブエージェント終了: 失敗（{}）",
                        one_line(&json!(error), 200)
                    ),
                    TextColor::Danger,
                ),
                None => self.work_notice(
                    app,
                    &format!(
                        "サブエージェント終了: {}",
                        timeline::outcome(field("outcome"))
                    ),
                    TextColor::Secondary,
                ),
            },
            "context_compacted" => self.work_notice(
                app,
                &format!(
                    "履歴を圧縮しました（{} → {} 件）",
                    event["record"]["before_items"], event["record"]["after_items"]
                ),
                TextColor::Secondary,
            ),
            other => self.detail(app, other, &pretty(event)),
        }
    }

    fn ask_approval(self: &Rc<Self>, app: &App, event: &Value) {
        // The card waits for the user, so it stays in view.
        self.end_work();
        let id = event["id"].as_str().unwrap_or_default().to_string();
        let build = || -> naui::Result<Approval> {
            let frame = app.ui.group(if event["mcp"] == true {
                "MCP の呼び出しの承認"
            } else {
                "tool の実行の承認"
            })?;
            frame.set_sizing(Sizing::fill_width());
            let card = app.ui.stack(Orientation::Vertical)?;
            card.set_spacing(6.0);
            card.set_sizing(Sizing::fill_width());
            card.set_align(Align::Start);
            frame.set_child(&card);
            let target = app.ui.label(&format!(
                "対象: {}",
                event["target"].as_str().unwrap_or_default()
            ))?;
            target.set_wrap(true);
            target.set_selectable(true);
            card.append(&target);
            if event["arguments"]["truncated"] == true {
                let label = app.ui.label("引数が長いため、先頭だけを表示しています。")?;
                label.set_color(TextColor::Warning);
                card.append(&label);
            }
            card.append(&code(app, &pretty(&event["arguments"]))?);
            let buttons = app.ui.stack(Orientation::Horizontal)?;
            buttons.set_spacing(8.0);
            let allow = app.ui.button("許可")?;
            allow.set_role(ButtonRole::Primary);
            let deny = app.ui.button("拒否")?;
            for (button, approved) in [(&allow, true), (&deny, false)] {
                let weak = Rc::downgrade(self);
                let id = id.clone();
                let (allow, deny) = (allow.clone(), deny.clone());
                button.on_click(move || {
                    let Some(chat) = weak.upgrade() else { return };
                    allow.set_enabled(false);
                    deny.set_enabled(false);
                    chat.answer(&id, approved);
                });
            }
            buttons.append(&allow);
            buttons.append(&deny);
            card.append(&buttons);
            Ok(Approval {
                frame,
                card,
                buttons,
                allow,
                deny,
            })
        };
        if let Ok(approval) = build() {
            self.append(&approval.frame);
            // Once the card is in the page, where it can take the focus.
            approval.allow.request_focus();
            self.approvals.borrow_mut().insert(id, approval);
        }
    }

    fn answer(self: &Rc<Self>, id: &str, approved: bool) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let chat = Rc::clone(self);
        let path = format!("{}/approvals/{id}", self.path);
        let id = id.to_string();
        app.spawn(async move {
            if let Err(error) = api::post(&path, &json!({ "approved": approved })).await {
                // Still waiting (e.g. the request did not arrive): answer again.
                if let Some(approval) = chat.approvals.borrow().get(&id) {
                    approval.allow.set_enabled(true);
                    approval.deny.set_enabled(true);
                }
                chat.notice(
                    &format!("承認を送れませんでした: {error}"),
                    TextColor::Warning,
                );
            }
        });
    }

    fn resolve_approval(&self, app: &App, id: &str, approved: bool) {
        let Some(approval) = self.approvals.borrow_mut().remove(id) else {
            return;
        };
        let card = &approval.card;
        if let Some(index) = (0..card.len()).last() {
            card.remove(index);
        }
        drop(approval.buttons);
        if let Ok(result) = app.ui.label(if approved {
            "許可しました"
        } else {
            "拒否しました"
        }) {
            result.set_style(TextStyle::Heading);
            result.set_color(if approved {
                TextColor::Success
            } else {
                TextColor::Danger
            });
            card.append(&result);
        }
    }

    fn finish_turn(self: &Rc<Self>, event: &Value) {
        // What was read aloud plays to its end; nothing more of this reply
        // comes.
        #[cfg(target_os = "ios")]
        if self.speaking.get() {
            crate::device::end_reply();
        }
        self.end_work();
        self.live.borrow_mut().take();
        self.set_running(false);
        self.usage.set_text(&timeline::usage(&event["usage"]));
        if event["cancelled"] == true {
            self.notice(
                "中断しました。完了した操作は元に戻りません。",
                TextColor::Warning,
            );
        }
        if let Some(error) = event["error"].as_str() {
            self.notice(&format!("エラー: {error}"), TextColor::Danger);
        }
        let mut notes = Vec::new();
        if let Some(reason) = event["stop_reason"]
            .as_str()
            .and_then(timeline::stop_reason)
        {
            notes.push(reason.to_string());
        }
        if let Some(outcome) = event["outcome"]
            .as_str()
            .filter(|outcome| *outcome != "completed")
        {
            notes.push(format!("計画: {}", timeline::outcome(outcome)));
        }
        if !notes.is_empty() {
            self.notice(&notes.join("・"), TextColor::Warning);
        }
        // The plan at the end of the turn, as the conversation keeps it.
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let chat = Rc::clone(self);
        app.spawn(async move {
            if let Ok(status) = api::get(&chat.path).await {
                chat.render_plan(&status["plan"]);
            }
        });
    }

    fn render_plan(&self, plan: &Value) {
        self.plan.clear();
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let steps = plan["steps"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let goal = &plan["goal"];
        if goal.is_null() && steps.is_empty() {
            if let Ok(label) = app.ui.label("まだありません") {
                label.set_color(TextColor::Secondary);
                self.plan.append(&label);
            }
            return;
        }
        let mut items: Vec<(String, &str)> = Vec::new();
        if let Some(objective) = goal["objective"].as_str() {
            items.push((format!("ゴール: {objective}"), ""));
            for criterion in goal["acceptance"].as_array().into_iter().flatten() {
                let status = criterion["status"].as_str().unwrap_or_default();
                items.push((
                    format!(
                        "{} {}",
                        timeline::mark(status),
                        criterion["description"].as_str().unwrap_or_default()
                    ),
                    status,
                ));
            }
        }
        for step in steps {
            let status = step["status"].as_str().unwrap_or_default();
            items.push((
                format!(
                    "{} {}",
                    timeline::mark(status),
                    step["description"].as_str().unwrap_or_default()
                ),
                status,
            ));
        }
        for (text, status) in items {
            let Ok(label) = app.ui.label(&text) else {
                continue;
            };
            label.set_wrap(true);
            label.set_selectable(true);
            match status {
                "" => label.set_style(TextStyle::Heading),
                "in_progress" => label.set_color(TextColor::Accent),
                "completed" | "met" => label.set_color(TextColor::Secondary),
                "blocked" => label.set_color(TextColor::Danger),
                _ => {}
            }
            self.plan.append(&label);
        }
    }
}

impl Drop for Chat {
    fn drop(&mut self) {
        // Another view takes the place of this one.
        self.stop_speaking();
    }
}

/// On a narrow screen (a phone), only the conversation: the plan, usage,
/// and settings beside it are left out.
fn narrow_side(app: &App, divider: &naui::Separator, side_scroll: &Scroll) -> naui::Result<()> {
    const WIDE: f64 = 760.0;
    let layout = {
        let (divider, side_scroll) = (divider.clone(), side_scroll.clone());
        move |width: f64| {
            let wide = width >= WIDE;
            divider.set_visible(wide);
            side_scroll.set_visible(wide);
        }
    };
    // The sidebar beside the conversation takes its share of the window.
    let width = {
        let (window, sidebar) = (app.window.clone(), app.sidebar.clone());
        move || {
            let beside = if sidebar.is_collapsed() {
                0.0
            } else {
                sidebar.width()
            };
            window.size().0 - beside
        }
    };
    layout(width());
    app.window.on_resize({
        let (layout, width) = (layout.clone(), width.clone());
        move |_| layout(width())
    });
    app.sidebar.on_collapse(move |_| layout(width()));
    Ok(())
}

fn heading(app: &App, text: &str) -> naui::Result<Label> {
    let label = app.ui.label(text)?;
    label.set_style(TextStyle::Heading);
    label.set_color(TextColor::Secondary);
    Ok(label)
}

/// A reply: the width of the timeline, without a frame.
fn bubble(app: &App) -> naui::Result<Stack> {
    let bubble = app.ui.stack(Orientation::Vertical)?;
    bubble.set_spacing(6.0);
    bubble.set_sizing(Sizing::fill_width());
    bubble.set_align(Align::Fill);
    Ok(bubble)
}

/// The widest a message the user sent gets, so that it sits on the right.
const USER_MESSAGE_WIDTH: f64 = 520.0;

/// A message the user sent: in a frame, which the replies have not, on the
/// right and as wide as its text. One that the agent of another session
/// sent has the title of that session, `from`, above it.
fn user_message(app: &App, text: &str, from: Option<&str>) -> naui::Result<Stack> {
    let label = app.ui.label(text)?;
    label.set_wrap(true);
    label.set_selectable(true);
    let frame = app.ui.group("")?;
    frame.set_sizing(Sizing::new().max_width(USER_MESSAGE_WIDTH));
    frame.set_child(&label);
    let row = app.ui.stack(Orientation::Vertical)?;
    row.set_spacing(4.0);
    row.set_sizing(Sizing::fill_width());
    row.set_align(Align::End);
    // A long message keeps a margin on the left, so it still reads as the
    // user's on a narrow screen.
    row.set_padding(Padding {
        start: 48.0,
        ..Padding::ZERO
    });
    if let Some(from) = from {
        let sender = app
            .ui
            .label(&format!("セッション「{from}」のエージェントから"))?;
        sender.set_style(TextStyle::Caption);
        sender.set_color(TextColor::Secondary);
        sender.set_wrap(true);
        row.append(&sender);
    }
    row.append(&frame);
    Ok(row)
}

/// `widget` with its height capped, scrolling inside past that: a long
/// thought or a tool's output does not push the conversation away.
fn capped(app: &App, widget: &dyn Widget) -> naui::Result<Scroll> {
    let scroll = app.ui.scroll()?;
    scroll.set_policy(ScrollPolicy::Never, ScrollPolicy::Auto);
    scroll.set_sizing(Sizing::fill_width().max_height(360.0));
    scroll.set_child(widget);
    Ok(scroll)
}

/// A line of text in the timeline or the work log, which the reader can
/// copy (an error, for one).
fn line(app: &App, text: &str, color: TextColor) -> naui::Result<Label> {
    let label = app.ui.label(text)?;
    label.set_wrap(true);
    label.set_selectable(true);
    label.set_color(color);
    Ok(label)
}

/// `text` in a block of its own: a tool's arguments or output.
fn code(app: &App, text: &str) -> naui::Result<Scroll> {
    let label = app.ui.label(text)?;
    label.set_wrap(true);
    label.set_selectable(true);
    label.set_style(TextStyle::Caption);
    capped(app, &label)
}

/// How a button that changes the conversation looks.
#[derive(Clone, Copy)]
struct Look {
    /// Shown instead of the name, which a screen reader says then.
    icon: Option<naui::ToolbarIcon>,
    name: &'static str,
    tooltip: &'static str,
}

const REWIND: Look = Look {
    icon: Some(naui::ToolbarIcon::Undo),
    name: "巻き戻し",
    tooltip: "この発言の前まで会話を巻き戻し、発言を入力欄に戻します（済んだ操作は元に戻りません）",
};
const RESEND: Look = Look {
    icon: Some(naui::ToolbarIcon::Refresh),
    name: "再送信",
    tooltip: "この発言の前まで会話を巻き戻し、同じ発言を送り直します（済んだ操作は元に戻りません）",
};
const REGENERATE: Look = Look {
    icon: Some(naui::ToolbarIcon::Refresh),
    name: "再生成",
    tooltip: "この回答を取り消して、もう一度答えてもらいます（済んだ操作は元に戻りません）",
};
const FORK: Look = Look {
    icon: None,
    name: "分岐",
    tooltip: "ここまでの会話を引き継いだ、新しいセッションを始めます（このセッションは残ります）",
};

/// How long the copy button says how copying went.
const COPY_FEEDBACK: Duration = Duration::from_secs(2);
const COPY_TOOLTIP: &str = "回答を Markdown でコピーします";

/// A button that copies `text` and says for a moment whether it could.
fn copy_button(app: &App, text: &str) -> naui::Result<Button> {
    // アイコンだけのボタン。名前は読み上げソフトに、説明はポインタに出す。
    let button = app.ui.button("")?;
    button.set_icon(Some(naui::ToolbarIcon::Copy));
    button.set_accessible_label(Some("コピー"));
    button.set_tooltip(Some(COPY_TOOLTIP));
    let clipboard = app.ui.clipboard();
    let tasks = app.ui.tasks();
    let text = text.to_string();
    // Puts the label back; a later click replaces it.
    let reset: Rc<RefCell<Option<Timer>>> = Rc::default();
    button.on_click({
        let button = button.clone();
        move || {
            let button = button.clone();
            let tasks = tasks.clone();
            let reset = Rc::clone(&reset);
            clipboard.set_text(&text, move |result| {
                let (label, tooltip) = match result {
                    Ok(()) => ("コピーしました", COPY_TOOLTIP.to_string()),
                    Err(error) => ("コピーできません", error.to_string()),
                };
                button.set_text(label);
                button.set_tooltip(Some(&tooltip));
                if let Some(timer) = reset.borrow_mut().take() {
                    timer.cancel();
                }
                let restored = button.clone();
                *reset.borrow_mut() = Some(tasks.after(COPY_FEEDBACK, move || {
                    restored.set_text("");
                    restored.set_tooltip(Some(COPY_TOOLTIP));
                }));
            });
        }
    });
    Ok(button)
}

/// The workspace's folder name, with the branch checked out there and, on
/// another device, its name.
fn folder_and_branch(status: &Value) -> String {
    let Some(path) = status["workspace"].as_str() else {
        return "（作業フォルダなし）".to_string();
    };
    // Not the folder of the worktree, which is called as the branch is.
    let path = status["worktree"]["folder"].as_str().unwrap_or(path);
    place_name(
        crate::app::folder_name(path),
        status["branch"].as_str(),
        &Place::of(status),
    )
}

/// How the row under the composer names where a session works.
pub fn place_name(folder: &str, branch: Option<&str>, place: &Place) -> String {
    let shown = match branch {
        Some(branch) => format!("{folder}（{branch}）"),
        None => folder.to_string(),
    };
    if place.is_here() {
        shown
    } else {
        // Last, as a phone cuts the end off.
        format!("{shown} · {}", place.name())
    }
}

/// How far the composer and the choices under it stay from the sides: less
/// on a phone, whose width is all the conversation has.
const SIDE: f64 = if platform::IOS { 12.0 } else { 24.0 };

/// The preset that stands for `[agent]`'s own choice.
pub const DEFAULT_PRESET: &str = "default";

/// The composer: the text area, in a row of its own across the width, and
/// the send button, which goes at the end of the row under it.
///
/// A `carried` text area is not in the row yet: it stays in its view until
/// [`Chat::take_carried`].
pub fn composer(
    app: &App,
    carried: Option<&Carried>,
) -> naui::Result<(TextArea, naui::Button, Stack)> {
    let ui = &app.ui;
    let prompt = match carried {
        Some(carried) => carried.prompt.clone(),
        None => ui.text_area("")?,
    };
    prompt.set_placeholder(if platform::IOS {
        "メッセージ"
    } else {
        "メッセージ（Enter で送信、Shift+Enter で改行）"
    });
    prompt.set_sizing(Sizing::fill_width().height(naui::Length::Fixed(72.0)));
    let send = icon_button(app, naui::ToolbarIcon::Send, "送信")?;
    send.set_role(ButtonRole::Primary);
    send.set_tooltip(Some(if platform::IOS {
        "送信します"
    } else {
        "送信します（Enter でも送れます）"
    }));
    let row = ui.stack(Orientation::Horizontal)?;
    row.set_spacing(10.0);
    row.set_padding(Padding {
        top: 12.0,
        bottom: 6.0,
        start: SIDE,
        end: SIDE,
    });
    row.set_align(Align::Fill);
    if carried.is_none() {
        row.append(&prompt);
    }
    Ok((prompt, send, row))
}

/// A button under the composer that shows `icon`, and is called `name`.
pub fn icon_button(app: &App, icon: naui::ToolbarIcon, name: &str) -> naui::Result<Button> {
    let button = app.ui.button("")?;
    button.set_icon(Some(icon));
    button.set_accessible_label(Some(name));
    // Kept whole beside a long folder name.
    button.set_sizing(Sizing::new().width(naui::Length::Fixed(48.0)));
    Ok(button)
}

/// A composer's text area that goes on in the next view.
pub struct Carried {
    pub prompt: TextArea,
    /// Its number: see [`crate::device::on_dictated`].
    #[cfg(target_os = "ios")]
    pub composer: u64,
}

/// The space around the row under the composer.
pub fn choice_padding() -> Padding {
    Padding {
        top: 0.0,
        bottom: 12.0,
        start: SIDE,
        end: SIDE,
    }
}

/// The row under the composer that holds the preset, the folder, and the
/// send button.
pub fn choice_row(app: &App) -> naui::Result<Stack> {
    let row = app.ui.stack(Orientation::Horizontal)?;
    row.set_spacing(10.0);
    row.set_padding(choice_padding());
    row.set_align(Align::Center);
    row.set_sizing(Sizing::fill_width());
    Ok(row)
}

/// The names of the presets, `default` first.
pub fn preset_names(options: &Value) -> Vec<String> {
    let mut names = vec![DEFAULT_PRESET.to_string()];
    names.extend(
        options["presets"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|preset| preset["name"].as_str().map(str::to_string)),
    );
    names
}

/// What the choice shows for `names`: a model without the part before its
/// last `/` (`qwen/qwen3-4b` as `qwen3-4b`), which says who made it, and
/// without the provider of `MODEL@PROVIDER`. Those that would read the same
/// get their provider beside them, and their whole names if that is not
/// enough.
pub fn preset_labels(names: &[String]) -> Vec<String> {
    let parts = |name: &str| {
        let (model, provider) = match name.rsplit_once('@') {
            Some((model, provider)) => (model, Some(provider.to_string())),
            None => (name, None),
        };
        let short = model.rsplit('/').next().unwrap_or(model).to_string();
        (short, provider)
    };
    let with_provider = |name: &str| match parts(name) {
        (short, Some(provider)) => format!("{short}（{provider}）"),
        (short, None) => short,
    };
    let alone = |label: &str, by: &dyn Fn(&str) -> String| {
        !label.is_empty() && names.iter().filter(|other| by(other) == label).count() == 1
    };
    names
        .iter()
        .map(|name| {
            let short = parts(name).0;
            if alone(&short, &|other| parts(other).0) {
                return short;
            }
            let label = with_provider(name);
            if alone(&label, &with_provider) {
                label
            } else {
                name.clone()
            }
        })
        .collect()
}

/// What the choice shows for the presets of `options` (`preset_names`),
/// marking those that are off.
pub fn choice_labels(options: &Value) -> Vec<String> {
    let names = preset_names(options);
    let off = |name: &str| {
        options["presets"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|preset| preset["name"] == name && preset["enabled"] == false)
    };
    preset_labels(&names)
        .into_iter()
        .zip(&names)
        .map(|(label, name)| {
            if off(name) {
                format!("{label}（オフ）")
            } else {
                label
            }
        })
        .collect()
}

/// The name of the preset at `index` of the choice, `default` when none.
pub fn preset_name(options: &Value, index: Option<usize>) -> String {
    index
        .and_then(|index| preset_names(options).into_iter().nth(index))
        .unwrap_or_else(|| DEFAULT_PRESET.to_string())
}

/// The preset choice of a conversation not started yet, selecting `current`.
pub fn preset_box(app: &App, options: &Value, current: &str) -> naui::Result<naui::ComboBox> {
    let preset = app.ui.combo_box()?;
    fill_preset_box(&preset, options, current);
    preset.set_tooltip(Some("使うモデル（設定の「モデル」に登録した名前）"));
    Ok(preset)
}

/// Offer the presets of `options` in `preset`, selecting `current`.
pub fn fill_preset_box(preset: &naui::ComboBox, options: &Value, current: &str) {
    preset.set_items(&choice_labels(options));
    let index = preset_names(options)
        .iter()
        .position(|name| name == current)
        .unwrap_or(0);
    preset.set_selected(index);
}

/// The session's settings as name and value rows.
fn info(app: &App, status: &Value) -> naui::Result<naui::Grid> {
    let text = |field: &str| status[field].as_str().unwrap_or("—").to_string();
    let permissions = [("allow_writes", "書き込み"), ("allow_exec", "コマンド")]
        .iter()
        .filter(|(field, _)| status[*field] == true)
        .map(|(_, name)| *name)
        .collect::<Vec<_>>()
        .join("・");
    // A model chosen by its name says nothing the model does not.
    let chosen = Some(text("preset")).filter(|chosen| *chosen != text("model"));
    let place = Place::of(status);
    let rows = [
        (
            "デバイス",
            (!place.is_here()).then(|| place.name().to_string()),
        ),
        ("作業フォルダ", Some(text("workspace"))),
        ("ブランチ", Some(text("branch"))),
        ("選択", chosen),
        ("モデル", Some(text("model"))),
        ("接続先", Some(text("endpoint"))),
        (
            "権限",
            Some(if permissions.is_empty() {
                "読み取りのみ".to_string()
            } else {
                permissions
            }),
        ),
        (
            "承認",
            Some(timeline::approval_mode(&text("approval_mode")).to_string()),
        ),
        ("ユーザー", Some(text("user"))),
    ];
    let rows = rows
        .into_iter()
        .filter_map(|(name, value)| Some((name, value?)));
    let grid = app.ui.grid()?;
    grid.set_spacing(10.0, 4.0);
    // In the browser an `Auto` column of labels that do not wrap gets no
    // width, so the names' column has one of its own.
    grid.set_column_track(0, Track::Fixed(96.0));
    grid.set_column_track(1, Track::FILL);
    grid.set_sizing(Sizing::fill_width());
    for (row, (name, value)) in rows.enumerate() {
        let name = app.ui.label(name)?;
        name.set_color(TextColor::Secondary);
        let value = app.ui.label(&value)?;
        value.set_wrap(true);
        value.set_selectable(true);
        grid.attach(&name, GridCell::new(0, row));
        grid.attach(&value, GridCell::new(1, row));
    }
    Ok(grid)
}

#[cfg(test)]
mod tests {
    use super::choice_labels;
    use serde_json::json;

    #[test]
    fn models_that_are_off_say_so_in_the_choice() {
        let options = json!({"presets": [
            {"name": "qwen/q3", "enabled": true},
            {"name": "luna", "enabled": false},
            {"name": "older-server"},
        ]});
        assert_eq!(
            choice_labels(&options),
            ["default", "q3", "luna（オフ）", "older-server"]
        );
    }
}
