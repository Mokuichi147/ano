//! The app's screens: `ano web`'s UI (web-ui) built with naui, talking to
//! the ano that runs here. naui draws them with the widgets of the OS:
//! UIKit on iPhone and iPad, AppKit on macOS, WinUI 3 on Windows, and GTK on
//! Linux. [`run`] does not return until the window closes.
//!
//! On iOS, Swift's `main` hands over to `ano_main`. The Swift side keeps
//! speech, dictation, and the keychain; the UI calls it through
//! `ano_native_call` and hears from it through `ano_native_event`. The
//! desktop app (apps/desktop) has no such side.

use crate::{build_request, lock, respond_to, start, StartOptions, CORE};
use ano_web_ui::{Host, Response};
use serde_json::Value;
#[cfg(target_os = "ios")]
use std::ffi::{c_char, c_void, CStr, CString};
use std::{
    any::Any,
    cell::RefCell,
    collections::BTreeMap,
    rc::Rc,
    sync::{Mutex, OnceLock},
};
use tokio::sync::oneshot;

#[cfg(target_os = "ios")]
extern "C" {
    /// Defined in Swift: answers `{"op": ...}` with JSON, in a string to
    /// free with `free`.
    fn ano_native_call(call: *const c_char) -> *mut c_char;
    fn free(pointer: *mut c_void);
}

/// What the app started ano with, to start it again with other API keys.
static OPTIONS: Mutex<Option<StartOptions>> = Mutex::new(None);

/// Carries what Swift reports to the UI thread.
static NATIVE_EVENTS: OnceLock<naui::Sender<String>> = OnceLock::new();

type OnNative = Box<dyn FnMut(Value)>;

thread_local! {
    static ON_NATIVE: RefCell<Option<OnNative>> = const { RefCell::new(None) };
}

struct AppHost {
    tasks: naui::Tasks,
}

/// Ends a request when dropped.
struct Request(Option<oneshot::Sender<()>>);

impl Drop for Request {
    fn drop(&mut self) {
        if let Some(cancel) = self.0.take() {
            cancel.send(()).ok();
        }
    }
}

impl Host for AppHost {
    fn send(
        &self,
        method: &str,
        path: &str,
        headers: &[(String, String)],
        body: Vec<u8>,
        mut on_response: Box<dyn FnMut(Response)>,
    ) -> Box<dyn Any> {
        let headers: BTreeMap<String, String> = headers.iter().cloned().collect();
        let request = build_request(method, path, &headers, body);
        let sender = self
            .tasks
            .channel(move |response: Response| on_response(response));
        let (cancel, cancelled) = oneshot::channel();
        CORE.runtime.spawn(async move {
            match request {
                Ok(request) => {
                    respond_to(request, cancelled, |response| {
                        sender.send(response).ok();
                    })
                    .await
                }
                Err(error) => {
                    sender.send(Response::Error(format!("{error:#}"))).ok();
                }
            }
        });
        Box::new(Request(Some(cancel)))
    }

    #[cfg(not(target_os = "ios"))]
    fn native(&self, _call: &Value) -> Value {
        Value::Null
    }

    #[cfg(target_os = "ios")]
    fn native(&self, call: &Value) -> Value {
        let Ok(call) = CString::new(call.to_string()) else {
            return Value::Null;
        };
        // SAFETY: Swift answers with a NUL-terminated string from strdup,
        // or null.
        unsafe {
            let answer = ano_native_call(call.as_ptr());
            if answer.is_null() {
                return Value::Null;
            }
            let text = CStr::from_ptr(answer).to_string_lossy().into_owned();
            free(answer.cast());
            serde_json::from_str(&text).unwrap_or(Value::Null)
        }
    }

    fn on_native(&self, on_event: Box<dyn FnMut(Value)>) {
        ON_NATIVE.with(|slot| *slot.borrow_mut() = Some(on_event));
    }

    fn restart(
        &self,
        environment: Option<BTreeMap<String, String>>,
        set_aside_config: bool,
        done: Box<dyn FnOnce(Result<(), String>)>,
    ) {
        let Some(mut options) = lock(&OPTIONS).clone() else {
            done(Err("ano has not started".into()));
            return;
        };
        if let Some(environment) = environment {
            options.environment = environment;
        }
        *lock(&OPTIONS) = Some(options.clone());
        let done = RefCell::new(Some(done));
        let sender = self.tasks.channel(move |result: Result<(), String>| {
            if let Some(done) = done.borrow_mut().take() {
                done(result);
            }
        });
        CORE.runtime.spawn(async move {
            if set_aside_config {
                if let Err(error) = set_aside(&options.config) {
                    sender.send(Err(error)).ok();
                    return;
                }
            }
            let result = start(options).await.map_err(|error| format!("{error:#}"));
            sender.send(result).ok();
        });
    }
}

/// Move the config file aside, so ano starts with the defaults.
fn set_aside(config: &std::path::Path) -> Result<(), String> {
    if !config.exists() {
        return Ok(());
    }
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default();
    let aside = config.with_file_name(format!("config.broken-{seconds}.toml"));
    std::fs::rename(config, &aside)
        .map_err(|error| format!("{} を退避できませんでした: {error}", config.display()))
}

/// # Safety
/// `options_json` is a NUL-terminated string. Call it from the main thread.
#[cfg(target_os = "ios")]
#[no_mangle]
pub unsafe extern "C" fn ano_main(options_json: *const c_char) {
    let options: Result<StartOptions, String> = CStr::from_ptr(options_json)
        .to_str()
        .map_err(|error| error.to_string())
        .and_then(|json| serde_json::from_str(json).map_err(|error| error.to_string()));
    let options = match options {
        Ok(options) => options,
        Err(error) => {
            eprintln!("error: the app's options are broken: {error}");
            std::process::exit(1);
        }
    };
    if let Err(error) = run(options) {
        eprintln!("error: {error}");
    }
}

/// Start ano with `options` and show the screens in a window of their own.
/// Call it from the main thread; it returns when the app ends.
pub fn run(options: StartOptions) -> naui::Result<()> {
    *lock(&OPTIONS) = Some(options.clone());
    // Requests wait for ano to start: they read `running`, which the
    // start holds from here.
    let running = CORE.runtime.block_on(CORE.running.write());
    CORE.runtime.spawn(crate::start_with(running, options));
    naui::run(naui::Settings::new("ano"), |ui| {
        let sender = ui.tasks().channel(|event: String| {
            let Ok(event) = serde_json::from_str::<Value>(&event) else {
                return;
            };
            // Taken out while it runs, so it may report again.
            let on_native = ON_NATIVE.with(|slot| slot.borrow_mut().take());
            if let Some(mut on_native) = on_native {
                on_native(event);
                ON_NATIVE.with(|slot| {
                    let mut slot = slot.borrow_mut();
                    if slot.is_none() {
                        *slot = Some(on_native);
                    }
                });
            }
        });
        NATIVE_EVENTS.set(sender).ok();
        let host = Rc::new(AppHost { tasks: ui.tasks() });
        ano_web_ui::start(ui, host)
    })
}

/// What the Swift side reports: `{"event": ...}`. Any thread.
///
/// # Safety
/// `event_json` is a NUL-terminated string.
#[cfg(target_os = "ios")]
#[no_mangle]
pub unsafe extern "C" fn ano_native_event(event_json: *const c_char) {
    if event_json.is_null() {
        return;
    }
    let event = CStr::from_ptr(event_json).to_string_lossy().into_owned();
    if let Some(sender) = NATIVE_EVENTS.get() {
        sender.send(event).ok();
    }
}
