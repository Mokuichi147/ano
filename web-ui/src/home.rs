//! What ano knows and keeps for the user, from `/api/home`: ideas and
//! articles of the feed (to rate, mark done, or carry out), active
//! objectives, upcoming routines, spaces, and what is remembered. Each
//! enabled feature has one fixed item at the top of the sidebar, above the
//! sessions; choosing it opens its page beside the sidebar.

use crate::{
    api,
    app::{App, Entry, Message},
    devices::Place,
};
use naui::{Align, ButtonRole, Label, Orientation, Padding, Stack, TextColor, TextStyle};
use serde_json::{json, Value};
use std::rc::Rc;

/// A feature of `/api/home`: its field, its name, and what its page says
/// when it has nothing.
struct Feature {
    field: &'static str,
    title: &'static str,
    empty: &'static str,
}

const FEATURES: [Feature; 5] = [
    Feature {
        field: "feed",
        title: "フィード",
        empty: "新しい提案や記事はありません。",
    },
    Feature {
        field: "objectives",
        title: "目標",
        empty: "進行中の目標はありません。",
    },
    Feature {
        field: "routines",
        title: "これからの予定",
        empty: "リマインダーや定期作業はありません。",
    },
    Feature {
        field: "spaces",
        title: "スペース",
        empty: "会話で頼むと、ここに並びます。",
    },
    Feature {
        field: "memory",
        title: "覚えていること",
        empty: "まだ何も覚えていません。",
    },
];

fn page_key(field: &str) -> String {
    format!("page:{field}")
}

/// The sidebar's items for `home`, as `/api/home` returns it: one for each
/// feature that is on (a feature that is off sends no list), on one line so
/// that the sessions below keep the room; only the feed counts what is
/// unread in it.
pub fn entries(home: &Value) -> Vec<Entry> {
    FEATURES
        .iter()
        .filter_map(|feature| {
            let count = home[feature.field].as_array()?.len();
            let field = feature.field;
            let entry = Entry::new(page_key(field), feature.title, move |app| {
                show_feature(app, field)
            });
            Some(if field == "feed" && count > 0 {
                entry.detail(format!("未読 {count} 件"))
            } else {
                entry
            })
        })
        .collect()
}

/// Show the page of the feature `field`, as `/api/home` returned it last.
fn show_feature(app: &Rc<App>, field: &str) {
    let Some(feature) = FEATURES.iter().find(|feature| feature.field == field) else {
        return;
    };
    let items = app.home_value()[field]
        .as_array()
        .cloned()
        .unwrap_or_default();
    // With several characters, each remembers its own facts.
    let by_character = app.home_value()["character_memory"]
        .as_array()
        .filter(|list| field == "memory" && list.len() > 1)
        .cloned();
    if let Some(characters) = by_character {
        let page = page(app, feature.title).and_then(|page| {
            for character in &characters {
                let name = character["name"].as_str().unwrap_or_default();
                let heading = app.ui.label(name)?;
                heading.set_style(TextStyle::Heading);
                page.append(&heading);
                let facts = character["facts"].as_array().cloned().unwrap_or_default();
                if facts.is_empty() {
                    page.append(&secondary(app, feature.empty)?);
                }
                for fact in &facts {
                    page.append(&app.ui.separator(Orientation::Horizontal)?);
                    page.append(&one_line(app, fact.as_str().unwrap_or_default())?);
                }
            }
            Ok(page)
        });
        app.show_page(page_key(field), page);
        return;
    }
    let page = page(app, feature.title).and_then(|page| {
        if items.is_empty() {
            page.append(&secondary(app, feature.empty)?);
        }
        for item in &items {
            let shown = match field {
                "feed" => feed_item(app, item)?,
                "objectives" => one_line(app, item["summary"].as_str().unwrap_or_default())?,
                "routines" => routine(app, item)?,
                "spaces" => space(app, item)?,
                _ => one_line(app, item.as_str().unwrap_or_default())?,
            };
            page.append(&app.ui.separator(Orientation::Horizontal)?);
            page.append(&shown);
        }
        Ok(page)
    });
    app.show_page(page_key(field), page);
}

/// A part of a page: lines one under the other.
fn block(app: &App) -> naui::Result<Stack> {
    let block = app.ui.stack(Orientation::Vertical)?;
    block.set_spacing(6.0);
    block.set_align(Align::Fill);
    Ok(block)
}

fn one_line(app: &App, content: &str) -> naui::Result<Stack> {
    let block = block(app)?;
    block.append(&text(app, content)?);
    Ok(block)
}

/// A reminder or a task: what it is, and when.
fn routine(app: &App, routine: &Value) -> naui::Result<Stack> {
    let kind = if routine["kind"] == "task" {
        "作業"
    } else {
        "リマインダー"
    };
    let block = block(app)?;
    block.append(&text(app, routine["title"].as_str().unwrap_or_default())?);
    let at = routine["at"].as_str().unwrap_or_default();
    block.append(&secondary(app, &format!("{at}（{kind}）"))?);
    Ok(block)
}

/// A space: a page that ano web serves, opened in a tab; the app has no
/// server, so it only says where it can be opened.
fn space(app: &Rc<App>, space: &Value) -> naui::Result<Stack> {
    let name = space["name"].as_str().unwrap_or_default();
    let title = space["title"].as_str().unwrap_or(name);
    let block = block(app)?;
    block.append(&text(app, title)?);
    if crate::platform::EMBEDDED {
        block.append(&secondary(app, "ano web で開けます")?);
    } else {
        let open = app.ui.button("新しいタブで開く")?;
        let (app, path) = (Rc::clone(app), format!("/spaces/{name}"));
        open.on_click(move || open_tab(&app, &path));
        block.append(&open);
    }
    Ok(block)
}

