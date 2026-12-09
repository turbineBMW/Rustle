//! Preferences: bound straight to GSettings, except autostart, which the
//! desktop portal decides -- or, on a desktop without its Background portal,
//! `autostart` sets up itself.

use crate::i18n::{self, gettext};
use crate::omarchy;
use crate::settings as keys;
use crate::sound;
use crate::widgets::sound_row;
use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::gio;
use gtk::glib;
use rustle_core::assistant::Harness;
use std::cell::{Cell, RefCell};

/// The notification-target combo, in row order: the value stored in
/// GSettings and the label shown for it.
fn notification_targets() -> [(&'static str, String); 2] {
    [
        ("account", gettext("Account")),
        ("unified", gettext("Unified Inbox")),
    ]
}

/// The sync-interval combo, in row order: the minute value stored in
/// GSettings and the label shown for it. 0 = manual only.
fn sync_intervals() -> [(i32, String); 5] {
    [
        (0, gettext("Manually")),
        (5, gettext("Every 5 minutes")),
        (15, gettext("Every 15 minutes")),
        (30, gettext("Every 30 minutes")),
        (60, gettext("Every hour")),
    ]
}

const DEFAULT_SYNC_INTERVAL_MINUTES: i32 = 15;

const PORTAL_NAME: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const BACKGROUND_INTERFACE: &str = "org.freedesktop.portal.Background";
const REQUEST_INTERFACE: &str = "org.freedesktop.portal.Request";

mod imp {
    use super::*;

    #[derive(Default, gtk::CompositeTemplate)]
    #[template(resource = "/io/github/turbinebmw/Rustle/ui/preferences-dialog.ui")]
    pub struct PreferencesDialog {
        #[template_child]
        pub notifications_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub sound_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub notification_opens_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub images_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub avatars_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub spell_check_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub undo_send_row: TemplateChild<adw::SpinRow>,
        #[template_child]
        pub confirm_from_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub single_keys_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub group_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub background_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub autostart_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub interval_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub all_mail_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub assistant_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub assistant_model_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub appearance_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub omarchy_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub transparent_sidebar_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub sidebar_opacity_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub sidebar_opacity_scale: TemplateChild<gtk::Scale>,
        pub settings: RefCell<Option<gio::Settings>>,
        pub autostart_subscription: Cell<Option<gio::SignalSubscriptionId>>,
        pub is_settling: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PreferencesDialog {
        const NAME: &'static str = "RustlePreferencesDialog";
        type Type = super::PreferencesDialog;
        type ParentType = adw::PreferencesDialog;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for PreferencesDialog {}
    impl WidgetImpl for PreferencesDialog {}
    impl AdwDialogImpl for PreferencesDialog {}
    impl PreferencesDialogImpl for PreferencesDialog {}
}

glib::wrapper! {
    pub struct PreferencesDialog(ObjectSubclass<imp::PreferencesDialog>)
        @extends adw::PreferencesDialog, adw::Dialog, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl PreferencesDialog {
    pub fn new(settings: &gio::Settings) -> Self {
        let dialog: Self = glib::Object::new();
        let imp = dialog.imp();
        imp.settings.replace(Some(settings.clone()));

        settings
            .bind(keys::NOTIFICATIONS, &*imp.notifications_row, "active")
            .build();
        sound_row::setup(
            &imp.sound_row,
            sound::default_sound(settings),
            None,
            glib::clone!(
                #[weak]
                dialog,
                move |choice| {
                    if let Some(settings) = dialog.imp().settings.borrow().as_ref() {
                        let _ = settings.set_string(keys::NOTIFICATION_SOUND, &choice.as_setting());
                    }
                }
            ),
        );
        dialog.setup_notification_opens(settings);
        settings
            .bind(keys::LOAD_REMOTE_IMAGES, &*imp.images_row, "active")
            .build();
        settings
            .bind(keys::LOAD_SENDER_AVATARS, &*imp.avatars_row, "active")
            .build();
        settings
            .bind(keys::SPELL_CHECK, &*imp.spell_check_row, "active")
            .build();
        settings
            .bind(keys::RUN_IN_BACKGROUND, &*imp.background_row, "active")
            .build();
        settings
            .bind(keys::UNDO_SEND_SECONDS, &*imp.undo_send_row, "value")
            .build();
        settings
            .bind(keys::CONFIRM_SEND_ACCOUNT, &*imp.confirm_from_row, "active")
            .build();
        settings
            .bind(keys::SINGLE_KEY_SHORTCUTS, &*imp.single_keys_row, "active")
            .build();
        settings
            .bind(keys::GROUP_CONVERSATIONS, &*imp.group_row, "active")
            .build();
        settings
            .bind(keys::DOWNLOAD_ALL_MAIL, &*imp.all_mail_row, "active")
            .build();

        dialog.setup_assistant(settings);

        // Following the theme is only offered where there is an Omarchy
        // theme to follow; the key is inert everywhere else. The sidebar
        // rows apply anywhere. `omarchy.rs` reacts to all three.
        imp.omarchy_row.set_visible(omarchy::detected());
        imp.omarchy_row.set_subtitle(&match omarchy::theme_name() {
            Some(name) => i18n::format(
                &gettext("Take colours from the desktop theme, currently {theme}"),
                &[("theme", &name)],
            ),
            None => gettext("Take colours from the desktop theme"),
        });
        settings
            .bind(keys::FOLLOW_OMARCHY_THEME, &*imp.omarchy_row, "active")
            .build();
        settings
            .bind(
                keys::TRANSPARENT_SIDEBAR,
                &*imp.transparent_sidebar_row,
                "active",
            )
            .build();
        settings
            .bind(
                keys::TRANSPARENT_SIDEBAR,
                &*imp.sidebar_opacity_row,
                "sensitive",
            )
            .get()
            .build();
        imp.sidebar_opacity_scale
            .set_format_value_func(|_, value| format!("{}%", (value * 100.0).round()));
        settings
            .bind(
                keys::SIDEBAR_OPACITY,
                &imp.sidebar_opacity_scale.adjustment(),
                "value",
            )
            .build();

        let intervals = sync_intervals();
        let labels: Vec<&str> = intervals.iter().map(|(_, label)| label.as_str()).collect();
        imp.interval_row
            .set_model(Some(&gtk::StringList::new(&labels)));
        imp.interval_row
            .set_selected(Self::interval_index(settings.int(keys::SYNC_INTERVAL)));
        imp.interval_row.connect_selected_notify(glib::clone!(
            #[weak]
            dialog,
            move |row| {
                let (minutes, _) = &sync_intervals()[row.selected() as usize];
                if let Some(settings) = dialog.imp().settings.borrow().as_ref() {
                    let _ = settings.set_int(keys::SYNC_INTERVAL, *minutes);
                }
            }
        ));

        // Not bound to GSettings: the portal decides, and the key only
        // records its answer, so the row follows the reply, not the click.
        imp.autostart_row
            .set_active(settings.boolean(keys::START_AT_LOGIN));
        imp.autostart_row.connect_active_notify(glib::clone!(
            #[weak]
            dialog,
            move |row| dialog.on_autostart_toggled(row.is_active())
        ));
        dialog
    }

    /// Where a clicked notification lands; moot with notifications off.
    fn setup_notification_opens(&self, settings: &gio::Settings) {
        let imp = self.imp();
        let row = &imp.notification_opens_row;
        let targets = notification_targets();
        let labels: Vec<&str> = targets.iter().map(|(_, label)| label.as_str()).collect();
        row.set_model(Some(&gtk::StringList::new(&labels)));
        let current = settings.string(keys::NOTIFICATION_OPENS);
        let index = targets
            .iter()
            .position(|(value, _)| *value == current.as_str())
            .unwrap_or(0);
        row.set_selected(index as u32);
        row.connect_selected_notify(glib::clone!(
            #[weak(rename_to = dialog)]
            self,
            move |row| {
                let Some((value, _)) = notification_targets().get(row.selected() as usize).cloned()
                else {
                    return;
                };
                if let Some(settings) = dialog.imp().settings.borrow().as_ref() {
                    let _ = settings.set_string(keys::NOTIFICATION_OPENS, value);
                }
            }
        ));
        settings
            .bind(keys::NOTIFICATIONS, &**row, "sensitive")
            .get_only()
            .build();
    }

    /// Off, or one of the tools; one not on this machine says so. The
    /// model is the tool's own name for it, so it is free text.
    fn setup_assistant(&self, settings: &gio::Settings) {
        let imp = self.imp();
        let mut labels = vec![gettext("Off")];
        labels.extend(Harness::ALL.iter().map(|harness| {
            if harness.program().is_some() {
                harness.label().to_string()
            } else {
                i18n::format(
                    &gettext("{tool} (not installed)"),
                    &[("tool", harness.label())],
                )
            }
        }));
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        imp.assistant_row
            .set_model(Some(&gtk::StringList::new(&labels)));
        let current = Harness::parse(&settings.string(keys::ASSISTANT));
        let index = current
            .and_then(|harness| Harness::ALL.iter().position(|each| *each == harness))
            .map_or(0, |position| position + 1);
        imp.assistant_row.set_selected(index as u32);
        imp.assistant_row.connect_selected_notify(glib::clone!(
            #[weak(rename_to = dialog)]
            self,
            move |row| {
                let id = match row.selected() {
                    0 => "",
                    n => Harness::ALL
                        .get(n as usize - 1)
                        .map_or("", |harness| harness.id()),
                };
                if let Some(settings) = dialog.imp().settings.borrow().as_ref() {
                    let _ = settings.set_string(keys::ASSISTANT, id);
                }
            }
        ));
        settings
            .bind(keys::ASSISTANT_MODEL, &*imp.assistant_model_row, "text")
            .build();
        settings
            .bind(keys::ASSISTANT, &*imp.assistant_model_row, "sensitive")
            .get_only()
            .mapping(|value, _| Some((!value.get::<String>()?.is_empty()).to_value()))
            .build();
    }

    /// The combo row for a stored interval, falling back to the default.
    fn interval_index(minutes: i32) -> u32 {
        let intervals = sync_intervals();
        let wanted = if intervals.iter().any(|(value, _)| *value == minutes) {
            minutes
        } else {
            DEFAULT_SYNC_INTERVAL_MINUTES
        };
        intervals
            .iter()
            .position(|(value, _)| *value == wanted)
            .unwrap_or(0) as u32
    }

    fn settings(&self) -> gio::Settings {
        self.imp()
            .settings
            .borrow()
            .clone()
            .expect("set at construction")
    }

    fn on_autostart_toggled(&self, is_wanted: bool) {
        let imp = self.imp();
        // Also the exit for the row being put back after a refused request.
        if imp.is_settling.get() || is_wanted == self.settings().boolean(keys::START_AT_LOGIN) {
            return;
        }
        // A second request before the first answer would leave the row
        // showing the losing one, so the row waits until the portal replied.
        imp.autostart_row.set_sensitive(false);
        let this = self.downgrade();
        glib::spawn_future_local(async move {
            let Some(dialog) = this.upgrade() else { return };
            if let Err(error) = dialog.request_autostart(is_wanted).await {
                log::error!("could not reach the background portal: {error}");
                let current = dialog.settings().boolean(keys::START_AT_LOGIN);
                dialog.settle_autostart(
                    current,
                    Some(gettext("Could not reach the desktop portal.")),
                );
            }
        });
    }

    async fn request_autostart(&self, is_wanted: bool) -> Result<(), glib::Error> {
        #[allow(deprecated)]
        let bus = gio::bus_get_future(gio::BusType::Session).await?;
        // The reply comes back as a signal on a path derived from the token,
        // so subscribe before asking -- the portal may answer immediately.
        let token = format!("rustle_{}", glib::uuid_string_random().replace('-', "_"));
        let sender = bus
            .unique_name()
            .map(|name| name.trim_start_matches(':').replace('.', "_"))
            .unwrap_or_default();
        let request_path = format!("{PORTAL_PATH}/request/{sender}/{token}");
        let this = self.downgrade();
        #[allow(deprecated)]
        let subscription = bus.signal_subscribe(
            Some(PORTAL_NAME),
            Some(REQUEST_INTERFACE),
            Some("Response"),
            Some(&request_path),
            None,
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, parameters| {
                if let Some(dialog) = this.upgrade() {
                    dialog.on_autostart_response(parameters);
                }
            },
        );
        self.imp().autostart_subscription.set(Some(subscription));

        let options = glib::VariantDict::new(None);
        options.insert("handle_token", token);
        options.insert(
            "reason",
            gettext("Rustle checks for new mail after you log in."),
        );
        options.insert("autostart", is_wanted);
        // Becomes the Exec line of the autostart entry the portal writes.
        options.insert(
            "commandline",
            vec!["rustle".to_string(), "--hidden".to_string()],
        );
        let parameters = glib::Variant::tuple_from_iter(["".to_variant(), options.end()]);
        let result = bus
            .call_future(
                Some(PORTAL_NAME),
                PORTAL_PATH,
                BACKGROUND_INTERFACE,
                "RequestBackground",
                Some(&parameters),
                None,
                gio::DBusCallFlags::NONE,
                -1,
            )
            .await;
        if let Err(error) = result {
            if is_missing_portal(&error) {
                self.autostart_without_portal(&bus, is_wanted).await;
                return Ok(());
            }
            log::error!("background portal refused the autostart request: {error}");
            let current = self.settings().boolean(keys::START_AT_LOGIN);
            self.settle_autostart(
                current,
                Some(gettext("Could not change whether Rustle starts at login.")),
            );
        }
        Ok(())
    }

    /// No Background portal here (Hyprland and other compositors' portal
    /// backends don't offer it): enable the systemd user unit, or write an
    /// autostart entry.
    async fn autostart_without_portal(&self, bus: &gio::DBusConnection, is_wanted: bool) {
        match crate::autostart::set(bus, is_wanted).await {
            Ok(method) => {
                log::info!("start at login set to {is_wanted} without the portal ({method:?})");
                self.settle_autostart(is_wanted, None);
            }
            Err(error) => {
                log::error!("could not set start at login to {is_wanted}: {error}");
                let current = self.settings().boolean(keys::START_AT_LOGIN);
                self.settle_autostart(
                    current,
                    Some(gettext("Could not change whether Rustle starts at login.")),
                );
            }
        }
    }

    fn on_autostart_response(&self, parameters: &glib::Variant) {
        let response = parameters.child_value(0).get::<u32>().unwrap_or(1);
        let results = parameters.child_value(1);
        let is_wanted = self.imp().autostart_row.is_active();
        // A non-zero response is a cancel or a failure: nothing was changed.
        let is_enabled = if response == 0 {
            glib::VariantDict::new(Some(&results))
                .lookup::<bool>("autostart")
                .ok()
                .flatten()
                .unwrap_or(false)
        } else {
            self.settings().boolean(keys::START_AT_LOGIN)
        };
        let message = if is_enabled != is_wanted {
            log::warn!(
                "background portal did not set autostart to {is_wanted} (response {response})"
            );
            Some(gettext("Could not change whether Rustle starts at login."))
        } else {
            None
        };
        self.settle_autostart(is_enabled, message);
    }

    /// Record what the portal actually did and match the row to it.
    fn settle_autostart(&self, is_enabled: bool, message: Option<String>) {
        let imp = self.imp();
        if let Some(subscription) = imp.autostart_subscription.take() {
            if let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) {
                #[allow(deprecated)]
                bus.signal_unsubscribe(subscription);
            }
        }
        // Before the row, so the notify handler sees them agree and stops.
        let _ = self
            .settings()
            .set_boolean(keys::START_AT_LOGIN, is_enabled);
        imp.is_settling.set(true);
        imp.autostart_row.set_active(is_enabled);
        imp.is_settling.set(false);
        imp.autostart_row.set_sensitive(true);
        if let Some(message) = message {
            self.add_toast(adw::Toast::new(&message));
        }
    }
}

/// The desktop has no portal, or one without the Background interface.
fn is_missing_portal(error: &glib::Error) -> bool {
    error.matches(gio::DBusError::UnknownMethod)
        || error.matches(gio::DBusError::UnknownInterface)
        || error.matches(gio::DBusError::UnknownObject)
        || error.matches(gio::DBusError::ServiceUnknown)
}
