//! The main window: folders, emails, reader. One class, ordered by
//! concern across the files of this module -- Rust lets each concern sit in
//! its own `impl` block without redeclaring anything.

mod accounts;
mod actions;
mod backfill;
mod composer;
mod folder_admin;
mod folders;
mod list;
mod message_tools;
mod moves;
mod outbox;
#[cfg(feature = "phone")]
mod phone;
mod queue;
mod reader;
mod rules;
mod single_keys;
mod smart_search;
mod sync;
mod threads;
mod watch;

use crate::application::RustleApplication;
use crate::avatar_loader::AvatarLoader;
use crate::objects::{EmailObject, SidebarItem, Unified};
use crate::settings as keys;
use crate::widgets::folder_row::FolderRow;
use crate::widgets::message_view::{self, Handlers, MessageView};
use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use rustle_core::db::Database;
use rustle_core::folders::FolderRole;
use rustle_core::models::{Account, Folder};
use rustle_core::outbox::InFlight;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

pub use composer::InlineComposer;
pub use moves::PendingMove;
pub use smart_search::SmartSearch;

/// Window action names, grouped by what enables and disables them together.
const MAIL_ACTIONS: [&str; 6] = [
    "toggle-read",
    "toggle-star",
    "toggle-pin",
    "archive",
    "trash",
    "move",
];
/// Live once a message has rendered.
const REPLY_FORWARD_ACTIONS: [&str; 7] = [
    "reply",
    "reply-all",
    "forward",
    "edit-draft",
    "print",
    "save-message",
    "show-source",
];

/// How long an archive/trash/move stays undoable before the real IMAP MOVE
/// runs. The Undo toast is shown for this window, so the two have to agree.
const MOVE_UNDO_MS: u64 = 5000;
/// Wait for typing to settle before running a search over FTS.
const SEARCH_DEBOUNCE_MS: u64 = 200;
/// How long a folder counts as freshly synced. Opening one costs a
/// connection, a login and a header fetch, which clicking between two
/// folders would otherwise pay for on every visit.
const FOLDER_SYNC_COOLDOWN_SECS: u64 = 60;

/// Gtk.Stack child names, matching the ids in main-window.blp.
const PAGE_MAIL: &str = "mail";
const PAGE_NO_ACCOUNT: &str = "no-account";
const PAGE_EMPTY: &str = "empty";
const PAGE_LIST: &str = "list";
const PAGE_LOADING: &str = "loading";
const PAGE_MESSAGE: &str = "message";
const PAGE_READER: &str = "reader";
const PAGE_COMPOSER: &str = "composer";

/// What the email list is showing.
#[derive(Clone, Debug)]
pub enum View {
    /// Every account's inbox, or its sent mail, at once.
    Unified(Unified),
    Folder(Folder),
}

/// Source UIDs stay protected while an optimistic move is pending or its
/// worker is in flight. Completed moves remain protected until a newest-page
/// sync confirms that the source UID is gone.
#[derive(Default)]
pub struct Tombstone {
    pub active: i32,
    pub awaiting: i32,
}

/// What put the connection banner up. Each source hides only its own, so
/// one recovering doesn't take down another's message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BannerSource {
    /// No network: overrides everything until it comes back.
    Offline,
    /// A sync couldn't reach or sign in to a server.
    Sync,
    /// Queued mail in the Outbox couldn't be sent.
    Outbox,
    /// Queued changes keep failing to reach the server. Takes the banner
    /// only when nothing else holds it.
    Queue,
    /// Evolution Data Server, where the accounts live, isn't installed.
    DataServer,
}

