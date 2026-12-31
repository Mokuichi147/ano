//! The voice page of the iOS app: the user speaks, the agent answers aloud,
//! and it is the user's turn again. It lies over the conversation, or over
//! the form that starts one, and what is said goes through that.

use crate::{
    app::App,
    device, host,
    talk::{Heard, Now, Phase},
};
use naui::{
    Align, Button, ButtonRole, Label, Orientation, Padding, Scroll, ScrollPolicy, Sizing, Stack,
    TextColor, TextStyle, ToolbarIcon,
};
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};

/// How long nothing goes on before the user's turn comes: events of one
/// reply come one by one, and the speaker's last sound fades.
const BREATH: Duration = Duration::from_millis(400);

thread_local! {
    /// The number of the listening begun last, on this page or an earlier
    /// one, whose end may still be reported.
    static LISTENING: Cell<u64> = const { Cell::new(0) };
}

fn next_listening() -> u64 {
    LISTENING.set(LISTENING.get() + 1);
    LISTENING.get()
}

pub struct Voice {
    app: Weak<App>,
    view: Stack,
    /// Who the user talks with, over the page and over the reply.
    partner: Label,
    signature: Label,
    /// Over what the user said.
    you: Label,
    status: Label,
    note: Label,
    said: Label,
    reply: Label,
    scroll: Scroll,
    /// Speak, or have finished speaking.
    talk: Button,
    /// Stop what goes on.
    stop: Button,
    phase: Cell<Phase>,
    /// The microphone is not on yet.
    preparing: Cell<bool>,
    /// The number of the listening that counts, among those begun.
    listening: Cell<u64>,
    /// Counts what happened, so that a breath is taken from the last of it.
    moment: Cell<u64>,
    /// Something was said or stopped here: problems from before are not of
    /// this page.
    acted: Cell<bool>,
    /// What goes on is to end, though it may not have started yet.
    stopped: Cell<bool>,
    /// The page is gone.
    ended: Cell<bool>,
    events: RefCell<Option<host::Subscription>>,
}

impl Voice {
    pub fn open(app: &Rc<App>) -> naui::Result<Rc<Self>> {
        let ui = &app.ui;
        let partner = ui.label("")?;
        partner.set_style(TextStyle::Title);
        partner.set_wrap(true);
        let status = ui.label("")?;
        status.set_style(TextStyle::Subtitle);
        let note = ui.label("")?;
        note.set_wrap(true);
        note.set_color(TextColor::Secondary);

        let words = ui.stack(Orientation::Vertical)?;
        words.set_spacing(16.0);
        words.set_sizing(Sizing::fill_width());
        words.set_align(Align::Fill);
        let said = ui.label("")?;
        said.set_color(TextColor::Secondary);
        let reply = ui.label("")?;
        // Named as the replies in the conversation are.
        let you = ui.label("あなた")?;
        you.set_color(TextColor::Secondary);
        let signature = ui.label("")?;
        signature.set_color(TextColor::Accent);
        for (name, label) in [(&you, &said), (&signature, &reply)] {
            name.set_style(TextStyle::Heading);
            name.set_visible(false);
            label.set_style(TextStyle::Subtitle);
            label.set_wrap(true);
            label.set_selectable(true);
            words.append(name);
            words.append(label);
        }
        let scroll = ui.scroll()?;
        scroll.set_policy(ScrollPolicy::Never, ScrollPolicy::Auto);
        scroll.set_sizing(Sizing::fill());
        scroll.set_child(&words);

        let talk = ui.button("")?;
        talk.set_role(ButtonRole::Primary);
        let stop = ui.button("")?;
        let buttons = ui.stack(Orientation::Horizontal)?;
        buttons.set_spacing(12.0);
        buttons.append(&talk);
        buttons.append(&stop);
        let bottom = ui.stack(Orientation::Vertical)?;
        bottom.set_align(Align::Center);
        bottom.append(&buttons);

        let view = ui.stack(Orientation::Vertical)?;
        view.set_spacing(16.0);
        view.set_padding(Padding::symmetric(20.0, 24.0));
        view.set_sizing(Sizing::fill());
        view.set_align(Align::Fill);
        view.append(&partner);
        view.append(&status);
        view.append(&note);
        view.append(&scroll);
        view.append(&bottom);

        let voice = Rc::new(Self {
            app: Rc::downgrade(app),
            view,
            partner,
            signature,
            you,
            status,
            note,
            said,
            reply,
            scroll,
            talk: talk.clone(),
            stop: stop.clone(),
            phase: Cell::new(Phase::Paused),
            preparing: Cell::new(false),
            listening: Cell::new(0),
            moment: Cell::new(0),
            acted: Cell::new(false),
            stopped: Cell::new(false),
            ended: Cell::new(false),
            events: RefCell::new(None),
        });
        let weak = Rc::downgrade(&voice);
        talk.on_click({
            let weak = weak.clone();
            move || {
                if let Some(voice) = weak.upgrade() {
                    voice.talk_pressed();
                }
            }
        });
        stop.on_click({
            let weak = weak.clone();
            move || {
                if let Some(voice) = weak.upgrade() {
                    voice.stop_pressed();
                }
            }
        });
        *voice.events.borrow_mut() = Some(host::listen(move |event| {
            if let Some(voice) = weak.upgrade() {
                voice.reported(event);
            }
        }));
        Ok(voice)
    }