fn kind_of(item: &Value) -> &'static str {
    match item["kind"].as_str() {
        Some("idea") => "提案",
        Some("article") => "記事",
        _ => "報告",
    }
}

fn rating_of(item: &Value) -> &'static str {
    match item["rating"].as_i64() {
        Some(1) => " 👍",
        Some(-1) => " 👎",
        _ => "",
    }
}

/// What can be said about an item of the feed.
fn actions() -> [(&'static str, Value); 3] {
    [
        ("👍", json!({"rating": 1})),
        ("👎", json!({"rating": -1})),
        ("済み", json!({"done": true})),
    ]
}

fn page(app: &App, title: &str) -> naui::Result<Stack> {
    let page = app.ui.stack(Orientation::Vertical)?;
    page.set_spacing(10.0);
    page.set_padding(Padding::all(16.0));
    page.set_align(Align::Fill);
    let heading = app.ui.label(title)?;
    heading.set_style(TextStyle::Title);
    heading.set_wrap(true);
    page.append(&heading);
    Ok(page)
}

fn text(app: &App, content: &str) -> naui::Result<Label> {
    let label = app.ui.label(content)?;
    label.set_selectable(true);
    label.set_wrap(true);
    Ok(label)
}

fn secondary(app: &App, content: &str) -> naui::Result<Label> {
    let label = text(app, content)?;
    label.set_color(TextColor::Secondary);
    Ok(label)
}

/// One item of the feed: its title and text, and what can be done with it.
fn feed_item(app: &Rc<App>, item: &Value) -> naui::Result<Stack> {
    let ui = &app.ui;
    let block = block(app)?;
    let title = text(app, item["title"].as_str().unwrap_or_default())?;
    title.set_style(TextStyle::Heading);
    block.append(&title);
    block.append(&secondary(
        app,
        &format!("{}{}", kind_of(item), rating_of(item)),
    )?);
    if let Some(body) = item["body"].as_str().filter(|body| !body.is_empty()) {
        block.append(&text(app, body)?);
    }
    let buttons = ui.flow()?;
    buttons.set_spacing(8.0, 8.0);
    let id = item["id"].as_str().unwrap_or_default().to_string();
    if let Some(action) = item["action"].as_str() {
        let run = ui.button("やってみる")?;
        run.set_role(ButtonRole::Primary);
        run.set_tooltip(Some(action));
        let (app, id, action) = (Rc::clone(app), id.clone(), action.to_string());
        run.on_click(move || carry_out(&app, &id, &action));
        buttons.append(&run);
    }
    if let Some(url) = item["url"].as_str() {
        let open = ui.button("開く")?;
        let (app, url) = (Rc::clone(app), url.to_string());
        open.on_click(move || open_tab(&app, &url));
        buttons.append(&open);
    }
    for (label, change) in actions() {
        let button = ui.button(label)?;
        let (app, id) = (Rc::clone(app), id.clone());
        button.on_click(move || update(&app, &id, change.clone()));
        buttons.append(&button);
    }
    block.append(&buttons);
    Ok(block)
}

/// Rate or mark the item `id`, then fill the sidebar again and, if the
/// feed is shown, show it again as it is now.
fn update(app: &Rc<App>, id: &str, change: Value) {
    let (app, id) = (Rc::clone(app), id.to_string());
    app.clone().spawn(async move {
        if let Err(error) = api::post(&format!("/api/feed/{id}"), &change).await {
            crate::platform::log_error(&error);
        }
        app.clone().refresh_sidebar().await;
        if app.shown_key() == Some(page_key("feed")) {
            show_feature(&app, "feed");
        }
    });
}

/// Start a session as the next one would start, ask it to carry out
/// `action`, and mark the idea done.
fn carry_out(app: &Rc<App>, id: &str, action: &str) {
    let (app, id, action) = (Rc::clone(app), id.to_string(), action.to_string());
    app.clone().spawn(async move {
        // In the folder and with the preset chosen last, on this device,
        // whose feed it is.
        let body = match app.options().await {
            Ok(options) => {
                let choice = app.last_choice(&Place::here(), &options);
                crate::setup::new_session(
                    &options,
                    &choice.workspace,
                    &choice.preset,
                    // A character removed since it was chosen gives way
                    // to the first one.
                    if crate::character::characters(&app.home_value())
                        .iter()
                        .any(|character| character["id"] == choice.character.as_str())
                    {
                        &choice.character
                    } else {
                        crate::character::FIRST
                    },
                )
            }
            Err(_) => json!({}),
        };
        let status = match api::post("/api/sessions", &body).await {
            Ok(status) => status,
            Err(error) => {
                // Shown above the form, which can start a session another way.
                app.show_setup(Some(Message::error(format!(
                    "提案を始められませんでした: {error}"
                ))));
                return;
            }
        };
        let session = status["id"].as_str().unwrap_or_default();
        if let Err(error) = api::post(
            &format!("/api/sessions/{session}/messages"),
            &json!({"text": action}),
        )
        .await
        {
            crate::platform::log_error(&error);
        }
        api::post(&format!("/api/feed/{id}"), &json!({"done": true}))
            .await
            .ok();
        app.open_session(&status);
    });
}

fn open_tab(app: &App, url: &str) {
    crate::platform::open_url(&app.ui, url);
}