/// Everything the window mutates. Kept in one `RefCell` behind short
/// borrows: read what you need, drop the borrow, then act.
#[derive(Default)]
pub struct State {
    /// Every account, by id.
    pub accounts: HashMap<i64, Account>,
    /// Set once `load_mail_view` has run; None on an empty database, so
    /// everything per-account reads it through a guard.
    pub view: Option<View>,
    pub message_view: Option<MessageView>,
    pub search_timeout: Option<glib::SourceId>,
    pub rendered_id: Option<i64>,
    pub is_folder_refresh_suppressed: bool,
    pub is_selection_update_in_progress: bool,
    /// `queue_reader_update` has an idle waiting; further selection changes
    /// before it runs are folded into it.
    pub is_reader_update_pending: bool,
    /// A row's context menu is open on that row's widget: rebuilding the
    /// list would take the widget, and the menu, away. A refresh asked for
    /// meanwhile waits for the menu to close.
    pub is_row_menu_open: bool,
    pub is_refresh_deferred: bool,
    pub pending_moves: Vec<PendingMove>,
    pub pending_toast: Option<adw::Toast>,
    pub pending_timeout: Option<glib::SourceId>,
    pub move_tombstones: HashMap<(i64, String), Tombstone>,
    /// Accounts with a queue flush in flight, and those that asked for
    /// another while it ran.
    pub flushing_account_ids: HashSet<i64>,
    pub flush_again: HashSet<i64>,
    /// Flushes in a row that couldn't reach the server, per account.
    pub queue_failures: HashMap<i64, u32>,
    /// What each account row shows as waiting (0 or absent: nothing).
    pub pending_shown: HashMap<i64, usize>,
    /// Who the connection banner is showing for; None when it's hidden.
    pub banner: Option<BannerSource>,
    /// Load-on-scroll paging state, keyed by folder id.
    pub loaded_counts: HashMap<i64, u32>,
    pub folders_with_more_mail: HashMap<i64, bool>,
    pub folder_sync_times: HashMap<i64, Instant>,
    /// The whole-mailbox download in progress per account: the folders it
    /// has yet to finish, first one being fetched. An account with no entry
    /// has no sweep running.
    pub backfills: HashMap<i64, backfill::Backfill>,
    /// When each account's sweep last found every folder complete.
    pub backfill_finished: HashMap<i64, Instant>,
    /// Unread counts the server last reported for the folders we don't fetch.
    pub remote_unread_counts: HashMap<i64, u32>,
    /// The rows currently on screen, so badges refresh without a rebuild.
    pub folder_rows: HashMap<i64, FolderRow>,
    pub account_rows: HashMap<i64, FolderRow>,
    pub unified_row: Option<FolderRow>,
    /// The account ids and (id, parent_id) folder pairs the tree was last
    /// built from.
    pub folder_shape: (Vec<i64>, Vec<(i64, Option<i64>)>),
    /// The (id, email, picture) of each account the collapsed sidebar's
    /// account icons were built from.
    pub rail_accounts: Vec<(i64, String, String)>,
    pub account_roots: HashMap<i64, Vec<Folder>>,
    pub folder_children: HashMap<i64, Vec<Folder>>,
    /// Accounts with a sync in flight. A set, not a flag: every account
    /// syncs on the same tick.
    pub syncing_account_ids: HashSet<i64>,
    pub sync_timer: Option<glib::SourceId>,
    /// The IDLE thread per account, with the account it was started for so
    /// a changed server or address restarts it.
    pub inbox_watchers: HashMap<i64, (Account, Arc<rustle_core::watch::InboxWatch>)>,
    /// A change report waiting out its settle delay, per account.
    pub inbox_settle: HashMap<i64, glib::SourceId>,
    /// Accounts whose inbox changed while a sync was already running.
    pub inbox_resync_pending: HashSet<i64>,
    /// The IDLE thread on the open folder, when that isn't an inbox.
    pub folder_watcher: Option<(Folder, Account, Arc<rustle_core::watch::InboxWatch>)>,
    pub folder_settle: Option<glib::SourceId>,
    /// The open folder changed while its account was already syncing.
    pub folder_resync_pending: Option<i64>,
    /// logind's PrepareForSleep, for reconnecting on resume.
    pub resume_subscription: Option<gio::SignalSubscription>,
    pub is_online: bool,
    pub message_handlers: Option<Rc<Handlers>>,
    /// The Smart Search the list shows, once the assistant has answered.
    pub smart_search: Option<SmartSearch>,
    /// Bumped by every Smart Search and by clearing one, so late answers
    /// from an older one are dropped.
    pub smart_generation: u64,
    /// The assistant and server searches still out.
    pub smart_pending: u32,
    /// Emails the server matched for the typed search, and the query they
    /// answer; bumped generation drops answers to an older query.
    pub typed_matches: (String, HashSet<i64>),
    pub typed_generation: u64,
    pub typed_pending: u32,
    /// Wakes the window when the soonest scheduled Outbox message is due.
    pub outbox_timer: Option<glib::SourceId>,
    /// The bar above a message waiting in the Outbox.
    pub outbox_bar: Option<gtk::Box>,
    /// Accounts whose conversation-key sweep is running.
    pub thread_sweeps: HashSet<i64>,
    /// The composer open in the reader pane, if any.
    pub inline_composer: Option<InlineComposer>,
    /// Actions whose accelerators the inline composer's editor needs, held
    /// off while it has the focus, with the enabled state each goes back to.
    pub held_actions: HashMap<&'static str, bool>,
}

