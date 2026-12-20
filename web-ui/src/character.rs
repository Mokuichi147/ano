//! The characters: the sidebar lists them, and choosing one starts a
//! session with it; the settings page changes them. For each character the
//! page has the name and soul the agent takes on, the model its new
//! sessions use, and in the iOS app the voice its replies are read aloud
//! in; and it makes and removes characters. A change is saved with
//! `PUT /api/characters/{id}`, which keeps what it leaves out, so the
//! browser, which has no voices, keeps the app's.

use crate::{api, app::App};
use naui::{
    Align, ComboBox, DialogButtons, DialogResponse, Label, Orientation, Sizing, Stack, TextArea,
    TextColor, TextInput, TextStyle,
};
use serde_json::{json, Map, Value};
use std::{cell::RefCell, rc::Rc};

/// The id of the user's first character.
pub const FIRST: &str = "main";

/// What the picker's last item stands for.
const NEW: &str = "new";

/// The key of the sidebar's item of the character `id`.
pub fn key(id: &str) -> String {
    format!("character:{id}")
}

/// The sidebar's items: one for each character, which starts a session
/// with it, and whose menu changes it in the settings; while there is none,
/// one that makes the first in the settings.
pub fn entries(home: &Value) -> Vec<crate::app::Entry> {
    let characters = characters(home);
    if characters.is_empty() && home["character_enabled"] == true {
        return vec![
            crate::app::Entry::new(key(NEW), "キャラクターを作る", |app| {
                // A tap has chosen it already: choosing it again would
                // come back here.
                app.open_character_settings(NEW)
            })
            .icon(naui::ToolbarIcon::Add),
        ];
    }
    characters
        .into_iter()
        .map(|character| {
            let id = character["id"].as_str().unwrap_or_default().to_string();
            let name = character["name"].as_str().unwrap_or_default();
            let (start, edit) = (id.clone(), id.clone());
            crate::app::Entry::new(key(&id), name, move |app| app.show_setup_as(&start))
                .action("設定で変更", move |app| app.edit_character(&edit))
        })
        .collect()
}

/// The name of the character `id` in `home`, or of the first one when
/// there is no such character; `None` when there are no characters.
pub fn name_of(home: &Value, id: &str) -> Option<String> {
    let characters = characters(home);
    characters
        .iter()
        .find(|character| character["id"] == id)
        .or_else(|| characters.first())
        .and_then(|character| character["name"].as_str())
        .map(str::to_string)
}

/// The characters of `home` (from `/api/home`); none when they are off or
/// cannot be read.
pub fn characters(home: &Value) -> Vec<Value> {
    home["characters"].as_array().cloned().unwrap_or_default()
}

/// The voice of the character `id` in `home`, or of the first one when
/// there is no such character; empty when it has none.
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
pub fn voice_of(home: &Value, id: &str) -> String {
    let characters = characters(home);
    characters
        .iter()
        .find(|character| character["id"] == id)
        .or_else(|| characters.first())
        .and_then(|character| character["voice"].as_str())
        .unwrap_or_default()
        .to_string()
}

/// A choice of the character of a new session, selecting `current`; none
/// when there are fewer than two to choose from. Returns the choice and the
/// id of each of its items.
pub fn character_box(app: &App, current: &str) -> naui::Result<Option<(ComboBox, Vec<String>)>> {
    let characters = characters(&app.home_value());
    if characters.len() < 2 {
        return Ok(None);
    }
    let ids: Vec<String> = characters
        .iter()
        .map(|character| character["id"].as_str().unwrap_or_default().to_string())
        .collect();
    let names: Vec<&str> = characters
        .iter()
        .map(|character| character["name"].as_str().unwrap_or_default())
        .collect();
    let combo = app.ui.combo_box()?;
    combo.set_items(&names);
    combo.set_selected(ids.iter().position(|id| id == current).unwrap_or(0));
    combo.set_tooltip(Some("話すキャラクター（記憶はキャラクターごとです）"));
    Ok(Some((combo, ids)))
}

/// The settings page's part for the characters: one character at a time,
/// saved with the page's own button.
pub struct Editor {
    app: Rc<App>,
    holder: Stack,
    /// The character shown, once read.
    form: RefCell<Option<Rc<Form>>>,
    /// Tell the page what happened, under its buttons.
    status: Say,
}

/// Say something on the settings page, in a color.
type Say = Box<dyn Fn(&str, TextColor)>;

