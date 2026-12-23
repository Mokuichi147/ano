//! A session's events. The browser follows them with `EventSource`, which
//! reconnects by itself and sends the last event's id, so the server resumes
//! after it; the apps do the same with the ano inside them.

#[cfg(not(target_arch = "wasm32"))]
pub use embedded::EventStream;
#[cfg(target_arch = "wasm32")]
pub use web::EventStream;

#[cfg(target_arch = "wasm32")]
mod web {
    use serde_json::Value;
    use wasm_bindgen::{closure::Closure, JsCast};
    use web_sys::{EventSource, MessageEvent};

    /// Follows the events while it lives.
    pub struct EventStream {
        source: EventSource,
        _on_message: Closure<dyn Fn(MessageEvent)>,
        _on_error: Closure<dyn Fn()>,
    }

    impl EventStream {
        /// Call `on_event` with each event of the session at `path`, and `on_closed` when
        /// the browser gives up reconnecting (e.g. the session or the server is
        /// gone).
        pub fn open(
            _tasks: &naui::Tasks,
            path: &str,
            on_event: impl Fn(Value) + 'static,
            on_closed: impl Fn() + 'static,
        ) -> Option<Self> {
            let source = EventSource::new(&format!("{path}/events")).ok()?;
            let on_message = Closure::<dyn Fn(MessageEvent)>::new(move |message: MessageEvent| {
                if let Some(Ok(event)) = message
                    .data()
                    .as_string()
                    .map(|data| serde_json::from_str::<Value>(&data))
                {
                    on_event(event);
                }
            });
            source.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
            let watched = source.clone();
            let on_error = Closure::<dyn Fn()>::new(move || {
                if watched.ready_state() == EventSource::CLOSED {
                    on_closed();
                }
            });
            source.set_onerror(Some(on_error.as_ref().unchecked_ref()));
            Some(Self {
                source,
                _on_message: on_message,
                _on_error: on_error,
            })
        }
    }

    impl Drop for EventStream {
        fn drop(&mut self) {
            self.source.set_onmessage(None);
            self.source.set_onerror(None);
            self.source.close();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod embedded {
    use crate::host::{self, Response};
    use naui::Tasks;
    use serde_json::Value;
    use std::{any::Any, cell::RefCell, rc::Rc, time::Duration};

    /// How long to wait before following again after the stream ended, unless
    /// the stream says.
    const RETRY: Duration = Duration::from_secs(1);

    /// Follows the events while it lives.
    pub struct EventStream {
        state: Rc<State>,
    }

    struct State {
        path: String,
        tasks: Tasks,
        on_event: Box<dyn Fn(Value)>,
        on_closed: Box<dyn Fn()>,
        /// The id of the last event that had one, sent when following again.
        last: RefCell<Option<String>>,
        request: RefCell<Option<Box<dyn Any>>>,
        retry: RefCell<Option<naui::Timer>>,
    }

    impl EventStream {
        /// Call `on_event` with each event of the session at `path`, and `on_closed`
        /// when the session is gone.
        pub fn open(
            tasks: &Tasks,
            path: &str,
            on_event: impl Fn(Value) + 'static,
            on_closed: impl Fn() + 'static,
        ) -> Option<Self> {
            let state = Rc::new(State {
                path: format!("{path}/events"),
                tasks: tasks.clone(),
                on_event: Box::new(on_event),
                on_closed: Box::new(on_closed),
                last: RefCell::new(None),
                request: RefCell::new(None),
                retry: RefCell::new(None),
            });
            follow(&state);
            Some(Self { state })
        }
    }

    impl Drop for EventStream {
        fn drop(&mut self) {
            if let Some(retry) = self.state.retry.borrow_mut().take() {
                retry.cancel();
            }
            self.state.request.borrow_mut().take();
        }
    }

    fn follow(state: &Rc<State>) {
        let headers: Vec<(String, String)> = state
            .last
            .borrow()
            .iter()
            .map(|id| ("last-event-id".to_string(), id.clone()))
            .collect();
        let weak = Rc::downgrade(state);
        let mut parser = Parser::default();
        let mut wait = RETRY;
        let mut status = 0;
        let request = host::get().send(
            "GET",
            &state.path,
            &headers,
            Vec::new(),
            Box::new(move |response| {
                let Some(state) = weak.upgrade() else { return };
                match response {
                    Response::Head(head) => status = head,
                    Response::Body(bytes) if status == 200 => {
                        let events = parser.push(&bytes);
                        wait = parser.retry.unwrap_or(RETRY);
                        for (id, data) in events {
                            if let Some(id) = id {
                                *state.last.borrow_mut() = Some(id);
                            }
                            if let Ok(event) = serde_json::from_str(&data) {
                                (state.on_event)(event);
                            }
                        }
                    }
                    Response::Body(_) => {}
                    // The session is gone (404), or something else refused it.
                    Response::End if status != 200 => (state.on_closed)(),
                    // ano restarted or caught up badly: follow again.
                    Response::End | Response::Error(_) => {
                        let again = Rc::downgrade(&state);
                        let timer = state.tasks.after(wait, move || {
                            if let Some(state) = again.upgrade() {
                                follow(&state);
                            }
                        });
                        *state.retry.borrow_mut() = Some(timer);
                    }
                }
            }),
        );
        *state.request.borrow_mut() = Some(request);
    }

    /// Takes the events out of the bytes as they come, which may break
    /// anywhere, a character included.
    #[derive(Default)]
    struct Parser {
        line: Vec<u8>,
        id: Option<String>,
        data: Vec<String>,
        /// How long the server asks to wait before following again.
        retry: Option<Duration>,
    }

    impl Parser {
        fn push(&mut self, bytes: &[u8]) -> Vec<(Option<String>, String)> {
            let mut events = Vec::new();
            for &byte in bytes {
                if byte != b'\n' {
                    self.line.push(byte);
                    continue;
                }
                if self.line.last() == Some(&b'\r') {
                    self.line.pop();
                }
                let line = String::from_utf8_lossy(&std::mem::take(&mut self.line)).into_owned();
                if line.is_empty() {
                    let id = self.id.take();
                    if !self.data.is_empty() {
                        events.push((id, std::mem::take(&mut self.data).join("\n")));
                    }
                    continue;
                }
                let (field, value) = line.split_once(':').unwrap_or((&line, ""));
                let value = value.strip_prefix(' ').unwrap_or(value);
                match field {
                    "id" => self.id = Some(value.to_string()),
                    "retry" => self.retry = value.parse().ok().map(Duration::from_millis),
                    "data" => self.data.push(value.to_string()),
                    _ => {}
                }
            }
            events
        }
    }
}