    pub fn view(&self) -> &Stack {
        &self.view
    }

    /// The page is shown. What the agent is doing or saying goes first.
    pub fn begin(self: &Rc<Self>) {
        host::native(json!({"op": "conversation.set", "active": true}));
        if !device::reads_replies() {
            self.note.set_text(
                "読み上げのモデルがないため、返答は文字だけで表示します。設定の「この端末 › 読み上げ」で取得できます。",
            );
        }
        self.show_partner();
        self.phase.set(Phase::Working);
        self.follow();
    }

    /// Who the user talks with, as it is now.
    pub fn show_partner(&self) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let name = app.partner();
        self.partner.set_text(&name);
        self.signature.set_text(&name);
    }

    /// The page is gone.
    pub fn end(&self) {
        self.ended.set(true);
        self.events.borrow_mut().take();
        host::native(json!({"op": "conversation.set", "active": false}));
    }

    fn now(&self) -> Now {
        let chat = self.app.upgrade().and_then(|app| app.chat());
        let starting = self
            .app
            .upgrade()
            .and_then(|app| app.form())
            .is_some_and(|form| form.is_starting());
        Now {
            busy: starting || chat.as_ref().is_some_and(|chat| chat.is_busy()),
            speaking: host::native(json!({"op": "speech.state"}))["speaking"] == true,
            asking: chat.is_some_and(|chat| chat.needs_answer()),
        }
    }

    /// Something happened in the conversation or with the speaker.
    pub fn follow(self: &Rc<Self>) {
        if self.ended.get() {
            return;
        }
        self.carry_out_stop();
        let now = self.now();
        self.set_phase(self.phase.get().follow(now));
        self.moment.set(self.moment.get() + 1);
        if !self.phase.get().is_over(now) {
            return;
        }
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let (weak, moment) = (Rc::downgrade(self), self.moment.get());
        app.ui.tasks().after(BREATH, move || {
            let Some(voice) = weak.upgrade() else { return };
            if !voice.ended.get()
                && voice.moment.get() == moment
                && voice.phase.get().is_over(voice.now())
            {
                voice.listen();
            }
        });
    }

    /// The user's turn.
    fn listen(&self) {
        self.listening.set(next_listening());
        self.preparing.set(true);
        self.set_phase(Phase::Listening);
        host::native(json!({"op": "dictation.start", "id": self.listening.get()}));
    }

    /// What is heard from here on does not count.
    fn stop_listening(&self) {
        self.listening.set(next_listening());
        host::native(json!({"op": "dictation.cancel"}));
    }

    fn pause(&self) {
        self.stop_listening();
        self.set_phase(Phase::Paused);
    }

    /// The conversation shows `text` as a problem, maybe one of long ago.
    pub fn report(&self, text: &str) {
        if self.acted.get() {
            self.fail(text);
        }
    }

    /// End what the user stopped, as soon as it can be: a turn on its way
    /// cannot be stopped before it starts.
    fn carry_out_stop(&self) {
        if !self.stopped.get() {
            return;
        }
        let now = self.now();
        if now.speaking {
            host::native(json!({"op": "speech.interrupt"}));
        }
        if !now.busy {
            self.stopped.set(false);
        } else if let Some(chat) = self.app.upgrade().and_then(|app| app.chat()) {
            chat.cancel();
        }
    }

    /// `text` keeps the conversation from going on.
    pub fn fail(&self, text: &str) {
        if self.ended.get() {
            return;
        }
        self.note.set_text(text);
        self.note.set_color(TextColor::Danger);
        // What the user is saying is not lost to it.
        if !self.phase.get().hears() {
            self.set_phase(Phase::Paused);
        }
    }

    /// The reply so far.
    pub fn show_reply(&self, text: &str) {
        self.reply.set_text(text);
        self.signature.set_visible(!text.is_empty());
        self.scroll.scroll_to_end();
    }

    /// What the user says, in place of the last exchange.
    fn show_said(&self, text: &str) {
        self.said.set_text(text);
        self.you.set_visible(true);
        self.show_reply("");
    }

    fn reported(self: &Rc<Self>, event: &Value) {
        match event["event"].as_str().unwrap_or_default() {
            "speech" => self.follow(),
            "background" | "interrupted" => self.pause(),
            "dictation" => {
                self.preparing.set(event["phase"] == "preparing");
                self.show();
            }
            "heard" if event["id"] == self.listening.get() => {
                let text = event["text"].as_str().unwrap_or_default().trim();
                if event["done"] == true {
                    let heard = if event["failed"] == true {
                        Heard::Failed
                    } else if text.is_empty() {
                        Heard::Silence
                    } else {
                        Heard::Words(text)
                    };
                    self.heard(heard);
                } else if !text.is_empty() {
                    self.show_said(text);
                }
            }
            _ => {}
        }
    }

    fn heard(self: &Rc<Self>, heard: Heard) {
        self.set_phase(Phase::after(&heard, self.now()));
        if let Heard::Words(text) = heard {
            self.show_said(text);
            self.note.set_text("");
            if !self.send(text) {
                self.fail("会話を始められませんでした。前の画面に戻って確かめてください。");
                return;
            }
        }
        self.follow();
    }

    /// Say `text` in the conversation, or start one with it.
    fn send(&self, text: &str) -> bool {
        self.acted.set(true);
        self.stopped.set(false);
        let Some(app) = self.app.upgrade() else {
            return false;
        };
        if let Some(chat) = app.chat() {
            chat.send_text(text);
            return true;
        }
        let Some(form) = app.form() else {
            return false;
        };
        form.say(&app, text.to_string());
        // It keeps the words in its composer when it cannot start.
        form.is_starting()
    }

    fn talk_pressed(self: &Rc<Self>) {
        match self.phase.get() {
            Phase::Listening => {
                self.set_phase(Phase::Settling);
                host::native(json!({"op": "dictation.finish"}));
            }
            Phase::Settling => {}
            Phase::Asking => self.leave(),
            Phase::Working | Phase::Speaking | Phase::Paused => {
                // The rest of the reply stays unread. One still to come is
                // read when nothing more is said.
                if self.now().speaking {
                    host::native(json!({"op": "speech.interrupt"}));
                }
                self.listen();
            }
        }
    }

    fn stop_pressed(&self) {
        match self.phase.get() {
            Phase::Working | Phase::Speaking | Phase::Asking => {
                host::native(json!({"op": "speech.interrupt"}));
                self.acted.set(true);
                self.stopped.set(true);
                self.set_phase(Phase::Paused);
                self.carry_out_stop();
            }
            _ => self.pause(),
        }
    }

    /// Back to the conversation, where the approval waits.
    fn leave(&self) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        // Not inside the callback of a button that goes with the page.
        let closed = Rc::clone(&app);
        app.ui
            .tasks()
            .after(Duration::ZERO, move || closed.close_voice());
    }

    fn set_phase(&self, phase: Phase) {
        self.phase.set(phase);
        self.show();
    }

    fn show(&self) {
        let phase = self.phase.get();
        let (status, talk, icon) = match phase {
            Phase::Listening if self.preparing.get() => {
                ("マイクを準備しています…", "話し終えた", ToolbarIcon::Send)
            }
            Phase::Listening => ("どうぞ、話してください", "話し終えた", ToolbarIcon::Send),
            Phase::Settling => ("聞き取っています…", "話し終えた", ToolbarIcon::Send),
            Phase::Working => ("考えています…", "続けて話す", ToolbarIcon::Microphone),
            Phase::Speaking => ("話しています", "さえぎって話す", ToolbarIcon::Microphone),
            Phase::Asking => (
                "操作の承認が必要です",
                "会話に戻って答える",
                ToolbarIcon::Back,
            ),
            Phase::Paused => ("止めています", "話す", ToolbarIcon::Microphone),
        };
        self.status.set_text(status);
        self.talk.set_text(talk);
        self.talk.set_icon(Some(icon));
        self.talk.set_enabled(phase != Phase::Settling);
        let (stop, icon) = if phase.hears() {
            ("マイクを止める", ToolbarIcon::MicrophoneOff)
        } else {
            ("停止", ToolbarIcon::Stop)
        };
        self.stop.set_text(stop);
        self.stop.set_icon(Some(icon));
        self.stop.set_visible(phase != Phase::Paused);
    }
}
