//! The characters: the sidebar lists them, and choosing one starts a
//! session with it; the settings page changes them. For each character the
//! page has the name and soul the agent takes on, the model its new
//! sessions use, and in the iOS app the voice its replies are read aloud
//! in; and it makes and removes characters. A change is saved with
//! `PUT /api/characters/{id}`, which keeps what it leaves out, so the
//! browser, which has no voices, keeps the app's.

use crate::{api, app::App};
use naui::{
    Align, ButtonRole, ComboBox, Label, Orientation, Padding, Sizing, Stack, TextArea, TextColor,
    TextInput, TextStyle,
};
use serde_json::{json, Map, Value};
use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    rc::Rc,
};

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

/// The id and the name of each character of this device.
pub fn choices(app: &App) -> Vec<(String, String)> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    characters(&app.home_value())
        .iter()
        .map(|character| (text(&character["id"]), text(&character["name"])))
        .collect()
}

/// A box to choose one of [`choices`] in.
pub fn character_box(app: &App) -> naui::Result<ComboBox> {
    let combo = app.ui.combo_box()?;
    combo.set_tooltip(Some("話すキャラクター（記憶はキャラクターごとです）"));
    Ok(combo)
}

/// The settings page's part for the characters, laid out as the file's
/// named tables are: a folded section with a folded entry for each
/// character, and a name to add one. Saved with the page's own button.
pub struct Editor {
    app: Rc<App>,
    holder: Stack,
    /// The characters shown and added, once read.
    forms: RefCell<Vec<Rc<Form>>>,
    /// What is open: [`SECTION`] and the ids of characters; kept when they
    /// are shown again.
    open: RefCell<HashSet<String>>,
    /// Tell the page what happened, under its buttons.
    status: Say,
}

/// Say something on the settings page, in a color.
type Say = Box<dyn Fn(&str, TextColor)>;

/// The key of the section, among what is open.
const SECTION: &str = "";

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
            forms: RefCell::new(Vec::new()),
            open: RefCell::new(HashSet::new()),
            status: Box::new(status),
        })
    }

    /// Read the characters and show them, the section and `chosen` (an id,
    /// or `new` for none) open when it is given, as well as what was open
    /// before.
    pub fn show(self: &Rc<Self>, chosen: Option<String>) {
        if let Some(chosen) = chosen {
            let mut open = self.open.borrow_mut();
            open.insert(SECTION.to_string());
            open.insert(chosen);
        }
        let this = Rc::clone(self);
        self.app.spawn(async move {
            let read = api::get("/api/characters").await;
            let options = this.app.options().await.map(|options| (*options).clone());
            this.holder.clear();
            this.forms.borrow_mut().clear();
            match editor(&this, read, &options.unwrap_or_default()) {
                Ok(page) => this.holder.append(&page),
                Err(error) => crate::platform::log_error(&error.to_string()),
            }
        });
    }

    /// Save what changed: remove, change and make characters. Whether
    /// something was saved; why not, when it could not be.
    pub async fn store(self: &Rc<Self>) -> Result<bool, String> {
        let forms = self.forms.borrow().clone();
        // Checked first, so that nothing is half saved for a missing name.
        for form in &forms {
            if !form.removed.get() && form.change()["name"].as_str().is_none_or(str::is_empty) {
                return Err("キャラクターの名前を入力してください".to_string());
            }
        }
        let mut saved = false;
        for form in forms {
            let saving = match (&form.id, form.removed.get()) {
                (Some(id), true) => api::delete(&format!("/api/characters/{id}"))
                    .await
                    .map(|_| Value::Null),
                (None, true) => continue,
                (Some(id), false) => {
                    // Only what changed: the rest may have come from another
                    // device since.
                    let change = form.changed();
                    if change == json!({}) {
                        continue;
                    }
                    api::put_detailed(&format!("/api/characters/{id}"), &change)
                        .await
                        .map_err(|(error, _)| error)
                }
                (None, false) => api::post_detailed("/api/characters", &form.change())
                    .await
                    .map_err(|(error, _)| error),
            };
            let done = saving?;
            // One made stays open, as one to change.
            if let Some(id) = done["id"].as_str() {
                self.open.borrow_mut().insert(id.to_string());
            }
            saved = true;
        }
        if saved {
            // The sidebar's refresh puts the voice into effect.
            self.app.clone().refresh_sidebar().await;
            self.show(None);
        }
        Ok(saved)
    }

    /// Show the characters as they are now, unless something is not saved;
    /// whether it is so.
    pub fn read_again(self: &Rc<Self>) -> bool {
        let unsaved = self.forms.borrow().iter().any(|form| {
            // One to make, or one to remove.
            form.id.is_none() || form.removed.get() || form.changed() != json!({})
        });
        if !unsaved {
            self.show(None);
        }
        unsaved
    }

    /// Say that there is something to save.
    fn changed(&self) {
        (self.status)("未保存の変更があります", TextColor::Warning);
    }
}

