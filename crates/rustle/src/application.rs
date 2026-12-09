//! The application: one database and settings object shared by every
//! window, the app-level actions, and the mailto: entry point.

use crate::composer::{self, Composer};
use crate::config::{APP_ID, RESOURCE_PATH, VERSION};
use crate::dialogs::preferences::PreferencesDialog;
use crate::editor;
use crate::i18n::gettext;
use crate::media_activity::MediaActivity;
use crate::omarchy::OmarchyTheme;
use crate::settings;
use crate::window::MainWindow;
use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::gio;
use gtk::glib;
use rustle_core::db::Database;
use rustle_core::outbox::InFlight;
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

const MAILTO_SCHEME: &str = "mailto:";

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct RustleApplication {
        pub db: OnceCell<Rc<RefCell<Database>>>,
        pub settings: OnceCell<gio::Settings>,
        pub media_activity: OnceCell<MediaActivity>,
        pub omarchy_theme: OnceCell<OmarchyTheme>,
        /// The Outbox messages on their way, whichever window or composer
        /// is sending them.
        pub in_flight: Rc<RefCell<InFlight>>,
        /// For autostart: build the window (so the sync timer runs) but skip
        /// presenting it. The Background portal puts this flag in the
        /// autostart entry it writes -- see "Start at Login" in preferences.
        pub should_start_hidden: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for RustleApplication {
        const NAME: &'static str = "RustleApplication";
        type Type = super::RustleApplication;
        type ParentType = adw::Application;
    }

    impl ObjectImpl for RustleApplication {
        fn constructed(&self) {
            self.parent_constructed();
            let app = self.obj();
            app.add_main_option(
                "hidden",
                glib::Char::from(0u8),
                glib::OptionFlags::NONE,
                glib::OptionArg::None,
                &gettext("Start in the background without showing a window"),
                None,
            );
            app.setup_actions();
        }
    }

    impl ApplicationImpl for RustleApplication {
        fn startup(&self) {
            self.parent_startup();
            let app = self.obj();
            app.open_database();
            // Before the first sync, so a bridged account's loopback
            // server is up when it's first asked for mail.
            #[cfg(feature = "graph")]
            crate::bridge::start_if_needed();
            editor::follow_spell_check(&app.settings());
            crate::update::setup(&app);
            let _ = self.media_activity.set(MediaActivity::new());
            app.load_css();
        }

        fn handle_local_options(
            &self,
            options: &glib::VariantDict,
        ) -> std::ops::ControlFlow<glib::ExitCode> {
            self.should_start_hidden.set(options.contains("hidden"));
            self.parent_handle_local_options(options)
        }

        fn activate(&self) {
            let app = self.obj();
            // The active window may be a composer or a message viewer; the
            // main window is still there behind it. A second one would
            // drain the same Outbox and run its own sync timer.
            let window = app
                .active_window()
                .and_downcast::<MainWindow>()
                .or_else(|| app.main_window())
                .unwrap_or_else(|| app.new_window());
            if self.should_start_hidden.replace(false) {
                // Only the launch activation stays hidden; later ones raise it.
                return;
            }
            window.present();
        }

        fn open(&self, files: &[gio::File], _hint: &str) {
            let app = self.obj();
            for file in files {
                let uri = file.uri().to_string();
                if uri.to_lowercase().starts_with(MAILTO_SCHEME) {
                    app.open_mailto(&uri);
                } else if file.path().is_some() {
                    app.open_message_file(file);
                } else {
                    log::warn!("ignoring unsupported URI {uri}");
                }
            }
        }
    }
    impl GtkApplicationImpl for RustleApplication {}
    impl AdwApplicationImpl for RustleApplication {}
}

glib::wrapper! {
    pub struct RustleApplication(ObjectSubclass<imp::RustleApplication>)
        @extends adw::Application, gtk::Application, gio::Application,
        @implements gio::ActionGroup, gio::ActionMap;
}

impl Default for RustleApplication {
    fn default() -> Self {
        Self::new()
    }
}

impl RustleApplication {
    pub fn new() -> Self {
        glib::Object::builder()
            .property("application-id", APP_ID)
            // HANDLES_OPEN so the desktop can hand us mailto: links.
            .property("flags", gio::ApplicationFlags::HANDLES_OPEN)
            .property("resource-base-path", RESOURCE_PATH)
            .build()
    }

    pub fn db(&self) -> Rc<RefCell<Database>> {
        self.imp().db.get().expect("opened at startup").clone()
    }

    pub fn settings(&self) -> gio::Settings {
        self.imp()
            .settings
            .get()
            .expect("loaded at startup")
            .clone()
    }

    /// The Outbox messages on their way, app-wide.
    pub fn in_flight(&self) -> Rc<RefCell<InFlight>> {
        self.imp().in_flight.clone()
    }