impl Editor {
    /// Show the characters in `holder`, saying on the page through
    /// `status`.
    pub fn new(
        app: &Rc<App>,
        holder: &Stack,
        status: impl Fn(&str, TextColor) + 'static,
    ) -> Rc<Self> {
        Rc::new(Self {
            app: Rc::clone(app),
            holder: holder.clone(),
            form: RefCell::new(None),
            status: Box::new(status),
        })
    }

    /// Read the characters and show `chosen` (an id), the first one when it
    /// is `None` or gone, or a new one when there is none yet.
    pub fn show(self: &Rc<Self>, chosen: Option<String>) {
        let this = Rc::clone(self);
        self.app.spawn(async move {
            let read = api::get("/api/characters").await;
            let options = this.app.options().await.map(|options| (*options).clone());
            this.holder.clear();
            this.form.borrow_mut().take();
            match editor(&this, read, &options.unwrap_or_default(), chosen) {
                Ok(page) => this.holder.append(&page),
                Err(error) => crate::platform::log_error(&error.to_string()),
            }
        });
    }

    /// Save the character shown, when it changed. Whether something was
    /// saved; why not, when it could not be.
    pub async fn store(self: &Rc<Self>) -> Result<bool, String> {
        let form = self.form.borrow().clone();
        let Some(form) = form else {
            return Ok(false);
        };
        let change = form.change();
        if change == form.read {
            return Ok(false);
        }
        if change["name"].as_str().is_none_or(str::is_empty) {
            // A new one left empty is not one to make.
            if form.id.is_none() && change["soul"].as_str().is_none_or(str::is_empty) {
                return Ok(false);
            }
            return Err("キャラクターの名前を入力してください".to_string());
        }
        let saved = match &form.id {
            Some(id) => api::put_detailed(&format!("/api/characters/{id}"), &change).await,
            None => api::post_detailed("/api/characters", &change).await,
        }
        .map_err(|(error, _)| error)?;
        // The sidebar's refresh puts the voice into effect.
        self.app.clone().refresh_sidebar().await;
        // Shown again as saved, a new one as one to change.
        self.show(saved["id"].as_str().map(str::to_string).or(form.id.clone()));
        Ok(true)
    }
}

struct Form {
    editor: std::rc::Weak<Editor>,
    /// The character changed here; `None` for one to make.
    id: Option<String>,
    /// What the fields held when shown, to tell whether they changed.
    read: Value,
    name: TextInput,
    soul: TextArea,
    model: ComboBox,
    /// The model of each item of `model`; "" for the default.
    models: Vec<String>,
    #[cfg(target_os = "ios")]
    voice: crate::device::VoiceChoice,
}

