//! What an app gives the UI: the ano inside it, and on iOS the Swift side's
//! speech, dictation, and keychain. apps/bridge implements [`Host`] and
//! calls [`start`] from naui's `run`.

use naui::{Ui, Window};
use serde_json::Value;
use std::{
    any::Any,
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
};

/// A part of the response to [`Host::send`]: the status, then the body in
/// pieces, then the end; or why there is no response.
pub enum Response {
    Head(u16),
    Body(Vec<u8>),
    End,
    Error(String),
}

/// Called on the UI thread.
pub type OnResponse = Box<dyn FnMut(Response)>;

pub trait Host {
    /// Send a request to ano's web API (docs/web.md). `on_response` is
    /// called on the UI thread. Dropping the returned value ends the
    /// request; an event stream lasts until then.
    fn send(
        &self,
        method: &str,
        path: &str,
        headers: &[(String, String)],
        body: Vec<u8>,
        on_response: OnResponse,
    ) -> Box<dyn Any>;

    /// Call the Swift side: `{"op": ...}`, answered at once. Only the iOS
    /// app has one; elsewhere this answers `null`.
    fn native(&self, call: &Value) -> Value;

    /// Have `on_event` called on the UI thread with what the Swift side
    /// reports, such as the words heard so far.
    fn on_native(&self, on_event: Box<dyn FnMut(Value)>);

    /// Start ano again: with `environment` as its environment variables
    /// (API keys) when given, and with the config file moved aside first
    /// when `set_aside_config`. `done` is called on the UI thread.
    fn restart(
        &self,
        environment: Option<BTreeMap<String, String>>,
        set_aside_config: bool,
        done: Box<dyn FnOnce(Result<(), String>)>,
    );
}

type OnEvent = Rc<RefCell<dyn FnMut(&Value)>>;

struct Listener {
    id: u64,
    on_event: OnEvent,
}

thread_local! {
    static HOST: RefCell<Option<Rc<dyn Host>>> = RefCell::new(None);
    static WINDOW: RefCell<Option<(Ui, Window)>> = const { RefCell::new(None) };
    static LISTENERS: RefCell<Vec<Listener>> = const { RefCell::new(Vec::new()) };
    static NEXT_LISTENER: Cell<u64> = const { Cell::new(1) };
}

/// Show the app's screens in `ui`, with `host` behind them.
pub fn start(ui: &Ui, host: Rc<dyn Host>) -> naui::Result<()> {
    host.on_native(Box::new(|event| dispatch(&event)));
    HOST.with(|slot| *slot.borrow_mut() = Some(host));
    let window = ui.window("ano", 1024.0, 768.0)?;
    WINDOW.with(|slot| *slot.borrow_mut() = Some((ui.clone(), window.clone())));
    crate::app::build_in(ui, &window)?;
    window.show();
    Ok(())
}

pub fn get() -> Rc<dyn Host> {
    HOST.with(|host| host.borrow().clone())
        .expect("the host is set before the screens are built")
}

/// Build the screens again in the window.
pub fn reload() {
    let Some((ui, window)) = WINDOW.with(|slot| slot.borrow().clone()) else {
        return;
    };
    // Not inside the callback that asked for it, which belongs to the
    // screens being replaced.
    ui.tasks()
        .clone()
        .after(std::time::Duration::ZERO, move || {
            if let Err(error) = crate::app::build_in(&ui, &window) {
                crate::platform::log_error(&error.to_string());
            }
        });
}

/// Call the Swift side.
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
pub fn native(call: Value) -> Value {
    get().native(&call)
}

/// Start ano again; see [`Host::restart`].
pub async fn restart(
    environment: Option<BTreeMap<String, String>>,
    set_aside_config: bool,
) -> Result<(), String> {
    let (sender, receiver) = futures_channel::oneshot::channel();
    get().restart(
        environment,
        set_aside_config,
        Box::new(move |result| {
            sender.send(result).ok();
        }),
    );
    receiver
        .await
        .unwrap_or_else(|_| Err("ano did not answer".into()))
}

/// Calls its function with what the Swift side reports, until dropped.
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
pub struct Subscription(u64);

#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
pub fn listen(on_event: impl FnMut(&Value) + 'static) -> Subscription {
    let id = NEXT_LISTENER.with(|next| next.replace(next.get() + 1));
    LISTENERS.with(|listeners| {
        listeners.borrow_mut().push(Listener {
            id,
            on_event: Rc::new(RefCell::new(on_event)),
        });
    });
    Subscription(id)
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let id = self.0;
        LISTENERS.with(|listeners| listeners.borrow_mut().retain(|listener| listener.id != id));
    }
}

fn dispatch(event: &Value) {
    let ids: Vec<u64> = LISTENERS.with(|listeners| {
        listeners
            .borrow()
            .iter()
            .map(|listener| listener.id)
            .collect()
    });
    for id in ids {
        // One that an earlier one dropped is not called.
        let Some(on_event) = LISTENERS.with(|listeners| {
            listeners
                .borrow()
                .iter()
                .find(|listener| listener.id == id)
                .map(|listener| Rc::clone(&listener.on_event))
        }) else {
            continue;
        };
        let borrowed = on_event.try_borrow_mut();
        if let Ok(mut on_event) = borrowed {
            on_event(event);
        }
    }
}

/// The settings of the Swift side kept in `BTreeMap`s, such as the API keys.
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
pub fn strings(value: &Value) -> BTreeMap<String, String> {
    value
        .as_object()
        .map(|object| {
            object
                .iter()
                .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default()
}
