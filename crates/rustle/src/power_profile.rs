//! Whether the system power profile is power-saver, live.
//!
//! power-profiles-daemon publishes `ActiveProfile` on the system bus. Daemons
//! from 0.20 on own `org.freedesktop.UPower.PowerProfiles`; older ones only
//! `net.hadess.PowerProfiles`. No daemon, no system bus or a failed call all
//! read as "not saving power", so nothing changes where it isn't there.

use gtk::gio;
use gtk::gio::prelude::*;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// (bus name = interface, object path), newest first.
const DAEMONS: [(&str, &str); 2] = [
    (
        "org.freedesktop.UPower.PowerProfiles",
        "/org/freedesktop/UPower/PowerProfiles",
    ),
    ("net.hadess.PowerProfiles", "/net/hadess/PowerProfiles"),
];
const ACTIVE_PROFILE: &str = "ActiveProfile";

/// Whether `profile`, an `ActiveProfile` value, is the battery-saving one.
fn saves_power(profile: Option<&str>) -> bool {
    profile == Some("power-saver")
}

fn proxy_saves_power(proxy: &gio::DBusProxy) -> bool {
    let profile = proxy
        .cached_property(ACTIVE_PROFILE)
        .and_then(|value| value.get::<String>());
    saves_power(profile.as_deref())
}

/// Keeps the daemon's proxy, and with it the change handlers, alive.
pub struct PowerSaverWatch {
    _proxy: Rc<RefCell<Option<gio::DBusProxy>>>,
}

impl PowerSaverWatch {
    /// Report entering and leaving power-saver to `on_change`, on the main
    /// loop. The proxy is made asynchronously, so startup doesn't wait on the
    /// bus; until it answers the answer is "not saving power", and
    /// `on_change` only hears about changes from that.
    pub fn start(on_change: impl Fn(bool) + 'static) -> Self {
        let slot = Rc::new(RefCell::new(None));
        let weak = Rc::downgrade(&slot);
        glib::MainContext::default().spawn_local(async move {
            let Some(proxy) = connect().await else {
                return;
            };
            let Some(slot) = weak.upgrade() else {
                return;
            };
            let saving = Rc::new(Cell::new(false));
            let update = Rc::new(move |proxy: &gio::DBusProxy| {
                let now = proxy_saves_power(proxy);
                if saving.replace(now) != now {
                    on_change(now);
                }
            });
            proxy.connect_local(
                "g-properties-changed",
                false,
                glib::clone!(
                    #[strong]
                    update,
                    move |values| {
                        if let Some(Ok(proxy)) = values.first().map(|v| v.get::<gio::DBusProxy>()) {
                            update(&proxy);
                        }
                        None
                    }
                ),
            );
            // The daemon (re)starting or going away: the cache is reloaded
            // or emptied before this is notified.
            proxy.connect_notify_local(
                Some("g-name-owner"),
                glib::clone!(
                    #[strong]
                    update,
                    move |proxy, _| update(proxy)
                ),
            );
            update(&proxy);
            slot.replace(Some(proxy));
        });
        Self { _proxy: slot }
    }
}

/// The first daemon name that has an owner; failing that, a proxy on the
/// newest name, which picks the daemon up if it starts later.
async fn connect() -> Option<gio::DBusProxy> {
    let mut fallback = None;
    for (name, path) in DAEMONS {
        match gio::DBusProxy::for_bus_future(
            gio::BusType::System,
            gio::DBusProxyFlags::DO_NOT_AUTO_START,
            None,
            name,
            path,
            name,
        )
        .await
        {
            Ok(proxy) if proxy.name_owner().is_some() => return Some(proxy),
            Ok(proxy) => {
                fallback.get_or_insert(proxy);
            }
            Err(error) => {
                log::debug!("power profile not watched: {error}");
                break;
            }
        }
    }
    fallback
}

#[cfg(test)]
mod tests {
    use super::saves_power;

    #[test]
    fn only_power_saver_saves_power() {
        assert!(saves_power(Some("power-saver")));
        assert!(!saves_power(Some("balanced")));
        assert!(!saves_power(Some("performance")));
        assert!(!saves_power(None));
    }
}