mod imp {
    use super::*;

    #[derive(Default, gtk::CompositeTemplate)]
    #[template(resource = "/io/github/turbinebmw/Rustle/ui/main-window.ui")]
    pub struct MainWindow {
        #[template_child]
        pub folder_list: TemplateChild<gtk::ListView>,
        #[template_child]
        pub email_list: TemplateChild<gtk::ListView>,
        #[template_child]
        pub email_scroller: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub sticky_day: TemplateChild<gtk::Label>,
        #[template_child]
        pub email_overlay: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub email_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub reader_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub reader_subject: TemplateChild<gtk::Label>,
        #[template_child]
        pub message_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub main_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub add_account_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub refresh_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub update_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub rail_update_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub search_bar: TemplateChild<gtk::SearchBar>,
        #[template_child]
        pub search_entry: TemplateChild<gtk::SearchEntry>,
        #[template_child]
        pub search_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub search_row: TemplateChild<gtk::Box>,
        #[template_child]
        pub ask_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub ask_spinner: TemplateChild<gtk::Spinner>,
        #[template_child]
        pub smart_summary: TemplateChild<gtk::Label>,
        #[template_child]
        pub unread_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub compose_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub reply_all_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub reply_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub forward_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub edit_draft_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub mark_read_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub star_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub pin_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub archive_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub archive_button_content: TemplateChild<adw::ButtonContent>,
        #[template_child]
        pub move_button: TemplateChild<gtk::MenuButton>,
        #[template_child]
        pub toast_overlay: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub connection_banner: TemplateChild<adw::Banner>,
        #[template_child]
        pub outer_split: TemplateChild<adw::OverlaySplitView>,
        #[template_child]
        pub inner_split: TemplateChild<adw::NavigationSplitView>,
        #[template_child]
        pub account_rail: TemplateChild<gtk::Box>,
        #[template_child]
        pub rail_inbox: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub rail_sent: TemplateChild<gtk::ToggleButton>,
        // The phone layout (window/phone.rs) rearranges these.
        #[template_child]
        pub folder_header: TemplateChild<adw::HeaderBar>,
        #[template_child]
        pub folder_rail: TemplateChild<gtk::Box>,
        #[template_child]
        pub list_toolbar: TemplateChild<adw::ToolbarView>,
        #[template_child]
        pub list_header: TemplateChild<adw::HeaderBar>,
        #[template_child]
        pub search_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub reader_pane: TemplateChild<gtk::Stack>,
        #[template_child]
        pub composer_slot: TemplateChild<adw::Bin>,
        #[template_child]
        pub reader_toolbar: TemplateChild<adw::ToolbarView>,
        #[template_child]
        pub reader_header: TemplateChild<adw::HeaderBar>,
        #[template_child]
        pub welcome_page: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub folder_resize_handle: TemplateChild<gtk::Box>,
        #[template_child]
        pub email_resize_handle: TemplateChild<gtk::Box>,