/// `options` is what `/api/options` says: the models to choose from.
/// `chosen` is the id of the character to show, or `new` for a new one.
fn editor(
    this: &Rc<Editor>,
    read: Result<Value, String>,
    options: &Value,
    chosen: Option<String>,
) -> naui::Result<Stack> {
    let app = &this.app;
    let ui = &app.ui;
    let page = ui.stack(Orientation::Vertical)?;
    page.set_spacing(10.0);
    page.set_align(Align::Fill);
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
            "キャラクターは無効です。「機能」で character をオンにして再起動すると使えます。",
            TextColor::Secondary,
        )?);
        return Ok(page);
    }
    let characters = read["characters"].as_array().cloned().unwrap_or_default();

    // Which character: one of them, or a new one.
    let new = chosen.as_deref() == Some(NEW) || characters.is_empty();
    let shown = if new {
        None
    } else {
        characters
            .iter()
            .find(|character| character["id"].as_str() == chosen.as_deref())
            .or_else(|| characters.first())
            .cloned()
    };
    if !characters.is_empty() {
        let mut ids: Vec<String> = characters
            .iter()
            .map(|character| character["id"].as_str().unwrap_or_default().to_string())
            .collect();
        let mut names: Vec<String> = characters
            .iter()
            .map(|character| character["name"].as_str().unwrap_or_default().to_string())
            .collect();
        ids.push(NEW.to_string());
        names.push("＋ 新しいキャラクター".to_string());
        let picker = ui.combo_box()?;
        let name_refs: Vec<&str> = names.iter().map(String::as_str).collect();
        picker.set_items(&name_refs);
        let selected = match &shown {
            Some(character) => ids.iter().position(|id| character["id"] == id.as_str()),
            None => Some(ids.len() - 1),
        };
        if let Some(index) = selected {
            picker.set_selected(index);
        }
        picker.set_sizing(Sizing::fill_width());
        let editor = Rc::downgrade(this);
        picker.on_select(move |index| {
            if let (Some(id), Some(editor)) = (ids.get(index), editor.upgrade()) {
                editor.show(Some(id.clone()));
            }
        });
        page.append(&picker);
    }

    let character = shown.clone().unwrap_or(Value::Null);
    let field = |label: &str| -> naui::Result<()> {
        let label = ui.label(label)?;
        label.set_style(TextStyle::Heading);
        page.append(&label);
        Ok(())
    };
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
    let (model, models) = model_choice(
        app,
        options,
        character["model"].as_str().unwrap_or_default(),
    )?;
    page.append(&model);
    #[cfg(target_os = "ios")]
    let voice = {
        field("声")?;
        let voice =
            crate::device::VoiceChoice::new(app, character["voice"].as_str().unwrap_or_default())?;
        page.append(voice.widget());
        voice
    };
    let id = shown
        .as_ref()
        .and_then(|character| character["id"].as_str())
        .map(str::to_string);
    // The first character stays: runs that choose none talk as it.
    let remove = match id.as_deref() {
        Some(id) if id != FIRST => {
            let remove = ui.button("このキャラクターを削除")?;
            // As wide as its text, as the page's buttons are.
            let row = ui.flow()?;
            row.append(&remove);
            page.append(&row);
            Some(remove)
        }
        _ => None,
    };
    let mut form = Form {
        editor: Rc::downgrade(this),
        id,
        read: Value::Null,
        name,
        soul,
        model,
        models,
        #[cfg(target_os = "ios")]
        voice,
    };
    form.read = form.change();
    let form = Rc::new(form);
    // A change is saved with the page's button, which says so.
    let changed = {
        let editor = Rc::downgrade(this);
        move || {
            if let Some(editor) = editor.upgrade() {
                (editor.status)("未保存の変更があります", TextColor::Warning);
            }
        }
    };
    form.name.on_change({
        let changed = changed.clone();
        move |_| changed()
    });
    form.soul.on_change({
        let changed = changed.clone();
        move |_| changed()
    });
    form.model.on_select({
        let changed = changed.clone();
        move |_| changed()
    });
    #[cfg(target_os = "ios")]
    form.voice.widget().on_select({
        let changed = changed.clone();
        move |_| changed()
    });
    if let Some(remove) = remove {
        let name = character["name"].as_str().unwrap_or_default().to_string();
        let form = Rc::clone(&form);
        remove.on_click(move || form.confirm_remove(&name));
    }
    *this.form.borrow_mut() = Some(form);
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
    /// What the fields hold, as `PUT /api/characters/{id}` takes it.
    fn change(&self) -> Value {
        let mut change = Map::new();
        change.insert("name".into(), json!(self.name.text().trim()));
        change.insert("soul".into(), json!(self.soul.text()));
        let model = self
            .model
            .selected()
            .and_then(|index| self.models.get(index).cloned())
            .unwrap_or_default();
        change.insert("model".into(), json!(model));
        #[cfg(target_os = "ios")]
        change.insert("voice".into(), json!(self.voice.chosen()));
        Value::Object(change)
    }

    /// Ask, then remove the character. Its sessions go on as the first one
    /// when they open again.
    fn confirm_remove(self: &Rc<Self>, name: &str) {
        let (Some(id), Some(editor)) = (self.id.clone(), self.editor.upgrade()) else {
            return;
        };
        let Ok(dialog) = editor.app.ui.dialog(&format!("「{name}」を削除しますか？"))
        else {
            return;
        };
        dialog.set_message(
            "元に戻せません。このキャラクターで話していたセッションは、次に開くときから最初のキャラクターで続きます。",
        );
        dialog.set_buttons(DialogButtons::new().primary("削除").cancel("キャンセル"));
        let editor = Rc::downgrade(&editor);
        dialog.on_response(move |response| {
            let Some(editor) = editor.upgrade() else {
                return;
            };
            if response != DialogResponse::Primary {
                return;
            }
            let id = id.clone();
            editor.app.clone().spawn(async move {
                match api::delete(&format!("/api/characters/{id}")).await {
                    Ok(_) => {
                        editor.app.clone().refresh_sidebar().await;
                        (editor.status)("削除しました", TextColor::Success);
                        editor.show(None);
                    }
                    Err(error) => (editor.status)(
                        &format!("削除できませんでした: {error}"),
                        TextColor::Danger,
                    ),
                }
            });
        });
        dialog.open();
    }
}
