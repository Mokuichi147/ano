//! The UI of `ano web`, built with naui: in the browser with naui's DOM
//! backend, and in the iOS app (apps/ios) with its UIKit backend.
//!
//! The page talks to the server's JSON API and follows a session's events.
//! In the browser that is `fetch` and `EventSource`; in the iOS app, the
//! same API of the ano that runs inside the app, through [`Host`]. It shows
//! one session: the form that starts one when none is open, and otherwise
//! the timeline of the session's events with its plan, usage, and settings
//! beside it.
//!
//! The screens are naui's widgets alone, the same on both; what differs
//! outside them is in `platform`.

#![cfg(any(target_arch = "wasm32", target_os = "ios"))]

mod api;
mod app;
mod chat;
#[cfg(target_os = "ios")]
mod device;
mod events;
mod home;
#[cfg(target_os = "ios")]
mod host;
mod platform;
mod settings;
mod setup;
mod timeline;

#[cfg(target_os = "ios")]
pub use host::{start, Host, Response};

#[cfg(target_arch = "wasm32")]
naui::entry!(naui::Settings::new("ano"), app::build);