        pub db: OnceCell<Rc<RefCell<Database>>>,
        pub settings: OnceCell<gio::Settings>,
        /// The application's: the Outbox messages on their way.
        pub in_flight: OnceCell<Rc<RefCell<InFlight>>>,
        /// Evolution Data Server's registry signals, which re-read accounts.
        pub eds_subscription: RefCell<Option<gio::SignalSubscription>>,
        /// A re-read waiting for the registry's signals to settle.
        pub eds_refresh: RefCell<Option<glib::SourceId>>,
        pub state: RefCell<State>,
        pub folder_root_store: OnceCell<gio::ListStore>,
        pub folder_tree_model: OnceCell<gtk::TreeListModel>,
        pub folder_selection: OnceCell<gtk::SingleSelection>,
        // One persistent outer store of per-day sections, each a ListStore
        // of EmailObject, spliced in place on every refresh: swapping
        // in a new model makes GtkListView reset its scroll to the top, which
        // fights load-on-scroll. The flattened view is what the selection
        // and the list see; its sections drive the sticky day headers.
        pub email_sections: OnceCell<gio::ListStore>,
        pub email_model: OnceCell<gtk::FlattenListModel>,
        pub selection: OnceCell<gtk::MultiSelection>,
        pub avatars: OnceCell<AvatarLoader>,
        pub network: OnceCell<gio::NetworkMonitor>,
        pub is_closing: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MainWindow {
        const NAME: &'static str = "RustleMainWindow";
        type Type = super::MainWindow;
        type ParentType = adw::ApplicationWindow;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for MainWindow {}
    impl WidgetImpl for MainWindow {}
    impl WindowImpl for MainWindow {
        fn close_request(&self) -> glib::Propagation {
            self.obj().on_close_request()
        }
    }
    impl ApplicationWindowImpl for MainWindow {}
    impl AdwApplicationWindowImpl for MainWindow {}
}

glib::wrapper! {
    pub struct MainWindow(ObjectSubclass<imp::MainWindow>)
        @extends adw::ApplicationWindow, gtk::ApplicationWindow, gtk::Window, gtk::Widget,
        @implements gio::ActionGroup, gio::ActionMap, gtk::Accessible, gtk::Buildable,
                    gtk::ConstraintTarget, gtk::Native, gtk::Root, gtk::ShortcutManager;
}

impl MainWindow {
    /// The update buttons show while `app.update` is enabled, with its state
    /// as their tooltip.
    fn follow_update_action(&self, app: &RustleApplication) {
        let Some(action) = app.lookup_action(crate::update::ACTION) else {
            return;
        };
        let imp = self.imp();
        for button in [&*imp.update_button, &*imp.rail_update_button] {
            action
                .bind_property("enabled", button, "visible")
                .sync_create()
                .build();
            action
                .bind_property("state", button, "tooltip-text")
                .transform_to(|_, state: glib::Variant| state.str().map(str::to_owned))
                .sync_create()
                .build();
        }
    }