    pub fn media_is_playing(&self) -> bool {
        self.imp()
            .media_activity
            .get()
            .is_some_and(MediaActivity::is_playing)
    }

    fn open_database(&self) {
        let data_dir = glib::user_data_dir().join("rustle");
        if let Err(error) = std::fs::create_dir_all(&data_dir) {
            log::error!("could not create {}: {error}", data_dir.display());
        }
        let path = data_dir.join("rustle.db");
        let db = Database::open(&path)
            .unwrap_or_else(|error| panic!("could not open {}: {error}", path.display()));
        let _ = self.imp().db.set(Rc::new(RefCell::new(db)));
        let _ = self.imp().settings.set(settings::load());
    }

    pub(crate) fn new_window(&self) -> MainWindow {
        MainWindow::new(self, self.db(), &self.settings())
    }

    pub(crate) fn main_window(&self) -> Option<MainWindow> {
        self.windows()
            .into_iter()
            .find_map(|window| window.downcast::<MainWindow>().ok())
    }

    /// A mailto: link opens the composer and nothing else; the main window
    /// is only presented when there is no account to compose from.
    fn open_mailto(&self, uri: &str) {
        if let Some(window) = self.main_window() {
            window.open_mailto(uri);
            return;
        }
        let accounts = self.db().borrow().accounts().unwrap_or_default();
        let Some(account) = accounts.first() else {
            log::warn!("no account to compose {uri} from, opening the window");
            self.activate();
            return;
        };
        let composer = Composer::for_mailto(self.db(), account, uri);
        composer::present_in_window(Some(self.upcast_ref()), &composer);
    }

    /// A message file (.eml) opened from the desktop: read it and show it in
    /// a viewer window. The main window lends its attachment handling; it is
    /// made if need be, but not shown.
    fn open_message_file(&self, file: &gio::File) {
        let raw = match file.load_contents(gio::Cancellable::NONE) {
            Ok((raw, _)) => raw.to_vec(),
            Err(error) => {
                log::error!("could not read the message file {:?}: {error}", file.path());
                return;
            }
        };
        let window = self.main_window().unwrap_or_else(|| self.new_window());
        window.show_eml(raw);
    }

    fn load_css(&self) {
        let Some(display) = gtk::gdk::Display::default() else {
            return;
        };
        let provider = gtk::CssProvider::new();
        provider.load_from_resource(&format!("{RESOURCE_PATH}/style.css"));
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        crate::accent::install_fallback(&display);
        let _ = self
            .imp()
            .omarchy_theme
            .set(OmarchyTheme::install(&display, &self.settings()));
    }

    fn setup_actions(&self) {
        let about = gio::ActionEntry::builder("about")
            .activate(|app: &Self, _, _| app.show_about())
            .build();
        let preferences = gio::ActionEntry::builder("preferences")
            .activate(|app: &Self, _, _| {
                PreferencesDialog::new(&app.settings()).present(app.active_window().as_ref());
            })
            .build();
        let new_window = gio::ActionEntry::builder("new-window")
            .activate(|app: &Self, _, _| app.new_window().present())
            .build();
        let shortcuts = gio::ActionEntry::builder("shortcuts")
            .activate(|app: &Self, _, _| app.show_shortcuts())
            .build();
        let quit = gio::ActionEntry::builder("quit")
            .activate(|app: &Self, _, _| {
                let composers = app.unsaved_composers();
                app.quit_after(composers, None);
            })
            .build();
        let focus_mail = gio::ActionEntry::builder("focus-mail")
            .activate(|app: &Self, _, _| app.activate())
            .build();
        let open_mail = gio::ActionEntry::builder("open-mail")
            .parameter_type(Some(&glib::VariantType::new("(xs)").expect("valid type")))
            .activate(|app: &Self, _, parameter| {
                app.activate();
                let Some((folder_id, uid)) = parameter.and_then(|p| p.get::<(i64, String)>())
                else {
                    return;
                };
                if let Some(window) = app.active_window().and_downcast::<MainWindow>() {
                    window.open_email(folder_id, &uid);
                }
            })
            .build();
        // A notification about several messages: the folder they arrived in.
        let open_folder = gio::ActionEntry::builder("open-folder")
            .parameter_type(Some(glib::VariantTy::INT64))
            .activate(|app: &Self, _, parameter| {
                app.activate();
                let Some(folder_id) = parameter.and_then(|p| p.get::<i64>()) else {
                    return;
                };
                if let Some(window) = app.active_window().and_downcast::<MainWindow>() {
                    window.show_notified_folder(folder_id);
                }
            })
            .build();
        // A button on a new-mail notification: (folder id, UID, what to do).
        let mail_action = gio::ActionEntry::builder("mail-action")
            .parameter_type(Some(&glib::VariantType::new("(xss)").expect("valid type")))
            .activate(|app: &Self, _, parameter| {
                let Some((folder_id, uid, action)) =
                    parameter.and_then(|p| p.get::<(i64, String, String)>())
                else {
                    return;
                };
                if let Some(window) = app.main_window() {
                    window.act_on_notified(folder_id, &uid, &action);
                }
            })
            .build();
        self.add_action_entries([
            mail_action,
            about,
            preferences,
            new_window,
            shortcuts,
            quit,
            focus_mail,
            open_mail,
            open_folder,
        ]);

        for (name, accels) in [
            ("app.preferences", &["<control>comma"][..]),
            ("app.new-window", &["<control><shift>n"]),
            ("app.shortcuts", &["<control>question"]),
            ("app.quit", &["<control>q"]),
            // Flag actions are Ctrl-modified so they don't fire while typing in search.
            ("win.toggle-read", &["<control>i"]),
            ("win.toggle-star", &["<control>s"]),
            ("win.toggle-pin", &["<control>p"]),
            ("win.archive", &["<control>e"]),
            ("win.trash", &["<control>Delete"]),
            ("win.compose", &["<control>n"]),
            ("win.reply", &["<control>r"]),
            ("win.reply-all", &["<control><shift>r"]),
            ("win.forward", &["<control><shift>f"]),
            ("win.refresh", &["F5"]),
            ("win.search", &["<control>f"]),
            ("win.print", &["<control><shift>p"]),
            ("win.save-message", &["<control><shift>s"]),
            ("win.show-source", &["<control>u"]),
            (
                "win.zoom-in",
                &["<control>plus", "<control>equal", "<control>KP_Add"],
            ),
            ("win.zoom-out", &["<control>minus", "<control>KP_Subtract"]),
            ("win.zoom-reset", &["<control>0", "<control>KP_0"]),
        ] {
            self.set_accels_for_action(name, accels);
        }
    }

