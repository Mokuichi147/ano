//! What differs between the browser and the apps outside the screen, which
//! naui draws on all of them: how the API is called, how the page starts
//! again, and where errors go.

pub use imp::*;

/// The app runs on a phone or tablet: a touch screen, a keyboard without
/// Shift+Enter, and the title in the navigation bar.
pub const IOS: bool = cfg!(target_os = "ios");
use naui::{EventResponse, Stack, Ui};

/// Show a message's Markdown `text` in `body`, with naui's own widgets.
///
/// The text is the model's, which a page it read may have steered, so only
/// web and mail links open, and an image shows as a link to it instead of
/// being loaded (its address could carry what the conversation holds).
pub fn show_markdown(ui: &Ui, body: &Stack, text: &str) {
    match naui_markdown::MarkdownView::new(ui, &images_as_links(text)) {
        Ok(view) => {
            view.on_link(|href| {
                if safe_link(href) {
                    EventResponse::Continue
                } else {
                    EventResponse::Handled
                }
            });
            body.append(&view);
        }
        Err(_) => {
            if let Ok(label) = ui.label(text) {
                label.set_wrap(true);
                label.set_selectable(true);
                body.append(&label);
            }
        }
    }
}

/// Whether a link in an answer may open: a web or mail address.
fn safe_link(href: &str) -> bool {
    let scheme = href
        .split_once(':')
        .map(|(scheme, _)| scheme.trim().to_ascii_lowercase());
    matches!(scheme.as_deref(), Some("http" | "https" | "mailto"))
}

/// `text` with each image's `!` escaped, which leaves a link to the image.
fn images_as_links(text: &str) -> String {
    use pulldown_cmark::{Event, Options, Parser, Tag};
    // The options naui-markdown parses with.
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS | Options::ENABLE_STRIKETHROUGH;
    let starts: Vec<usize> = Parser::new_ext(text, options)
        .into_offset_iter()
        .filter_map(|(event, range)| match event {
            Event::Start(Tag::Image { .. }) if text[range.start..].starts_with('!') => {
                Some(range.start)
            }
            _ => None,
        })
        .collect();
    let mut escaped = String::with_capacity(text.len() + starts.len());
    let mut from = 0;
    for start in starts {
        escaped.push_str(&text[from..start]);
        escaped.push('\\');
        from = start;
    }
    escaped.push_str(&text[from..]);
    escaped
}

/// Open `url`: in the browser, in a new tab.
pub fn open_url(ui: &Ui, url: &str) {
    if let Err(error) = ui.open_url(url) {
        log_error(&error.to_string());
    }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use js_sys::futures::JsFuture;
    use wasm_bindgen::{JsCast, JsValue};
    use web_sys::{Headers, Request, RequestInit, Response};

    /// The page runs in the browser, served by `ano web`.
    pub const EMBEDDED: bool = false;

    /// Send a request to the server: the status and the body of its
    /// response, or why there is none.
    pub async fn fetch(
        method: &str,
        path: &str,
        body: Option<String>,
    ) -> Result<(u16, String), String> {
        let window = web_sys::window().ok_or("no window")?;
        let init = RequestInit::new();
        init.set_method(method);
        if let Some(body) = body {
            let headers = Headers::new().map_err(describe)?;
            headers
                .set("Content-Type", "application/json")
                .map_err(describe)?;
            init.set_headers(&headers);
            init.set_body(&JsValue::from_str(&body));
        }
        let request = Request::new_with_str_and_init(path, &init).map_err(describe)?;
        let response: Response = JsFuture::from(window.fetch_with_request(&request))
            .await
            .map_err(describe)?
            .dyn_into()
            .map_err(describe)?;
        let text = JsFuture::from(response.text().map_err(describe)?)
            .await
            .map_err(describe)?
            .as_string()
            .unwrap_or_default();
        Ok((response.status(), text))
    }

    fn describe(error: JsValue) -> String {
        error
            .as_string()
            .or_else(|| {
                error
                    .dyn_ref::<js_sys::Error>()
                    .map(|error| String::from(error.message()))
            })
            .unwrap_or_else(|| "request failed".to_string())
    }

    /// Whether the page may use the clipboard: the browser offers it only
    /// in a secure context (https or this computer).
    pub fn can_copy() -> bool {
        web_sys::window().is_some_and(|window| window.is_secure_context())
    }

    /// Start the page again, as after ano web restarted.
    pub fn reload() {
        if let Some(window) = web_sys::window() {
            let _ = window.location().reload();
        }
    }

    /// Without the token (401), the page reloads, which shows how to get in.
    pub fn unauthorized() {
        reload();
    }

    pub fn log_error(text: &str) {
        web_sys::console::error_1(&text.into());
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use crate::host::{self, Response};
    use std::cell::RefCell;

    /// The screens run in an app, with ano inside it and without a server's
    /// own pages.
    pub const EMBEDDED: bool = true;

    /// Send a request to the ano inside the app.
    pub async fn fetch(
        method: &str,
        path: &str,
        body: Option<String>,
    ) -> Result<(u16, String), String> {
        let (sender, receiver) = futures_channel::oneshot::channel();
        let sender = RefCell::new(Some(sender));
        let mut status = 0;
        let mut bytes = Vec::new();
        let headers = if body.is_some() {
            vec![("content-type".to_string(), "application/json".to_string())]
        } else {
            Vec::new()
        };
        let finish = move |result: Result<(u16, String), String>| {
            if let Some(sender) = sender.borrow_mut().take() {
                sender.send(result).ok();
            }
        };
        let request = host::get().send(
            method,
            path,
            &headers,
            body.map(String::into_bytes).unwrap_or_default(),
            Box::new(move |response| match response {
                Response::Head(head) => status = head,
                Response::Body(chunk) => bytes.extend_from_slice(&chunk),
                Response::End => finish(Ok((status, String::from_utf8_lossy(&bytes).into_owned()))),
                Response::Error(error) => finish(Err(error)),
            }),
        );
        let result = receiver
            .await
            .unwrap_or_else(|_| Err("the request ended without an answer".into()));
        drop(request);
        result
    }

    pub fn can_copy() -> bool {
        true
    }

    /// Build the screens again, as after ano restarted.
    pub fn reload() {
        host::reload();
    }

    /// The app needs no token.
    pub fn unauthorized() {}

    pub fn log_error(text: &str) {
        eprintln!("error: {text}");
    }
}