    pub fn new(
        app: &RustleApplication,
        db: Rc<RefCell<Database>>,
        settings: &gio::Settings,
    ) -> Self {
        let window: Self = glib::Object::builder().property("application", app).build();
        let imp = window.imp();
        let _ = imp.db.set(db);
        let _ = imp.settings.set(settings.clone());
        let _ = imp.in_flight.set(app.in_flight());

        window.set_default_size(
            settings.int(keys::WINDOW_WIDTH),
            settings.int(keys::WINDOW_HEIGHT),
        );
        if settings.boolean(keys::WINDOW_MAXIMIZED) {
            window.maximize();
        }
        // Drag limits mirror the <range> in the gschema: the schema stops a
        // bad stored value, these stop a drag from producing one.
        window.setup_sidebar_resize(
            &imp.folder_resize_handle,
            imp.outer_split.upcast_ref(),
            keys::FOLDER_WIDTH,
            180,
            500,
        );
        window.setup_sidebar_resize(
            &imp.email_resize_handle,
            imp.inner_split.upcast_ref(),
            keys::EMAIL_WIDTH,
            220,
            600,
        );
        imp.outer_split
            .set_show_sidebar(settings.boolean(keys::SHOW_FOLDER_SIDEBAR));
        // A see-through folder sidebar stays opaque while it floats over the
        // mail (style.css), and the window behind it is cleared or not to
        // match the Omarchy theme.
        let mark_collapsed = |split: &adw::OverlaySplitView| {
            if split.is_collapsed() {
                split.add_css_class("collapsed");
            } else {
                split.remove_css_class("collapsed");
            }
        };
        mark_collapsed(&imp.outer_split);
        imp.outer_split
            .connect_collapsed_notify(move |split| mark_collapsed(split));
        crate::omarchy::sync_transparency(&window);
        window.follow_update_action(app);

        let _ = imp.avatars.set(AvatarLoader::new(settings.clone()));
        settings.connect_changed(
            Some(keys::LOAD_SENDER_AVATARS),
            glib::clone!(
                #[weak]
                window,
                move |_, _| window.refresh_keeping_selection()
            ),
        );
        settings.connect_changed(
            Some(keys::SYNC_INTERVAL),
            glib::clone!(
                #[weak]
                window,
                move |_, _| window.reschedule_sync()
            ),
        );
        settings.connect_changed(
            Some(keys::GROUP_CONVERSATIONS),
            glib::clone!(
                #[weak]
                window,
                move |_, _| window.refresh_keeping_selection()
            ),
        );
        settings.connect_changed(
            Some(keys::DOWNLOAD_ALL_MAIL),
            glib::clone!(
                #[weak]
                window,
                move |_, _| window.start_all_backfills()
            ),
        );

        window.setup_actions();
        window.connect_widgets();
        window.setup_message_handlers();
        window.setup_smart_search();
        window.setup_inline_composer();
        window.setup_reader_tools();
        window.setup_single_keys();

        let network = gio::NetworkMonitor::default();
        imp.state.borrow_mut().is_online = network.is_network_available();
        network.connect_network_changed(glib::clone!(
            #[weak]
            window,
            move |_, is_available| window.on_network_changed(is_available)
        ));
        let _ = imp.network.set(network);
        window.watch_for_resume();

        window.build_mail_models();
        // After the models: the phone layout follows the list's selection.
        #[cfg(feature = "phone")]
        window.setup_phone();

        // The WebKit views carry the accent in their own stylesheet, so a
        // change in Settings re-renders the open message with the new colour.
        crate::accent::watch(glib::clone!(
            #[weak]
            window,
            move || {
                if window.state_mut().rendered_id.take().is_some() {
                    window.update_reader();
                }
            }
        ));

        // Actions start enabled, so the accelerators would stay live on a
        // window with nothing selected to act on.
        window.set_mail_actions_enabled(false);
        window.set_reply_forward_enabled(false);

        if !window.state().is_online {
            window.show_offline_banner(0);
        }

        // Accounts live in Evolution Data Server; what the database holds
        // shows at once and catches up when the registry answers.
        window.watch_eds();

        let has_accounts = window
            .db()
            .borrow()
            .accounts()
            .map(|a| !a.is_empty())
            .unwrap_or(false);
        if !has_accounts {
            imp.main_stack.set_visible_child_name(PAGE_NO_ACCOUNT);
            return window;
        }
        window.load_mail_view();
        window
    }

    // --- shared access ----------------------------------------------------

    pub(super) fn db(&self) -> Rc<RefCell<Database>> {
        self.imp().db.get().expect("set at construction").clone()
    }

    /// The Outbox messages on their way, app-wide. Not a window's own:
    /// every main window drains the same Outbox.
    pub(super) fn in_flight(&self) -> Rc<RefCell<InFlight>> {
        self.imp()
            .in_flight
            .get()
            .expect("set at construction")
            .clone()
    }

    pub(super) fn settings(&self) -> gio::Settings {
        self.imp()
            .settings
            .get()
            .expect("set at construction")
            .clone()
    }

    pub(super) fn state(&self) -> std::cell::Ref<'_, State> {
        self.imp().state.borrow()
    }

    pub(super) fn state_mut(&self) -> std::cell::RefMut<'_, State> {
        self.imp().state.borrow_mut()
    }

    pub(super) fn avatars(&self) -> AvatarLoader {
        self.imp()
            .avatars
            .get()
            .expect("set at construction")
            .clone()
    }

    pub(super) fn email_sections(&self) -> gio::ListStore {
        self.imp()
            .email_sections
            .get()
            .expect("built at construction")
            .clone()
    }

    /// Every listed email in display order, sections flattened.
    pub(super) fn email_model(&self) -> gtk::FlattenListModel {
        self.imp()
            .email_model
            .get()
            .expect("built at construction")
            .clone()
    }

    pub(super) fn selection(&self) -> gtk::MultiSelection {
        self.imp()
            .selection
            .get()
            .expect("built at construction")
            .clone()
    }

    pub(super) fn toast(&self, text: &str) {
        self.imp().toast_overlay.add_toast(adw::Toast::new(text));
    }

