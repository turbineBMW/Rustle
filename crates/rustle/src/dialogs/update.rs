//! The update dialog: pulls `main`, runs install.sh, streams the output, and
//! offers Restart (or Retry) when it's done.
//!
//! The script runs under `setsid`, so it heads a process group of its own and
//! Close can stop all of it -- git, cargo and the install -- not just bash.
//! There's no terminal, so ssh and sudo ask through the askpass dialog.

use crate::i18n::{format, gettext};
use crate::window::MainWindow;
use adw::prelude::*;
use gtk::gio;
use gtk::glib;
use rustle_core::update::{strip_ansi, Update, UPDATE_SCRIPT};
use std::cell::{Cell, RefCell};
use std::ffi::OsStr;
use std::path::PathBuf;
use std::rc::Rc;

struct UpdateDialog {
    dialog: adw::Dialog,
    window: MainWindow,
    repo: PathBuf,
    remote_name: String,
    remote_sha: String,
    buffer: gtk::TextBuffer,
    scroll: gtk::ScrolledWindow,
    status_box: gtk::Box,
    actions_box: gtk::Box,
    running: RefCell<Option<gio::Subprocess>>,
    /// Bumped by each run, so output from a cancelled one is dropped.
    run_id: Cell<u64>,
}

/// Open the dialog over `window` and start the update straight away.
pub fn present(window: &MainWindow, repo: PathBuf, update: Update) {
    let title = gettext("Update Rustle");
    let dialog = adw::Dialog::builder()
        .title(&title)
        .content_width(760)
        .content_height(480)
        .can_close(false)
        .build();
    let header = adw::HeaderBar::builder()
        .show_end_title_buttons(false)
        .show_start_title_buttons(false)
        .build();

    let buffer = gtk::TextBuffer::new(None);
    let view = gtk::TextView::builder()
        .buffer(&buffer)
        .editable(false)
        .cursor_visible(false)
        .monospace(true)
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(10)
        .bottom_margin(10)
        .left_margin(12)
        .right_margin(12)
        .build();
    let scroll = gtk::ScrolledWindow::builder()
        .child(&view)
        .vexpand(true)
        .hexpand(true)
        .css_classes(["update-log"])
        .build();

    let status_box = gtk::Box::builder()
        .spacing(8)
        .valign(gtk::Align::Center)
        .hexpand(true)
        .build();
    let actions_box = gtk::Box::builder()
        .spacing(8)
        .valign(gtk::Align::Center)
        .build();
    let footer = gtk::Box::builder().spacing(12).build();
    footer.append(&status_box);
    footer.append(&actions_box);

    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_start(16)
        .margin_end(16)
        .margin_top(4)
        .margin_bottom(16)
        .build();
    body.append(&scroll);
    body.append(&footer);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&body));
    dialog.set_child(Some(&toolbar));

    let state = Rc::new(UpdateDialog {
        dialog: dialog.clone(),
        window: window.clone(),
        repo,
        remote_name: update.remote_name,
        remote_sha: update.remote_sha,
        buffer,
        scroll,
        status_box,
        actions_box,
        running: RefCell::new(None),
        run_id: Cell::new(0),
    });
    let st = state.clone();
    dialog.connect_closed(move |_| st.cancel_running());

    state.start();
    dialog.present(Some(window));
}

impl UpdateDialog {
    fn cancel_running(&self) {
        self.run_id.set(self.run_id.get().wrapping_add(1));
        let Some(process) = self.running.take() else {
            return;
        };
        // The whole group: bash's children would otherwise go on to install.
        if let Some(pid) = process.identifier() {
            let _ = std::process::Command::new("kill")
                .args(["-TERM", "--", &format!("-{pid}")])
                .status();
        }
        process.force_exit();
    }

    fn close(&self) {
        self.cancel_running();
        self.dialog.set_can_close(true);
        self.dialog.force_close();
    }