struct Form {
    /// The character changed here; `None` for one to make.
    id: Option<String>,
    /// What the fields held when shown, to tell whether they changed.
    read: Value,
    /// Removed on the page, to be removed on saving.
    removed: Cell<bool>,
    name: TextInput,
    soul: TextArea,
    model: ComboBox,
    /// The model of each item of `model`; "" for the default.
    models: Vec<String>,
    #[cfg(target_os = "ios")]
    voice: crate::device::VoiceChoice,
}

/// `options` is what `/api/options` says: the models to choose from.
fn editor(this: &Rc<Editor>, read: Result<Value, String>, options: &Value) -> naui::Result<Stack> {
    let app = &this.app;
    let ui = &app.ui;
    let page = ui.stack(Orientation::Vertical)?;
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
    let inner = ui.stack(Orientation::Vertical)?;
    inner.set_spacing(6.0);
    inner.set_padding(Padding::all(8.0));
    inner.set_align(Align::Fill);
    for character in &characters {
        inner.append(&entry(this, character, options)?);
    }
    // Added here and made on saving.
    let added = ui.stack(Orientation::Vertical)?;
    added.set_spacing(6.0);
    added.set_align(Align::Fill);
    inner.append(&added);
    let add = ui.stack(Orientation::Horizontal)?;
    add.set_spacing(8.0);
    add.set_align(Align::Center);
    let name = ui.text_input("")?;
    name.set_placeholder("新しい名前");
    name.set_accessible_label(Some("追加するキャラクターの名前"));
    name.set_sizing(Sizing::fill_width().max_width(280.0));
    let button = ui.button("追加")?;
    add.append(&name);
    add.append(&button);
    inner.append(&add);
    button.on_click({
        let (editor, options) = (Rc::downgrade(this), options.clone());
        move || {
            let Some(editor) = editor.upgrade() else {
                return;
            };
            let new = name.text().trim().to_string();
            if new.is_empty() {
                (editor.status)("追加する名前を入力してください", TextColor::Danger);
                return;
            }
            match entry(&editor, &json!({ "name": new }), &options) {
                Ok(shown) => {
                    added.append(&shown);
                    name.set_text("");
                    editor.changed();
                }
                Err(error) => crate::platform::log_error(&error.to_string()),
            }
        }
    });
    page.append(&framed(
        app,
        &folded(this, "キャラクター", SECTION.to_string(), &inner)?,
    )?);
    Ok(page)
}

/// `content` folded under `title`, open while `key` is among what is open.
fn folded(this: &Rc<Editor>, title: &str, key: String, content: &Stack) -> naui::Result<Stack> {
    let ui = &this.app.ui;
    let wrapper = ui.stack(Orientation::Vertical)?;
    wrapper.set_align(Align::Fill);
    let expander = ui.expander(title)?;
    expander.set_sizing(Sizing::fill_width());
    expander.set_child(content);
    expander.set_expanded(this.open.borrow().contains(&key));
    let editor = Rc::downgrade(this);
    expander.on_toggle(move |open| {
        if let Some(editor) = editor.upgrade() {
            let mut shown = editor.open.borrow_mut();
            if open {
                shown.insert(key.clone());
            } else {
                shown.remove(&key);
            }
        }
    });
    wrapper.append(&expander);
    Ok(wrapper)
}

