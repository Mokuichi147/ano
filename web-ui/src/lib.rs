//! The UI of `ano web`, built with naui: in the browser with naui's DOM
//! backend, and in the app (app/) with the widgets of the OS they
//! run on: UIKit on iPhone and iPad, AppKit on macOS, WinUI 3 on Windows,
//! and GTK on Linux.
//!
//! The page talks to the server's JSON API and follows a session's events.
//! In the browser that is `fetch` and `EventSource`; in the apps, the same
//! API of the ano that runs inside them, through [`Host`]. It shows one
//! session: the form that starts one when none is open, and otherwise the
//! timeline of the session's events with its plan, usage, and settings
//! beside it.
//!
//! The screens are naui's widgets alone, the same everywhere; what differs
//! outside them is in `platform`, and what only the iOS app has (its Swift
//! side's speech and keychain) is in `device`.

mod api;
mod app;
mod character;
mod chat;
#[cfg(target_os = "ios")]
mod device;
mod devices;
mod events;
#[cfg(not(target_arch = "wasm32"))]
mod failure;
mod folders;
mod home;
#[cfg(not(target_arch = "wasm32"))]
mod host;
mod platform;
mod settings;
mod setup;
#[cfg(any(target_os = "ios", test))]
mod talk;
mod timeline;
#[cfg(target_os = "ios")]
mod voice;
mod voice_tags;

#[cfg(not(target_arch = "wasm32"))]
pub use host::{start, Host, Response};

#[cfg(target_arch = "wasm32")]
naui::entry!(naui::Settings::new("ano"), app::build);