    fn start(self: &Rc<Self>) {
        self.cancel_running();
        let id = self.run_id.get();
        self.buffer.set_text("");
        self.dialog.set_can_close(false);
        self.set_running_ui();

        let launcher = gio::SubprocessLauncher::new(
            gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_MERGE,
        );
        launcher.set_cwd(&self.repo);
        launcher.setenv("CARGO_TERM_COLOR", "never", true);
        launcher.setenv("NO_COLOR", "1", true);
        launcher.setenv("GIT_PAGER", "cat", true);
        launcher.setenv(
            "ASKPASS_REASON",
            "Authenticate to pull the Rustle update from GitHub",
            true,
        );
        // A login shell, so cargo is on PATH when launched from the desktop.
        let argv: [&OsStr; 7] = [
            OsStr::new("setsid"),
            OsStr::new("bash"),
            OsStr::new("-lc"),
            OsStr::new(UPDATE_SCRIPT),
            OsStr::new("rustle-update"),
            self.repo.as_os_str(),
            OsStr::new(&self.remote_name),
        ];
        let process = match launcher.spawn(&argv) {
            Ok(process) => process,
            Err(error) => {
                log::warn!(
                    "could not start the update in {}: {error}",
                    self.repo.display()
                );
                self.append_output(&format(
                    &gettext("Could not start the update: {error}\n"),
                    &[("error", &error.to_string())],
                ));
                self.set_failed_ui(&gettext("Could not start the update."));
                return;
            }
        };
        let Some(stdout) = process.stdout_pipe() else {
            return;
        };
        self.running.replace(Some(process.clone()));

        let me = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let mut pending = Vec::new();
            loop {
                let chunk = stdout
                    .read_bytes_future(4096, glib::Priority::DEFAULT)
                    .await;
                let Some(me) = me.upgrade() else { return };
                if me.run_id.get() != id {
                    return;
                }
                match chunk {
                    Ok(bytes) if !bytes.is_empty() => {
                        pending.extend_from_slice(&bytes);
                        me.append_output(&take_utf8(&mut pending));
                    }
                    _ => break,
                }
            }
            let _ = process.wait_future().await;
            let Some(me) = me.upgrade() else { return };
            if me.run_id.get() != id {
                return;
            }
            if !pending.is_empty() {
                me.append_output(&String::from_utf8_lossy(&pending));
            }
            me.running.take();
            me.dialog.set_can_close(true);
            let code = process.has_exited().then(|| process.exit_status());
            if code == Some(0) {
                crate::update::mark_installed(&me.application(), me.remote_sha.clone());
                me.set_succeeded_ui();
            } else {
                log::warn!("the update in {} failed (exit {code:?})", me.repo.display());
                let text = match code {
                    Some(code) => format(
                        &gettext("Update failed (exit code {code})."),
                        &[("code", &code.to_string())],
                    ),
                    None => gettext("Update failed."),
                };
                me.set_failed_ui(&text);
            }
        });
    }

    fn application(&self) -> crate::application::RustleApplication {
        self.window
            .application()
            .and_downcast()
            .expect("the main window belongs to the application")
    }

    fn append_output(&self, raw: &str) {
        let adj = self.scroll.vadjustment();
        let stick = adj.upper() - adj.page_size() - adj.value() <= 40.0;
        append_terminal_text(&self.buffer, &strip_ansi(raw));
        if stick {
            glib::idle_add_local_once(move || {
                adj.set_value((adj.upper() - adj.page_size()).max(0.0));
            });
        }
    }

    fn set_footer(&self, status: &[gtk::Widget], actions: &[gtk::Widget]) {
        while let Some(child) = self.status_box.first_child() {
            self.status_box.remove(&child);
        }
        while let Some(child) = self.actions_box.first_child() {
            self.actions_box.remove(&child);
        }
        for widget in status {
            self.status_box.append(widget);
        }
        for widget in actions {
            self.actions_box.append(widget);
        }
    }

    fn button(self: &Rc<Self>, label: &str, class: &str, on_click: fn(&Rc<Self>)) -> gtk::Widget {
        let button = gtk::Button::builder().label(label).build();
        if !class.is_empty() {
            button.add_css_class(class);
        }
        let me = Rc::downgrade(self);
        button.connect_clicked(move |_| {
            if let Some(me) = me.upgrade() {
                on_click(&me);
            }
        });
        button.upcast()
    }

    fn status(icon: Option<&str>, text: &str, class: &str) -> Vec<gtk::Widget> {
        let label = gtk::Label::builder()
            .label(text)
            .xalign(0.0)
            .wrap(true)
            .css_classes([class])
            .build();
        match icon {
            Some(icon) => {
                let image = gtk::Image::builder()
                    .icon_name(icon)
                    .css_classes([class])
                    .build();
                vec![image.upcast(), label.upcast()]
            }
            None => {
                let spinner = adw::Spinner::new();
                spinner.set_size_request(16, 16);
                vec![spinner.upcast(), label.upcast()]
            }
        }
    }

    fn set_running_ui(self: &Rc<Self>) {
        self.set_footer(
            &Self::status(
                None,
                &gettext("Pulling main and running install.sh…"),
                "dim-label",
            ),
            &[self.button(&gettext("Cancel"), "", |me| me.close())],
        );
    }

    fn set_succeeded_ui(self: &Rc<Self>) {
        self.set_footer(
            &Self::status(
                Some("emblem-ok-symbolic"),
                &gettext("Update installed. Restart Rustle to use the new version."),
                "success",
            ),
            &[
                self.button(&gettext("Later"), "flat", |me| me.close()),
                self.button(&gettext("Restart Rustle"), "suggested-action", |me| {
                    me.restart()
                }),
            ],
        );
    }

    fn set_failed_ui(self: &Rc<Self>, text: &str) {
        self.set_footer(
            &Self::status(Some("dialog-warning-symbolic"), text, "error"),
            &[
                self.button(&gettext("Close"), "flat", |me| me.close()),
                self.button(&gettext("Retry"), "", |me| me.start()),
            ],
        );
    }

    fn restart(&self) {
        let Some(binary) = crate::update::restart_binary() else {
            self.append_output(&gettext("\nCould not find the Rustle binary to restart.\n"));
            return;
        };
        self.close();
        // Through the usual quit, so an unsent draft is asked about first.
        self.application().quit_and_restart(binary);
    }
}

