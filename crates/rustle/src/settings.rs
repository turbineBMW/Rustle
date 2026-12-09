//! GSettings, with the schema found either installed or in the build tree.

use crate::config::{APP_ID, BUILT_SCHEMA_DIR};
use gtk::gio;

pub const SYNC_INTERVAL: &str = "sync-interval-minutes";
pub const DOWNLOAD_ALL_MAIL: &str = "download-all-mail";
pub const NOTIFICATIONS: &str = "notifications";
pub const NOTIFICATION_SOUND: &str = "notification-sound";
pub const NOTIFICATION_OPENS: &str = "notification-opens";
pub const LOAD_REMOTE_IMAGES: &str = "load-remote-images";
pub const LOAD_SENDER_AVATARS: &str = "load-sender-avatars";
pub const READER_ZOOM: &str = "reader-zoom";
pub const UNDO_SEND_SECONDS: &str = "undo-send-seconds";
pub const CONFIRM_SEND_ACCOUNT: &str = "confirm-send-account";
pub const SINGLE_KEY_SHORTCUTS: &str = "single-key-shortcuts";
pub const GROUP_CONVERSATIONS: &str = "group-conversations";
pub const SPELL_CHECK: &str = "spell-check";
pub const ASSISTANT: &str = "assistant";
pub const ASSISTANT_MODEL: &str = "assistant-model";
pub const BRIDGE_PHOTO_PORT: &str = "bridge-photo-port";
pub const FOLLOW_OMARCHY_THEME: &str = "follow-omarchy-theme";
pub const TRANSPARENT_SIDEBAR: &str = "transparent-sidebar";
pub const SIDEBAR_OPACITY: &str = "sidebar-opacity";
pub const THEME_SIDEBAR_OPACITY_ADOPTED: &str = "theme-sidebar-opacity-adopted";
pub const RUN_IN_BACKGROUND: &str = "run-in-background";
pub const START_AT_LOGIN: &str = "start-at-login";
pub const BACKGROUND_NOTICE_SHOWN: &str = "background-notice-shown";
pub const WINDOW_WIDTH: &str = "window-width";
pub const WINDOW_HEIGHT: &str = "window-height";
pub const WINDOW_MAXIMIZED: &str = "window-maximized";
pub const FOLDER_WIDTH: &str = "folder-sidebar-width";
pub const SHOW_FOLDER_SIDEBAR: &str = "show-folder-sidebar";
// Retain the persisted key so existing sidebar widths survive the rename.
pub const EMAIL_WIDTH: &str = "conversation-sidebar-width";

/// The app's settings. Prefers the installed schema; falls back to the one
/// build.rs compiled so a checkout runs without `make install`.
pub fn load() -> gio::Settings {
    let installed =
        gio::SettingsSchemaSource::default().and_then(|source| source.lookup(APP_ID, true));
    match installed {
        Some(_) => gio::Settings::new(APP_ID),
        None => {
            let source = gio::SettingsSchemaSource::from_directory(BUILT_SCHEMA_DIR, None, false)
                .expect("build.rs compiled the schema");
            let schema = source
                .lookup(APP_ID, false)
                .expect("the schema names the app id");
            gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None)
        }
    }
}