    /// Every composer, inline or in a window of its own, that quitting now
    /// would lose something written in.
    fn unsaved_composers(&self) -> Vec<Composer> {
        self.windows()
            .into_iter()
            .filter_map(|window| match window.downcast::<MainWindow>() {
                Ok(window) => window.inline_composer(),
                Err(window) => window
                    .downcast::<adw::Window>()
                    .ok()?
                    .content()
                    .and_downcast::<Composer>(),
            })
            .filter(Composer::has_unsaved_changes)
            .collect()
    }

    /// Quit, then start `binary` -- the update just installed -- once any
    /// unsent draft has been asked about. Keep Editing calls both off.
    pub(crate) fn quit_and_restart(&self, binary: std::path::PathBuf) {
        self.quit_after(self.unsaved_composers(), Some(binary));
    }

    /// Quit once each of `composers` in turn has asked what to do with what
    /// was written, as closing it would. Keep Editing in any calls it off.
    /// `restart` is started in this one's place once it has shut down.
    fn quit_after(&self, mut composers: Vec<Composer>, restart: Option<std::path::PathBuf>) {
        let Some(composer) = composers.pop() else {
            // A move still in its undo window goes to the change queue,
            // which sends it on the next launch if not before.
            for window in self.windows() {
                if let Ok(window) = window.downcast::<MainWindow>() {
                    window.commit_pending_moves();
                }
            }
            if let Some(binary) = restart {
                crate::update::request_restart(binary);
            }
            self.quit();
            return;
        };
        // Where the question can be seen: a main window kept in the
        // background is hidden.
        if let Some(window) = composer.root().and_downcast::<gtk::Window>() {
            window.present();
        }
        let app = self.downgrade();
        composer.ask_before_leaving(move |has_gone| {
            if let (true, Some(app)) = (has_gone, app.upgrade()) {
                app.quit_after(composers, restart);
            }
        });
    }

    fn show_about(&self) {
        let about =
            adw::AboutDialog::from_appdata(&format!("{RESOURCE_PATH}/metainfo.xml"), Some(VERSION));
        about.set_version(&crate::update::version_label());
        about.set_translator_credits(&gettext("translator-credits"));
        about.set_developers(&["Brandon Williams"]);
        about.set_copyright("© 2026 Brandon Williams");
        about.present(self.active_window().as_ref());
    }

    fn show_shortcuts(&self) {
        let builder =
            gtk::Builder::from_resource(&format!("{RESOURCE_PATH}/ui/shortcuts-dialog.ui"));
        if let Some(dialog) = builder.object::<adw::ShortcutsDialog>("shortcuts_dialog") {
            dialog.present(self.active_window().as_ref());
        }
    }
}