    /// The account owning a folder, by folder id. Every per-account action
    /// resolves its account this way, so the unified inbox -- where one
    /// selection can span accounts -- needs no special case.
    pub(super) fn account_for_folder(&self, folder_id: i64) -> Option<(Account, Folder)> {
        let folder = self.db().borrow().folder(folder_id).ok().flatten()?;
        let account = self.state().accounts.get(&folder.account_id).cloned()?;
        Some((account, folder))
    }

    /// The folders the list is showing: one, or the same one of every account.
    pub(super) fn current_folders(&self) -> Vec<Folder> {
        let view = self.state().view.clone();
        match view {
            None => Vec::new(),
            Some(View::Folder(folder)) => vec![folder],
            Some(View::Unified(which)) => self.folders_with_role(which.role()),
        }
    }

    pub(super) fn current_folder_ids(&self) -> Vec<i64> {
        self.current_folders()
            .into_iter()
            .map(|folder| folder.id)
            .collect()
    }

    /// The single open folder, or None in a unified view.
    pub(super) fn current_folder(&self) -> Option<Folder> {
        let view = self.state().view.clone();
        match view {
            Some(View::Folder(folder)) => Some(folder),
            _ => None,
        }
    }

    /// Whether the list is of mail the user wrote, so its rows name who a
    /// message went to. Read off the view alone: rows ask on every bind.
    pub(super) fn is_outgoing_view(&self) -> bool {
        match &self.state().view {
            None => false,
            Some(View::Folder(folder)) => rustle_core::folders::is_outgoing_folder(&folder.name),
            Some(View::Unified(which)) => which.role() == FolderRole::Sent,
        }
    }

    pub(super) fn is_unified_view(&self) -> bool {
        matches!(self.state().view, Some(View::Unified(_)))
    }

    /// Each account's inbox, as far as the database knows them.
    pub(super) fn inbox_folders(&self) -> Vec<Folder> {
        self.folders_with_role(FolderRole::Inbox)
    }

    /// Each account's folder for `role`, skipping the accounts without one.
    fn folders_with_role(&self, role: FolderRole) -> Vec<Folder> {
        let account_ids: Vec<i64> = {
            let state = self.state();
            let mut ids: Vec<i64> = state.accounts.keys().copied().collect();
            ids.sort();
            ids
        };
        let db = self.db();
        let db = db.borrow();
        account_ids
            .into_iter()
            .filter_map(|account_id| {
                let folders = db.folders_for_account(account_id).ok()?;
                let name = rustle_core::folders::mailbox_with_role(
                    folders.iter().map(|f| f.name.as_str()),
                    role,
                )?;
                folders.iter().find(|f| f.name == name).cloned()
            })
            .collect()
    }

    // --- lifecycle --------------------------------------------------------

