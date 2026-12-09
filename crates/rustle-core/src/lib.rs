//! UI-agnostic mail logic for Rustle.
//!
//! Nothing in this crate touches a widget. The GTK layer (the `rustle`
//! binary) drives it from worker threads and marshals results back to the main
//! loop. Everything here is unit-testable on a headless machine, with the
//! exception of the keyring and GNOME Online Accounts halves of `secrets` and
//! `goa`, which need a session bus.

pub mod address;
pub mod address_book;
pub mod assistant;
pub mod avatars;
pub mod compose;
pub mod darkmode;
pub mod dates;
pub mod db;
pub mod eds;
pub mod folders;
pub mod goa_setup;
pub mod html;
pub mod invite;
pub mod mime;
pub mod models;
pub mod net;
pub mod omarchy;
pub mod outbox;
pub mod pgp;
pub mod providers;
pub mod query;
pub mod queue;
pub mod rules;
pub mod secrets;
pub mod sounds;
pub mod subject;
pub mod sync;
pub mod threads;
pub mod update;
pub mod verify;
pub mod watch;