/// `content` in a frame of its own, as the settings' sections are.
fn framed(app: &App, content: &Stack) -> naui::Result<Stack> {
    let frame = app.ui.group("")?;
    frame.set_padding(Padding::all(4.0));
    frame.set_child(content);
    let outer = app.ui.stack(Orientation::Vertical)?;
    outer.set_align(Align::Fill);
    outer.append(&frame);
    Ok(outer)
}

/// The folded entry of `character`; one without an id is one to make,
/// shown open.
fn entry(this: &Rc<Editor>, character: &Value, options: &Value) -> naui::Result<Stack> {
    let app = &this.app;
    let ui = &app.ui;
    let inner = ui.stack(Orientation::Vertical)?;
    inner.set_spacing(10.0);
    inner.set_padding(Padding::all(8.0));
    inner.set_align(Align::Fill);
    let field = |label: &str| -> naui::Result<()> {
        let label = ui.label(label)?;
        label.set_style(TextStyle::Heading);
        inner.append(&label);
        Ok(())
    };
    let title = character["name"].as_str().unwrap_or_default().to_string();
    field("名前")?;
    let name = ui.text_input(&title)?;
    name.set_placeholder("例: ミラ");
    inner.append(&name);
    field("人柄と話し方")?;
    let soul = ui.text_area(character["soul"].as_str().unwrap_or_default())?;
    soul.set_sizing(Sizing::fill_width().min_height(160.0));
    soul.set_placeholder("例: 明るく、短く話す。敬語は使わない。");
    inner.append(&soul);
    field("モデル")?;
    let (model, models) = model_choice(
        app,
        options,
        character["model"].as_str().unwrap_or_default(),
    )?;
    inner.append(&model);
    #[cfg(target_os = "ios")]
    let voice = {
        field("声")?;
        let voice =
            crate::device::VoiceChoice::new(app, character["voice"].as_str().unwrap_or_default())?;
        inner.append(voice.widget());
        voice
    };
    let id = character["id"].as_str().map(str::to_string);
    // The first character stays: runs that choose none talk as it.
    let remove = if id.as_deref() == Some(FIRST) {
        None
    } else {
        let actions = ui.stack(Orientation::Horizontal)?;
        let remove = ui.button("削除")?;
        remove.set_role(ButtonRole::Destructive);
        remove.set_accessible_label(Some(&format!("「{title}」を削除")));
        remove.set_tooltip(Some("保存すると削除されます"));
        actions.append(&remove);
        inner.append(&actions);
        Some(remove)
    };
    let key = id.clone().unwrap_or_else(|| NEW.to_string());
    if id.is_none() {
        this.open.borrow_mut().insert(key.clone());
    }
    let shown = framed(app, &folded(this, &title, key, &inner)?)?;
    let mut form = Form {
        id,
        read: Value::Null,
        removed: Cell::new(false),
        name,
        soul,
        model,
        models,
        #[cfg(target_os = "ios")]
        voice,
    };
    // One to make has nothing to compare with.
    if form.id.is_some() {
        form.read = form.change();
    }
    let form = Rc::new(form);
    // A change is saved with the page's button, which says so.
    let changed = {
        let editor = Rc::downgrade(this);
        move || {
            if let Some(editor) = editor.upgrade() {
                editor.changed();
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
        let (form, shown) = (Rc::clone(&form), shown.clone());
        remove.on_click(move || {
            form.removed.set(true);
            shown.set_visible(false);
            changed();
        });
    }
    this.forms.borrow_mut().push(form);
    Ok(shown)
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
    let mut labels = crate::chat::choice_labels(options);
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
    /// What of [`Form::change`] is not as it was read.
    fn changed(&self) -> Value {
        let mut change = self.change();
        if let Some(fields) = change.as_object_mut() {
            fields.retain(|field, value| self.read[field.as_str()] != *value);
        }
        change
    }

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
}
