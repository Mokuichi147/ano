//! The character's page, from the sidebar: the name, tagline, and soul the
//! agent takes on, and in the iOS app the voice its replies are read aloud
//! in. A change is saved with `PUT /api/character`, which keeps what it
//! leaves out, so the browser, which has no voices, keeps the app's.

use crate::{api, app::App};
use naui::{
    Align, Button, Label, Orientation, Padding, Sizing, Stack, TextArea, TextColor, TextInput,
    TextStyle,
};
use serde_json::{json, Map, Value};
use std::rc::Rc;

/// The key of the sidebar's item.
pub const KEY: &str = "page:character";

/// The sidebar's item, when the character is on.
pub fn entry(home: &Value) -> Option<crate::app::Entry> {
    (home["character_enabled"] == true)
        .then(|| crate::app::Entry::new(KEY.to_string(), "キャラクター", show))
}

/// Read the character and show its page.
pub fn show(app: &Rc<App>) {
    let app = Rc::clone(app);
    app.clone().spawn(async move {
        let read = api::get("/api/character").await;
        let page = page(&app, read);
        app.show_page(KEY.to_string(), page);
    });
}

struct Form {
    app: Rc<App>,
    name: TextInput,
    tagline: TextInput,
    soul: TextArea,
    #[cfg(target_os = "ios")]
    voice: crate::device::VoiceChoice,
    save: Button,
    status: Label,
}

fn page(app: &Rc<App>, read: Result<Value, String>) -> naui::Result<Stack> {
    let ui = &app.ui;
    let page = ui.stack(Orientation::Vertical)?;
    page.set_spacing(10.0);
    page.set_padding(Padding::all(16.0));
    page.set_align(Align::Fill);
    let heading = ui.label("キャラクター")?;
    heading.set_style(TextStyle::Title);
    page.append(&heading);
    let read = match read {
        Ok(read) => read,
        Err(error) => {
            // A file that cannot be read is not offered for writing over.
            page.append(&note(
                app,
                &format!("読めませんでした: {error}"),
                TextColor::Danger,
            )?);
            return Ok(page);
        }
    };
    if read["enabled"] != true {
        page.append(&note(
            app,
            "キャラクターは無効です。設定の「機能」で character をオンにすると使えます。",
            TextColor::Secondary,
        )?);
        return Ok(page);
    }
    let character = &read["character"];
    let field = |label: &str| -> naui::Result<()> {
        let label = ui.label(label)?;
        label.set_style(TextStyle::Heading);
        page.append(&label);
        Ok(())
    };
    page.append(&note(
        app,
        "エージェントが名乗る名前と、話し方です。変えた内容は新しい会話から反映されます。",
        TextColor::Secondary,
    )?);
    field("名前")?;
    let name = ui.text_input(character["name"].as_str().unwrap_or_default())?;
    name.set_placeholder("例: ミラ");
    page.append(&name);
    field("ひとこと")?;
    let tagline = ui.text_input(character["tagline"].as_str().unwrap_or_default())?;
    tagline.set_placeholder("例: 好奇心旺盛な相棒");
    page.append(&tagline);
    field("人柄と話し方")?;
    let soul = ui.text_area(character["soul"].as_str().unwrap_or_default())?;
    soul.set_sizing(Sizing::fill_width().min_height(160.0));
    soul.set_placeholder("例: 明るく、短く話す。敬語は使わない。");
    page.append(&soul);
    #[cfg(target_os = "ios")]
    let voice = {
        field("声")?;
        page.append(&note(
            app,
            "返答を読み上げる声です。「この端末の設定」のときは、設定の「読み上げ」で選んだ声を使います。",
            TextColor::Secondary,
        )?);
        let voice =
            crate::device::VoiceChoice::new(app, character["voice"].as_str().unwrap_or_default())?;
        page.append(voice.widget());
        voice
    };
    let save = ui.button(if character.is_null() {
        "作成"
    } else {
        "保存"
    })?;
    let status = ui.label("")?;
    status.set_wrap(true);
    page.append(&save);
    page.append(&status);
    let form = Rc::new(Form {
        app: Rc::clone(app),
        name,
        tagline,
        soul,
        #[cfg(target_os = "ios")]
        voice,
        save: save.clone(),
        status,
    });
    save.on_click(move || {
        let form = Rc::clone(&form);
        form.app.clone().spawn(async move { form.save().await });
    });
    Ok(page)
}

fn note(app: &App, text: &str, color: TextColor) -> naui::Result<Label> {
    let label = app.ui.label(text)?;
    label.set_wrap(true);
    label.set_color(color);
    Ok(label)
}

impl Form {
    async fn save(&self) {
        let mut change = Map::new();
        change.insert("name".into(), json!(self.name.text()));
        change.insert("tagline".into(), json!(self.tagline.text()));
        change.insert("soul".into(), json!(self.soul.text()));
        #[cfg(target_os = "ios")]
        change.insert("voice".into(), json!(self.voice.chosen()));
        self.save.set_enabled(false);
        let saved = api::put_detailed("/api/character", &Value::Object(change)).await;
        self.save.set_enabled(true);
        match saved {
            Ok(_) => {
                self.save.set_text("保存");
                self.status
                    .set_text("保存しました。新しい会話から反映されます。");
                self.status.set_color(TextColor::Success);
                // The sidebar's refresh puts the voice into effect.
                self.app.clone().refresh_sidebar().await;
            }
            Err((error, _)) => {
                self.status
                    .set_text(&format!("保存できませんでした: {error}"));
                self.status.set_color(TextColor::Danger);
            }
        }
    }
}