/// The complete UTF-8 at the front of `bytes`, leaving a character split
/// across reads for the next one.
fn take_utf8(bytes: &mut Vec<u8>) -> String {
    let keep = match std::str::from_utf8(bytes) {
        Ok(_) => 0,
        Err(error) if error.error_len().is_none() => bytes.len() - error.valid_up_to(),
        Err(_) => 0,
    };
    let tail = bytes.split_off(bytes.len() - keep);
    let text = String::from_utf8_lossy(bytes).into_owned();
    *bytes = tail;
    text
}

/// Append `text`, letting a bare `\r` overwrite the current line so git and
/// cargo progress output stays readable.
fn append_terminal_text(buffer: &gtk::TextBuffer, text: &str) {
    let normalized = text.replace("\r\n", "\n");
    let mut parts = normalized.split('\r');
    if let Some(first) = parts.next().filter(|s| !s.is_empty()) {
        buffer.insert(&mut buffer.end_iter(), first);
    }
    for part in parts {
        let mut line_start = buffer.end_iter();
        line_start.set_line_offset(0);
        let mut end = buffer.end_iter();
        buffer.delete(&mut line_start, &mut end);
        if !part.is_empty() {
            buffer.insert(&mut end, part);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::take_utf8;

    #[test]
    fn keeps_a_split_character_for_the_next_read() {
        let mut bytes = "a é".as_bytes().to_vec();
        bytes.pop(); // half of é
        assert_eq!(take_utf8(&mut bytes), "a ");
        assert_eq!(bytes.len(), 1);
        bytes.push("é".as_bytes()[1]);
        assert_eq!(take_utf8(&mut bytes), "é");
        assert!(bytes.is_empty());
    }
}
