//! Address to texture, fetched in the background and cached in memory. A
//! cached None means nobody had a picture, so a sender without one costs a
//! single request per session. Accounts served by a local graphmail-bridge
//! contribute its photo endpoint, asked before the public lookups.

use crate::settings;
use crate::workers;
use adw::prelude::*;
use gtk::gdk;
use gtk::gdk_pixbuf::Pixbuf;
use gtk::gio;
use gtk::glib;
use rustle_core::avatars::{self, Bridge, Plate};
use rustle_core::models::{Account, Security};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Cursor;
use std::rc::Rc;

/// ponytail: clears wholesale rather than evicting; an LRU if churn shows up.
const MAX_CACHED: usize = 500;

type Callback = Box<dyn Fn(&Face)>;

/// A sender's picture and what it needs drawn behind it.
#[derive(Clone)]
pub struct Face {
    pub texture: gdk::Texture,
    pub plate: Plate,
}

impl Face {
    /// Put this picture on `avatar`, on a plate if it is a clear logo.
    pub fn show_on(&self, avatar: &adw::Avatar) {
        avatar.set_custom_image(Some(&self.texture));
        set_plate(avatar, self.plate);
    }
}

/// Back to initials: the picture and its plate go. Rows are recycled, so a
/// row bound to someone else must not keep the last sender's face.
pub fn clear(avatar: &adw::Avatar) {
    avatar.set_custom_image(None::<&gdk::Paintable>);
    set_plate(avatar, Plate::None);
}

fn set_plate(avatar: &adw::Avatar, plate: Plate) {
    for (class, on) in [
        ("plate-light", plate == Plate::Light),
        ("plate-dark", plate == Plate::Dark),
    ] {
        if on {
            avatar.add_css_class(class);
        } else {
            avatar.remove_css_class(class);
        }
    }
}

#[derive(Default)]
struct State {
    cache: HashMap<String, Option<Face>>,
    waiting: HashMap<String, Vec<Callback>>,
    /// Accounts whose IMAP server is a local bridge; see [`AvatarLoader::set_accounts`].
    bridge_accounts: Vec<Account>,
}

#[derive(Clone)]
pub struct AvatarLoader {
    settings: gio::Settings,
    state: Rc<RefCell<State>>,
}

impl AvatarLoader {
    pub fn new(settings: gio::Settings) -> Self {
        AvatarLoader {
            settings,
            state: Rc::default(),
        }
    }

    /// Tell the loader which accounts exist, so those that talk to a local
    /// graphmail-bridge can have it asked for pictures. Called whenever the
    /// account list is (re)loaded; pictures already resolved stay as they are.
    pub fn set_accounts(&self, accounts: &[Account]) {
        let bridge_accounts: Vec<Account> = accounts
            .iter()
            .filter(|account| {
                !account.is_online_account()
                    && account.imap_security == Security::None
                    && avatars::bridge_url(&account.imap_host, 1).is_some()
            })
            .cloned()
            .collect();
        self.state.borrow_mut().bridge_accounts = bridge_accounts;
    }

    pub fn load(&self, address: &str, on_ready: impl Fn(&Face) + 'static) {
        let address = address.trim().to_lowercase();
        if address.is_empty() || !self.settings.boolean(settings::LOAD_SENDER_AVATARS) {
            return;
        }
        let mut state = self.state.borrow_mut();
        if let Some(cached) = state.cache.get(&address) {
            if let Some(face) = cached {
                on_ready(face);
            }
            return;
        }
        if let Some(callbacks) = state.waiting.get_mut(&address) {
            callbacks.push(Box::new(on_ready));
            return;
        }
        state
            .waiting
            .insert(address.clone(), vec![Box::new(on_ready)]);
        let bridge_accounts = state.bridge_accounts.clone();
        drop(state);

        let photo_port = self
            .settings
            .int(settings::BRIDGE_PHOTO_PORT)
            .clamp(1, 65535) as u16;
        let cache_dir = glib::user_cache_dir().join("rustle");
        let loader = self.clone();
        let key = address.clone();
        workers::run(
            move || {
                // Credentials come from the keyring, which blocks on D-Bus,
                // so they are resolved here on the worker rather than up front.
                let bridges: Vec<Bridge> = bridge_accounts
                    .iter()
                    .filter_map(|account| {
                        let url = avatars::bridge_url(&account.imap_host, photo_port)?;
                        let credential = rustle_core::secrets::credential_for(account)?;
                        Some(Bridge {
                            url,
                            user: credential.user,
                            password: credential.secret,
                        })
                    })
                    .collect();
                let bytes = avatars::fetch(&address, &bridges, &cache_dir, &decode_width)?;
                let plate = plate_of(&bytes);
                Some((bytes, plate))
            },
            move |found| loader.deliver(&key, found),
        );
    }

    fn deliver(&self, address: &str, found: Option<(Vec<u8>, Plate)>) {
        let face = found.and_then(|(data, plate)| {
            let texture = gdk::Texture::from_bytes(&glib::Bytes::from_owned(data)).ok()?;
            Some(Face { texture, plate })
        });
        let mut state = self.state.borrow_mut();
        if state.cache.len() >= MAX_CACHED {
            state.cache.clear();
        }
        state.cache.insert(address.to_string(), face.clone());
        let callbacks = state.waiting.remove(address).unwrap_or_default();
        drop(state);
        if let Some(face) = face {
            for callback in callbacks {
                callback(&face);
            }
        }
    }
}

/// Decode on the worker thread just far enough to know it is an image and
/// how wide; the texture itself is made on the main thread.
fn decode_width(data: &[u8]) -> Option<u32> {
    Pixbuf::from_read(Cursor::new(data.to_vec()))
        .ok()
        .map(|pixbuf| pixbuf.width().max(0) as u32)
}

/// What the picture needs behind it, judged on a small copy: a favicon can be
/// large, and the answer doesn't need every pixel.
fn plate_of(data: &[u8]) -> Plate {
    let Ok(pixbuf) = Pixbuf::from_read(Cursor::new(data.to_vec())) else {
        return Plate::None;
    };
    if !pixbuf.has_alpha() {
        return Plate::None;
    }
    let pixbuf = if pixbuf.width() > 64 || pixbuf.height() > 64 {
        match pixbuf.scale_simple(64, 64, gtk::gdk_pixbuf::InterpType::Bilinear) {
            Some(small) => small,
            None => return Plate::None,
        }
    } else {
        pixbuf
    };
    let (width, height) = (
        pixbuf.width().max(0) as usize,
        pixbuf.height().max(0) as usize,
    );
    let stride = pixbuf.rowstride().max(0) as usize;
    let channels = pixbuf.n_channels().max(0) as usize;
    if channels != 4 {
        return Plate::None;
    }
    let bytes = pixbuf.read_pixel_bytes();
    let mut pixels = Vec::with_capacity(width * height);
    for y in 0..height {
        for x in 0..width {
            let at = y * stride + x * channels;
            let Some(p) = bytes.get(at..at + 4) else {
                return Plate::None;
            };
            pixels.push([p[0], p[1], p[2], p[3]]);
        }
    }
    avatars::plate_for(width, &pixels)
}
