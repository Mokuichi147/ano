//! The character's page, from the sidebar: the name and soul the agent
//! takes on, the model its new sessions use, and in the iOS app the voice its replies are read aloud
//! in. A change is saved with `PUT /api/character`, which keeps what it
//! leaves out, so the browser, which has no voices, keeps the app's.

use crate::{api, app::App};
use naui::{
    Align, Button, ComboBox, Label, Orientation, Padding, Sizing, Stack, TextArea, TextColor,
    TextInput, TextStyle,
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
        let options = app.options().await.map(|options| (*options).clone());
        let page = page(&app, read, &options.unwrap_or_default());
        app.show_page(KEY.to_string(), page);
    });
}

struct Form {
    app: Rc<App>,
    name: TextInput,
    soul: TextArea,
    model: ComboBox,
    /// The model of each item of `model`; "" for the default.
    models: Vec<String>,
    #[cfg(target_os = "ios")]
    voice: crate::device::VoiceChoice,
    save: Button,
    status: Label,
}

/// `options` is what `/api/options` says: the models to choose from.
fn page(app: &Rc<App>, read: Result<Value, String>, options: &Value) -> naui::Result<Stack> {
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
    field("人柄と話し方")?;
    let soul = ui.text_area(character["soul"].as_str().unwrap_or_default())?;
    soul.set_sizing(Sizing::fill_width().min_height(160.0));
    soul.set_placeholder("例: 明るく、短く話す。敬語は使わない。");
    page.append(&soul);
    field("モデル")?;
    page.append(&note(
        app,
        "このキャラクターと話す新しいセッションで使うモデルです。入力欄の下でモデルを選んだセッションは、そちらを使います。",
        TextColor::Secondary,
    )?);
    let (model, models) = model_choice(
        app,
        options,
        character["model"].as_str().unwrap_or_default(),
    )?;
    page.append(&model);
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
        soul,
        model,
        models,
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

/// A choice of the character's model: the default first, then the models
/// of the settings, with `current` at the end when the settings lost it.
/// Returns the choice and the model of each item ("" for the default).
fn model_choice(
    app: &App,
    options: &Value,
    current: &str,
) -> naui::Result<(ComboBox, Vec<String>)> {
    let mut names = crate::chat::preset_names(options);
    let mut labels = crate::chat::preset_labels(&names);
    let default = options["default_preset"]["summary"]
        .as_str()
        .unwrap_or_default();
    labels[0] = if default.is_empty() {
        "既定".to_string()
    } else {
        format!("既定（{default}）")
    };
    names[0] = String::new();
    if !current.is_empty() && !names.iter().any(|name| name == current) {
        labels.push(format!("{current}（見つかりません）"));
        names.push(current.to_string());
    }
    let combo = app.ui.combo_box()?;
    let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    combo.set_items(&label_refs);
    combo.set_selected(names.iter().position(|name| name == current).unwrap_or(0));
    combo.set_sizing(Sizing::fill_width());
    Ok((combo, names))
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
        let model = self
            .model
            .selected()
            .and_then(|index| self.models.get(index).cloned())
            .unwrap_or_default();
        change.insert("model".into(), json!(model));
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
