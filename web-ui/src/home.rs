//! What ano knows and keeps for the user, from `/api/home`, as groups of
//! the sidebar: ideas and articles of the feed (to rate, mark done, or
//! carry out), active objectives, upcoming routines, spaces, and what is
//! remembered. Each group shows only when its feature is enabled and has
//! something in it; choosing an item shows it in full beside the sidebar.

use crate::{
    api,
    app::{App, Entry, Message},
};
use naui::{Align, Label, Orientation, Padding, Stack, TextColor, TextStyle};
use serde_json::{json, Value};
use std::rc::Rc;

/// The sidebar's groups for `home`, as `/api/home` returns it.
pub fn groups(home: &Value) -> Vec<(Option<&'static str>, Vec<Entry>)> {
    let list = |field: &str| home[field].as_array().cloned().unwrap_or_default();
    let feed = list("feed").into_iter().map(feed_entry).collect();
    let objectives = list("objectives")
        .into_iter()
        .enumerate()
        .map(|(index, objective)| {
            let summary = objective["summary"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            let shown = summary.clone();
            Entry::new(format!("objective:{index}"), &summary, move |app| {
                let key = format!("objective:{index}");
                app.show_page(key, text_page(app, "目標", std::slice::from_ref(&shown)));
            })
        })
        .collect();
    let routines = list("routines")
        .into_iter()
        .enumerate()
        .map(|(index, routine)| {
            let kind = if routine["kind"] == "task" {
                "作業"
            } else {
                "リマインダー"
            };
            let title = routine["title"].as_str().unwrap_or_default().to_string();
            let at = routine["at"].as_str().unwrap_or_default().to_string();
            let detail = format!("{at}（{kind}）");
            let lines = [title.clone(), detail.clone()];
            Entry::new(format!("routine:{index}"), &title, move |app| {
                let key = format!("routine:{index}");
                app.show_page(key, text_page(app, "これからの予定", &lines));
            })
            .detail(detail)
        })
        .collect();
    let spaces = list("spaces")
        .into_iter()
        .map(|space| {
            let name = space["name"].as_str().unwrap_or_default().to_string();
            let title = space["title"].as_str().unwrap_or(&name).to_string();
            let path = format!("/spaces/{name}");
            // A space is a page that ano web serves; the app has no server.
            Entry::new(format!("space:{name}"), &title, move |app| {
                open_tab(app, &path);
                // Opening it in a tab leaves the content as it was.
                app.show(app.shown_key());
            })
            .detail(if crate::platform::IOS {
                "Mac などの ano web で開けます"
            } else {
                "新しいタブで開きます"
            })
            .enabled(!crate::platform::IOS)
        })
        .collect();
    let facts = list("memory");
    let memory = if facts.is_empty() {
        vec![Entry::new("memory".to_string(), "覚えていること", |_| {})
            .detail("まだ何も覚えていません")
            .enabled(false)]
    } else {
        let lines = facts
            .iter()
            .rev()
            .map(|fact| format!("・{}", fact.as_str().unwrap_or_default()))
            .collect::<Vec<_>>();
        vec![
            Entry::new("memory".to_string(), "覚えていること", move |app| {
                app.show_page(
                    "memory".to_string(),
                    text_page(app, "覚えていること", &lines),
                );
            })
            .detail(format!("{} 件", facts.len())),
        ]
    };
    // A group of a feature that is on stays, saying it is empty, as the
    // home page did; a feature that is off sends no list and has no group.
    let on = |field: &str| home[field].is_array();
    let or_empty = |field: &'static str, entries: Vec<Entry>, empty: &'static str| {
        if !on(field) {
            Vec::new()
        } else if entries.is_empty() {
            vec![Entry::new(format!("{field}:none"), empty, |_| {}).enabled(false)]
        } else {
            entries
        }
    };
    vec![
        (
            Some("フィード"),
            or_empty("feed", feed, "新しい提案や記事はありません"),
        ),
        (
            Some("目標"),
            or_empty("objectives", objectives, "進行中の目標はありません"),
        ),
        (
            Some("これからの予定"),
            or_empty("routines", routines, "リマインダーや定期作業はありません"),
        ),
        (
            Some("スペース"),
            or_empty("spaces", spaces, "会話で頼むと、ここに並びます"),
        ),
        // One item, named already.
        (None, if on("memory") { memory } else { Vec::new() }),
    ]
}

fn feed_key(id: &str) -> String {
    format!("feed:{id}")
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

/// An item of the feed: chosen, it shows in full; its menu rates it, marks
/// it done, or carries it out.
fn feed_entry(item: Value) -> Entry {
    let id = item["id"].as_str().unwrap_or_default().to_string();
    let title = item["title"].as_str().unwrap_or_default().to_string();
    let shown = item.clone();
    let mut entry = Entry::new(feed_key(&id), &title, move |app| {
        let key = feed_key(shown["id"].as_str().unwrap_or_default());
        app.show_page(key, feed_page(app, &shown));
    })
    .detail(format!("{}{}", kind_of(&item), rating_of(&item)));
    if let Some(action) = item["action"].as_str() {
        let (id, action) = (id.clone(), action.to_string());
        entry = entry.action("やってみる", move |app| carry_out(app, &id, &action));
    }
    if let Some(url) = item["url"].as_str() {
        let url = url.to_string();
        entry = entry.action("開く", move |app| open_tab(app, &url));
    }
    for (label, change) in actions() {
        let id = id.clone();
        entry = entry.action(label, move |app| update(app, &id, change.clone()));
    }
    entry
}

/// What can be said about an item of the feed.
fn actions() -> [(&'static str, Value); 3] {
    [
        ("👍", json!({"rating": 1})),
        ("👎", json!({"rating": -1})),
        ("済み", json!({"done": true})),
    ]
}

/// A page with `title` and `lines`.
fn text_page(app: &App, title: &str, lines: &[String]) -> naui::Result<Stack> {
    let page = page(app, title)?;
    for line in lines {
        page.append(&text(app, line)?);
    }
    Ok(page)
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

/// One item of the feed in full: its title and text, and what can be done
/// with it.
fn feed_page(app: &Rc<App>, item: &Value) -> naui::Result<Stack> {
    let ui = &app.ui;
    let title = format!(
        "{}：{}{}",
        kind_of(item),
        item["title"].as_str().unwrap_or_default(),
        rating_of(item)
    );
    let page = page(app, &title)?;
    if let Some(body) = item["body"].as_str().filter(|body| !body.is_empty()) {
        page.append(&secondary(app, body)?);
    }
    let buttons = ui.flow()?;
    buttons.set_spacing(8.0, 8.0);
    let id = item["id"].as_str().unwrap_or_default().to_string();
    if let Some(action) = item["action"].as_str() {
        let run = ui.button("やってみる")?;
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
    page.append(&buttons);
    Ok(page)
}

/// Rate or mark the item `id`, then fill the sidebar again; the item shown
/// shows again as it is now, or a word that it is done.
fn update(app: &Rc<App>, id: &str, change: Value) {
    let (app, id) = (Rc::clone(app), id.to_string());
    app.clone().spawn(async move {
        if let Err(error) = api::post(&format!("/api/feed/{id}"), &change).await {
            crate::platform::log_error(&error);
        }
        app.clone().refresh_sidebar().await;
        if app.shown_key() != Some(feed_key(&id)) {
            return;
        }
        let item = app.home_value()["feed"]
            .as_array()
            .and_then(|items| items.iter().find(|item| item["id"] == id.as_str()).cloned());
        match item {
            Some(item) => app.show_page(feed_key(&id), feed_page(&app, &item)),
            None => {
                let done = page(&app, "済みにしました").and_then(|page| {
                    page.append(&secondary(&app, "フィードから外しました。")?);
                    Ok(page)
                });
                app.show_page(String::new(), done);
            }
        }
    });
}

/// Start a session with the default settings, ask it to carry out
/// `action`, and mark the idea done.
fn carry_out(app: &Rc<App>, id: &str, action: &str) {
    let (app, id, action) = (Rc::clone(app), id.to_string(), action.to_string());
    app.clone().spawn(async move {
        let status = match api::post("/api/sessions", &json!({})).await {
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