    fn connect_widgets(&self) {
        let imp = self.imp();

        imp.add_account_button.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.on_add_account_clicked()
        ));
        imp.refresh_button.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.on_refresh_clicked()
        ));
        imp.compose_button.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.on_compose_clicked()
        ));
        imp.reply_button.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.open_reply(false)
        ));
        imp.reply_all_button.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.open_reply(true)
        ));
        imp.forward_button.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.open_forward()
        ));
        imp.connection_banner.connect_button_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.on_banner_retry()
        ));

        imp.search_bar.set_key_capture_widget(Some(self));
        imp.search_entry.connect_search_changed(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.on_search_changed()
        ));
        imp.search_bar
            .connect_search_mode_enabled_notify(glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |bar| {
                    // Closing the search bar clears the query so the full list comes back.
                    if !bar.is_search_mode() {
                        window.imp().search_entry.set_text("");
                    }
                }
            ));
        imp.unread_button.connect_toggled(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.refresh_emails(&[])
        ));
        // Load older mail when the list is scrolled to the bottom.
        imp.email_scroller.connect_edge_reached(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, position| window.on_list_edge_reached(position)
        ));
        // The sticky day label tracks whichever row is at the top edge.
        imp.email_overlay.connect_get_child_position(glib::clone!(
            #[weak(rename_to = window)]
            self,
            #[upgrade_or]
            None,
            move |_, _| Some(window.place_sticky_day())
        ));
        imp.email_scroller
            .vadjustment()
            .connect_value_changed(glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |_| window.update_sticky_day()
            ));
        // Presenting the window again after close released the reading pane
        // re-renders whatever is still selected.
        self.connect_map(|window| window.update_reader());
    }

    /// Show the mail view over every account at once. Runs once per window,
    /// or again when the first account is added to an empty database.
    pub(super) fn load_mail_view(&self) {
        let imp = self.imp();
        imp.reader_stack.set_visible_child_name(PAGE_EMPTY);
        imp.main_stack.set_visible_child_name(PAGE_MAIL);
        // reload_folders selects the inbox, which fetches it via the
        // selection handler; the sync below covers the other accounts, and
        // bootstraps a fresh one whose folders aren't in the database yet.
        self.reload_folders();
        self.reschedule_sync();
        if self.state().is_online {
            self.sync_all(true);
        }
        // Changes left queued from last time show while they wait.
        self.update_queue_status();
        self.apply_debug_hooks();
    }

    /// Development aids, read from the environment so a checkout can be
    /// exercised without clicking: `RUSTLE_DEBUG_OPEN=<folder id>:<uid>`
    /// opens that message, `RUSTLE_DEBUG_COMPOSE=1` opens the composer.
    fn apply_debug_hooks(&self) {
        if let Ok(target) = std::env::var("RUSTLE_DEBUG_OPEN") {
            if let Some((folder_id, uid)) = target.split_once(':') {
                if let Ok(folder_id) = folder_id.parse::<i64>() {
                    let uid = uid.to_string();
                    glib::idle_add_local_once(glib::clone!(
                        #[weak(rename_to = window)]
                        self,
                        move || window.open_email(folder_id, &uid)
                    ));
                }
            }
        }
        if std::env::var_os("RUSTLE_DEBUG_COMPOSE").is_some() {
            glib::idle_add_local_once(glib::clone!(
                #[weak(rename_to = window)]
                self,
                move || window.on_compose_clicked()
            ));
        }
    }

    /// Let `handle` drag `split`'s sidebar, remembering the width under `key`.
    /// libadwaita has no resizable split view, so the width is pinned by
    /// setting the sidebar's minimum and maximum to the same value.
    fn setup_sidebar_resize(
        &self,
        handle: &gtk::Box,
        split: &gtk::Widget,
        key: &'static str,
        lower: i32,
        upper: i32,
    ) {
        let settings = self.settings();
        pin_sidebar_width(split, settings.int(key).clamp(lower, upper));
        handle.set_cursor(gdk::Cursor::from_name("col-resize", None).as_ref());
        // A collapsed sidebar fills the window, which would leave the handle
        // stranded over the middle of the content.
        split
            .bind_property("collapsed", handle, "visible")
            .flags(glib::BindingFlags::SYNC_CREATE | glib::BindingFlags::INVERT_BOOLEAN)
            .build();

        let gesture = gtk::GestureDrag::new();
        let start = Rc::new(Cell::new((0.0f64, 0.0f64)));
        gesture.connect_drag_begin(glib::clone!(
            #[weak]
            split,
            #[strong]
            start,
            move |gesture, _, _| start.set((sidebar_width(&split), pointer_x(gesture)))
        ));
        gesture.connect_drag_update(glib::clone!(
            #[weak]
            split,
            #[strong]
            start,
            move |gesture, _, _| {
                let (start_width, start_x) = start.get();
                let width = start_width + pointer_x(gesture) - start_x;
                pin_sidebar_width(&split, (width as i32).clamp(lower, upper));
            }
        ));
        handle.add_controller(gesture);
    }

    fn on_close_request(&self) -> glib::Propagation {
        let settings = self.settings();
        let should_hide = settings.boolean(keys::RUN_IN_BACKGROUND);
        // Going for good, an inline composer with something written in it
        // asks what its own window would, and the close waits on the
        // answer. Hidden, the window keeps it for when it comes back.
        let composer = self
            .inline_composer()
            .filter(|composer| !should_hide && composer.has_unsaved_changes());
        if let Some(composer) = composer {
            composer.ask_before_leaving(glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |has_gone| {
                    if has_gone {
                        window.close();
                    }
                }
            ));
            return glib::Propagation::Stop;
        }
        // Queued, so a move still in its undo window outlives the window.
        self.commit_pending_moves();
        let imp = self.imp();
        let (width, height) = self.default_size();
        let _ = settings.set_int(keys::WINDOW_WIDTH, width);
        let _ = settings.set_int(keys::WINDOW_HEIGHT, height);
        let _ = settings.set_boolean(keys::WINDOW_MAXIMIZED, self.is_maximized());
        let _ = settings.set_int(
            keys::FOLDER_WIDTH,
            imp.outer_split.min_sidebar_width() as i32,
        );
        let _ = settings.set_int(
            keys::EMAIL_WIDTH,
            imp.inner_split.min_sidebar_width() as i32,
        );
        // A collapsed sidebar is hidden by the breakpoint, not by choice.
        if !imp.outer_split.is_collapsed() {
            let _ =
                settings.set_boolean(keys::SHOW_FOLDER_SIDEBAR, imp.outer_split.shows_sidebar());
        }
        // Nothing on screen to render, so give the web process back.
        message_view::release_anchor();

        if should_hide {
            // connect_map renders the reading pane again when the window returns.
            {
                let mut state = self.state_mut();
                state.rendered_id = None;
            }
            self.clear_message();
            imp.reader_stack.set_visible_child_name(PAGE_EMPTY);
            self.set_visible(false);
            self.notify_background();
            // Keep the app alive so the sync timer keeps running.
            return glib::Propagation::Stop;
        }

        imp.is_closing.set(true);
        self.stop_inbox_watchers();
        if let Some(timer) = self.state_mut().sync_timer.take() {
            timer.remove();
        }
        if let Some(timeout) = self.state_mut().search_timeout.take() {
            timeout.remove();
        }
        glib::Propagation::Proceed
    }

    /// Show the list a notification about `folder_id` points at: the unified
    /// inbox when the user prefers it and the folder is one of its inboxes,
    /// otherwise the folder itself.
    pub fn show_notified_folder(&self, folder_id: i64) {
        if self.state().view.is_none() {
            return;
        }
        let wants_unified = self.settings().string(keys::NOTIFICATION_OPENS) == "unified";
        if wants_unified
            && self
                .inbox_folders()
                .iter()
                .any(|folder| folder.id == folder_id)
            && self.select_unified_view(Unified::Inbox)
        {
            return;
        }
        self.select_folder_by_id(folder_id);
    }

    /// Open one message by IMAP UID (from a notification). Clearing
    /// `rendered_id` makes the reader rebuild even if the message is already
    /// shown, so the usual open path marks it read.
    pub fn open_email(&self, folder_id: i64, uid: &str) {
        if self.state().view.is_none() {
            return;
        }
        self.show_notified_folder(folder_id);
        let model = self.email_model();
        for index in 0..model.n_items() {
            let Some(email) = model.item(index).and_downcast::<EmailObject>() else {
                continue;
            };
            // UIDs repeat across folders, and the unified inbox lists several.
            let holds_uid =
                email.with(|c| c.folder_id == folder_id && c.server_id.as_deref() == Some(uid));
            if holds_uid {
                self.state_mut().rendered_id = None;
                let selection = self.selection();
                selection.unselect_all();
                selection.select_item(index, true);
                self.update_reader();
                return;
            }
        }
    }

    pub(super) fn sidebar_item_at(&self, position: u32) -> Option<SidebarItem> {
        let model = self.imp().folder_tree_model.get()?;
        let tree_row = model.item(position).and_downcast::<gtk::TreeListRow>()?;
        tree_row.item().and_downcast::<SidebarItem>()
    }
}

/// Both split view types name their sidebar bounds the same, so the resize
/// handles go through the properties rather than either type's setters.
fn sidebar_width(split: &gtk::Widget) -> f64 {
    split.property("min-sidebar-width")
}

fn pin_sidebar_width(split: &gtk::Widget, width: i32) {
    split.set_property("max-sidebar-width", width as f64);
    split.set_property("min-sidebar-width", width as f64);
}

/// The pointer's x within the window, not within the handle: the handle
/// rides the trailing edge of the sidebar it resizes, so its own coordinates
/// move underneath the drag.
fn pointer_x(gesture: &gtk::GestureDrag) -> f64 {
    gesture
        .current_sequence()
        .and_then(|sequence| gesture.last_event(Some(&sequence)))
        .and_then(|event| event.position())
        .map(|(x, _)| x)
        .unwrap_or(0.0)
}
