//! One row of the email list.

use crate::account_colors;
use crate::account_pictures;
use crate::avatar_loader::{self, AvatarLoader};
use crate::i18n;
use crate::objects::EmailObject;
use adw::prelude::*;
use gtk::glib;
use gtk::pango;
use gtk::subclass::prelude::*;
use rustle_core::mime::displayable;
use rustle_core::models::{Account, Email};
use rustle_core::subject;
use std::cell::{Cell, RefCell};

mod imp {
    use super::*;

    pub struct EmailRow {
        pub avatar: adw::Avatar,
        pub sender: gtk::Label,
        pub star: gtk::Image,
        pub pin: gtk::Image,
        pub date: gtk::Label,
        /// The list or project a message came through (`[FieldHook]`),
        /// lifted off the subject into a chip.
        pub tag: gtk::Label,
        pub subject: gtk::Label,
        pub preview: gtk::Label,
        /// The unified inbox's mark of which account a message is in, on the
        /// sender's avatar: the account's picture, else a dot in its colour.
        pub account_picture: adw::Avatar,
        pub account_dot: gtk::Box,
        pub address: RefCell<String>,
        pub date_value: RefCell<String>,
        pub pinned: Cell<bool>,
        pub email_id: Cell<i64>,
        pub avatars: RefCell<Option<AvatarLoader>>,
        /// The email this row is bound to, and the handler following it.
        pub watched: RefCell<Option<(EmailObject, glib::SignalHandlerId)>>,
    }

