//! Checking GitHub for a newer Rustle, and restarting into it.
//!
//! The check itself is `rustle_core::update`; this keeps the result in the
//! `app.update` action. The action is enabled while an update is waiting
//! (the header buttons bind their visibility to that) and its string state is
//! the tooltip. Activating it opens `dialogs::update`.

use crate::application::RustleApplication;
use crate::i18n::{format, gettext, plural};
use crate::workers;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use rustle_core::update::{self as core, Target, Update};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const ACTION: &str = "update";

/// The commit this binary was built from, if built inside a git checkout.
pub fn built_sha() -> Option<&'static str> {
    option_env!("RUSTLE_GIT_SHA").filter(|s| !s.is_empty())
}

/// The version for About: "0.1.0 (abc1234)".
pub fn version_label() -> String {
    let version = crate::config::VERSION;
    match built_sha() {
        Some(sha) => format!("{version} ({})", &sha[..sha.len().min(7)]),
        None => version.to_string(),
    }
}

/// The checkout this binary was built from, when it's still there.
pub fn target() -> Option<Target> {
    let repo = option_env!("RUSTLE_SOURCE_DIR").filter(|s| !s.is_empty())?;
    Target::detect(Path::new(repo), built_sha()?)
}

/// Whether to look for updates at all: not in a phone build (the phone's
/// package manager owns it), and not in a `cargo run` debug build, where the
/// checkout is being worked on -- unless `RUSTLE_DEBUG_UPDATE` asks for it.
fn wanted() -> bool {
    !cfg!(feature = "phone")
        && (!cfg!(debug_assertions) || std::env::var_os("RUSTLE_DEBUG_UPDATE").is_some())
}

#[derive(Default)]
struct State {
    available: Option<Update>,
    /// Installed this session: hide it until something newer lands.
    installed_sha: Option<String>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// Add `app.update` and, when wanted, start checking: soon after launch,
/// then every half hour.
pub fn setup(app: &RustleApplication) {
    let action = gio::SimpleAction::new_stateful(ACTION, None, &"".to_variant());
    action.set_enabled(false);
    action.connect_activate(glib::clone!(
        #[weak]
        app,
        move |_, _| open_dialog(&app)
    ));
    app.add_action(&action);

    if !wanted() {
        return;
    }
    let Some(target) = target() else {
        log::debug!("no source checkout to update from; not checking for updates");
        return;
    };
    schedule(app, target, core::FIRST_CHECK);
}

fn schedule(app: &RustleApplication, target: Target, after: std::time::Duration) {
    let app = app.downgrade();
    glib::timeout_add_local_once(after, move || {
        if app.upgrade().is_none() {
            return;
        }
        let job_target = target.clone();
        workers::run(
            move || core::check(&job_target),
            move |result| {
                let Some(app) = app.upgrade() else { return };
                match result {
                    Ok(found) => show(&app, found),
                    // Offline or rate-limited: keep whatever we last knew.
                    Err(error) => log::debug!("update check failed: {error}"),
                }
                schedule(&app, target, core::CHECK_EVERY);
            },
        );
    });
}

fn action(app: &RustleApplication) -> Option<gio::SimpleAction> {
    app.lookup_action(ACTION)?.downcast().ok()
}

fn show(app: &RustleApplication, found: Option<Update>) {
    let next = STATE.with_borrow_mut(|state| {
        let next = found.filter(|u| state.installed_sha.as_deref() != Some(&u.remote_sha));
        if state.available == next {
            return None;
        }
        state.available = next.clone();
        Some(next)
    });
    let Some(next) = next else { return };
    let Some(action) = action(app) else { return };
    if let Some(update) = &next {
        log::info!("update available: main is at {}", update.remote_sha);
    }
    action.set_state(&next.as_ref().map(tooltip).unwrap_or_default().to_variant());
    action.set_enabled(next.is_some());
}

/// The update `sha` is installed: hide the button until something newer.
pub fn mark_installed(app: &RustleApplication, sha: String) {
    STATE.with_borrow_mut(|state| state.installed_sha = Some(sha));
    let available = STATE.with_borrow(|state| state.available.clone());
    show(app, available);
}

fn tooltip(update: &Update) -> String {
    let detail = match (update.ahead_by, update.latest_subject.as_deref()) {
        (Some(1), Some(subject)) => format(
            &gettext("1 new commit: {subject}"),
            &[("subject", &truncate(subject, 56))],
        ),
        (Some(n), _) => plural("{n} new commit", "{n} new commits", n as u64, &[]),
        (None, Some(subject)) => truncate(subject, 64),
        (None, None) => gettext("New commits on main"),
    };
    format(&gettext("Update Rustle ({detail})"), &[("detail", &detail)])
}

fn truncate(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((cut, _)) => format!("{}…", text[..cut].trim_end()),
        None => text.to_string(),
    }
}

fn open_dialog(app: &RustleApplication) {
    let Some(update) = STATE.with_borrow(|state| state.available.clone()) else {
        return;
    };
    let Some(target) = target() else { return };
    let Some(window) = app.main_window() else {
        return;
    };
    // A window kept in the background is hidden; the dialog needs it shown.
    window.present();
    crate::dialogs::update::present(&window, target.repo, update);
}

/// The binary queued for `exec` once the application has shut down.
static PENDING_RESTART: Mutex<Option<PathBuf>> = Mutex::new(None);

pub fn request_restart(binary: PathBuf) {
    *PENDING_RESTART.lock().unwrap() = Some(binary);
}

pub fn take_restart() -> Option<PathBuf> {
    PENDING_RESTART.lock().unwrap().take()
}

/// The freshly installed binary to restart into.
pub fn restart_binary() -> Option<PathBuf> {
    core::restart_binary(&glib::home_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update(ahead_by: Option<usize>, subject: Option<&str>) -> Update {
        Update {
            remote_name: "origin".into(),
            remote_sha: "abcdef1".into(),
            ahead_by,
            latest_subject: subject.map(str::to_string),
        }
    }

    #[test]
    fn tooltip_names_the_count_or_the_subject() {
        assert_eq!(
            tooltip(&update(Some(1), Some("Fix layout"))),
            "Update Rustle (1 new commit: Fix layout)"
        );
        assert_eq!(
            tooltip(&update(Some(5), Some("Fix layout"))),
            "Update Rustle (5 new commits)"
        );
        assert_eq!(
            tooltip(&update(None, Some("Polish header"))),
            "Update Rustle (Polish header)"
        );
        assert_eq!(
            tooltip(&update(None, None)),
            "Update Rustle (New commits on main)"
        );
    }

    #[test]
    fn truncates_long_subjects_on_a_char_boundary() {
        assert_eq!(truncate("héllo world", 5), "héllo…");
        assert_eq!(truncate("short", 10), "short");
    }
}