    impl Default for EmailRow {
        fn default() -> Self {
            let label = |classes: &[&str]| {
                gtk::Label::builder()
                    .xalign(0.0)
                    .ellipsize(pango::EllipsizeMode::End)
                    .css_classes(classes)
                    .build()
            };
            EmailRow {
                avatar: adw::Avatar::new(36, None, true),
                sender: label(&["email-sender"]),
                star: gtk::Image::builder()
                    .icon_name("starred-symbolic")
                    .pixel_size(12)
                    .build(),
                pin: gtk::Image::builder()
                    .icon_name("view-pin-symbolic")
                    .pixel_size(12)
                    .css_classes(["email-pin"])
                    .build(),
                date: gtk::Label::builder()
                    .xalign(1.0)
                    .css_classes(["email-date", "dim-label"])
                    .build(),
                tag: gtk::Label::builder()
                    .ellipsize(pango::EllipsizeMode::End)
                    .max_width_chars(14)
                    .valign(gtk::Align::Center)
                    .css_classes(["email-tag"])
                    .visible(false)
                    .build(),
                subject: label(&["email-subject"]),
                preview: label(&["email-preview", "dim-label"]),
                account_picture: adw::Avatar::builder()
                    .size(18)
                    .halign(gtk::Align::End)
                    .valign(gtk::Align::End)
                    .css_classes(["account-chip"])
                    .visible(false)
                    .build(),
                account_dot: gtk::Box::builder()
                    .width_request(12)
                    .height_request(12)
                    .halign(gtk::Align::End)
                    .valign(gtk::Align::End)
                    .css_classes(["account-dot", "account-chip"])
                    .visible(false)
                    .build(),
                address: RefCell::new(String::new()),
                date_value: RefCell::new(String::new()),
                pinned: Cell::new(false),
                email_id: Cell::new(0),
                avatars: RefCell::new(None),
                watched: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for EmailRow {
        const NAME: &'static str = "RustleEmailRow";
        type Type = super::EmailRow;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for EmailRow {
        fn constructed(&self) {
            self.parent_constructed();
            let row = self.obj().clone();
            row.set_orientation(gtk::Orientation::Horizontal);
            row.set_spacing(12);
            // Padding rather than margins, so an unread row's tint runs
            // edge to edge (see .email-row in style.css).
            row.add_css_class("email-row");
            let face = gtk::Overlay::builder()
                .child(&self.avatar)
                .valign(gtk::Align::Center)
                .build();
            face.add_overlay(&self.account_dot);
            face.add_overlay(&self.account_picture);
            row.append(&face);

            let text = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(2)
                .hexpand(true)
                .build();
            row.append(&text);

            let top = gtk::Box::builder().spacing(6).build();
            self.sender.set_hexpand(true);
            top.append(&self.sender);
            top.append(&self.star);
            top.append(&self.pin);
            top.append(&self.date);
            text.append(&top);
            let subject_line = gtk::Box::builder().spacing(6).build();
            subject_line.append(&self.tag);
            self.subject.set_hexpand(true);
            subject_line.append(&self.subject);
            text.append(&subject_line);

            text.append(&self.preview);
        }
    }
    impl WidgetImpl for EmailRow {}
    impl BoxImpl for EmailRow {}
}

glib::wrapper! {
    pub struct EmailRow(ObjectSubclass<imp::EmailRow>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl EmailRow {
    pub fn new(avatars: AvatarLoader) -> Self {
        let row: Self = glib::Object::new();
        row.imp().avatars.replace(Some(avatars));
        row
    }

    /// Fill this row from a email. In an outgoing folder the sender of
    /// every message is the account itself, so the row names the recipient
    /// instead. `account` is given in the unified inbox, where the account a
    /// message belongs to is otherwise invisible: the sender's avatar then
    /// wears a chip in its corner, the account's picture or a dot in its
    /// colour.
    pub fn bind(&self, email: &Email, is_outgoing: bool, account: Option<&Account>) {
        let imp = self.imp();
        imp.email_id.set(email.id);
        let (name, address) = if is_outgoing && !email.recipient.is_empty() {
            (&email.recipient, &email.recipient_address)
        } else {
            (&email.sender, &email.sender_address)
        };
        // Whatever a message put in these, a NUL would abort the app when
        // it reached the label.
        let name = &*displayable(name);

        imp.avatar.set_text(Some(name));
        self.load_avatar(address);
        // A grouped conversation says how many messages it stands for.
        if email.thread_size > 1 {
            imp.sender
                .set_label(&format!("{name} ({})", email.thread_size));
        } else {
            imp.sender.set_label(name);
        }
        self.show_flags(email);
        imp.date.set_label(&i18n::time_label(&email.date));
        imp.date_value.replace(email.date.to_string());
        let subject = subject::for_list(&displayable(&email.subject));
        imp.tag
            .set_label(subject.tag.as_deref().unwrap_or_default());
        imp.tag.set_visible(subject.tag.is_some());
        imp.subject.set_label(&subject.text);
        imp.preview.set_label(&displayable(&email.preview));
        let picture = account.and_then(account_pictures::texture);
        imp.account_picture.set_custom_image(picture.as_ref());
        imp.account_picture.set_visible(picture.is_some());
        imp.account_dot
            .set_visible(account.is_some() && picture.is_none());
        if let Some(account) = account {
            imp.account_picture.set_text(Some(account.name()));
            for chip in [
                imp.account_picture.upcast_ref::<gtk::Widget>(),
                imp.account_dot.upcast_ref(),
            ] {
                chip.set_tooltip_text(Some(&account.email));
            }
            account_colors::tag(&imp.account_dot, Some(account.id));
        }
    }

    /// The parts of a row a flag change touches: the star, the pin and the
    /// unread highlight.
    fn show_flags(&self, email: &Email) {
        let imp = self.imp();
        imp.star.set_visible(email.is_starred);
        imp.pin.set_visible(email.is_pinned);
        imp.pinned.set(email.is_pinned);
        // The list's own row widget wraps this box; tag it too so the
        // highlight covers the full row, edge to edge.
        if email.is_unread {
            self.add_css_class("unread");
        } else {
            self.remove_css_class("unread");
        }
    }

    /// Follow `email` while bound to it: a flag it changes shows on this
    /// row at once, in place. Paired with `unwatch` when the row is unbound,
    /// since rows are recycled.
    pub fn watch(&self, email: &EmailObject) {
        self.unwatch();
        let row = self.downgrade();
        let handler = email.connect_changed(move |email| {
            if let Some(row) = row.upgrade() {
                email.with(|email| row.show_flags(email));
            }
        });
        self.imp().watched.replace(Some((email.clone(), handler)));
    }

    pub fn unwatch(&self) {
        if let Some((email, handler)) = self.imp().watched.take() {
            email.disconnect(handler);
        }
    }

    /// The email it was last filled from.
    pub fn email_id(&self) -> i64 {
        self.imp().email_id.get()
    }

    /// The section header this row belongs under, for the sticky label.
    pub fn day_label(&self) -> String {
        let imp = self.imp();
        i18n::section_label(imp.pinned.get(), &imp.date_value.borrow())
    }

    fn load_avatar(&self, address: &str) {
        // Rows are recycled, so clear the old face and ignore a fetch that
        // lands after this row was rebound to someone else.
        let imp = self.imp();
        imp.address.replace(address.to_string());
        avatar_loader::clear(&imp.avatar);
        let Some(avatars) = imp.avatars.borrow().clone() else {
            return;
        };
        let expected = address.to_string();
        let row = self.downgrade();
        avatars.load(address, move |face| {
            if let Some(row) = row.upgrade() {
                if *row.imp().address.borrow() == expected {
                    face.show_on(&row.imp().avatar);
                }
            }
        });
    }
}
