//! The desktop's appearance settings through the Settings portal
//! (`org.freedesktop.portal.Settings`), the one interface every current
//! desktop answers them through — GNOME, KDE, and the others each implement
//! the portal over their own configuration.
//!
//! | Trait | Portal key |
//! |---|---|
//! | colour scheme | `org.freedesktop.appearance` `color-scheme` (1 dark, 2 light) |
//! | contrast | `org.freedesktop.appearance` `contrast` (1 high) |
//! | reduced motion | `org.freedesktop.appearance` `reduced-motion` (1 reduced) |
//! | accent colour | `org.freedesktop.appearance` `accent-color` (r, g, b in 0–1) |
//! | text scale | `org.gnome.desktop.interface` `text-scaling-factor` |
//!
//! Each answer is optional: a desktop without a portal, or a portal
//! without a key, answers nothing, and the toolkit's own settings fill in
//! (`gtk::host_traits`).

use std::rc::Rc;
use std::time::{Duration, Instant};

use gio::prelude::*;
use rustnative_core::{Color, ColorScheme, Contrast, MotionPreference};

use super::held::refused;

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const INTERFACE: &str = "org.freedesktop.portal.Settings";
const APPEARANCE: &str = "org.freedesktop.appearance";
/// How long one key may take.
const KEY_LIMIT: Duration = Duration::from_millis(500);
/// How long all of [`SettingsPortal::traits`] may take: they are read before
/// the first window, so that it opens in the person's own scheme, and a
/// portal that is slow or hangs must not hold it back (review A17). What it
/// would have said is read again once it is on the bus.
const TRAITS_LIMIT: Duration = Duration::from_secs(1);
const GNOME_INTERFACE: &str = "org.gnome.desktop.interface";
/// What [`traits_of`] is made from, in its order.
const KEYS: [(&str, &str); 5] = [
    (APPEARANCE, "color-scheme"),
    (APPEARANCE, "contrast"),
    (APPEARANCE, "reduced-motion"),
    (APPEARANCE, "accent-color"),
    (GNOME_INTERFACE, "text-scaling-factor"),
];

/// What the portal said, each trait optional.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PortalTraits {
    /// The colour scheme, when the desktop states a preference.
    pub scheme: Option<ColorScheme>,
    /// The contrast setting.
    pub contrast: Option<Contrast>,
    /// The reduced-motion setting.
    pub motion: Option<MotionPreference>,
    /// The accent colour.
    pub accent: Option<Color>,
    /// The text-scaling factor.
    pub text_scale: Option<f32>,
}

/// A connection to the Settings portal.
#[derive(Debug)]
pub struct SettingsPortal {
    proxy: Option<gio::DBusProxy>,
}

impl SettingsPortal {
    /// Connects to the portal on the session bus. A session with no bus,
    /// or no portal, gives a portal that answers nothing.
    #[must_use]
    pub fn connect() -> Self {
        let proxy = gio::DBusProxy::for_bus_sync(
            gio::BusType::Session,
            // The first read starts it, within its limit; making the proxy
            // would wait for the start without one.
            gio::DBusProxyFlags::DO_NOT_LOAD_PROPERTIES
                | gio::DBusProxyFlags::DO_NOT_AUTO_START_AT_CONSTRUCTION,
            None,
            PORTAL,
            PATH,
            INTERFACE,
            gio::Cancellable::NONE,
        )
        .ok();
        Self { proxy }
    }

    /// Reads `namespace`/`key`, trying the portal's `ReadOne` (version 2)
    /// and then `Read` (version 1, which wraps the value once more).
    #[must_use]
    pub fn read(&self, namespace: &str, key: &str) -> Option<glib::Variant> {
        self.read_by(namespace, key, Instant::now() + KEY_LIMIT)
    }

    fn read_by(&self, namespace: &str, key: &str, until: Instant) -> Option<glib::Variant> {
        let proxy = self.proxy.as_ref()?;
        let arguments = (namespace, key).to_variant();
        let call = |method: &str| {
            Some(proxy.call_sync(
                method,
                Some(&arguments),
                gio::DBusCallFlags::NONE,
                time_left(until)?,
                gio::Cancellable::NONE,
            ))
        };
        match call("ReadOne")? {
            Ok(reply) => read_one(&reply),
            // Version 1 has no such method; one that said nothing is not
            // asked twice.
            Err(error) if refused(&error) => read(&call("Read")?.ok()?),
            Err(_) => None,
        }
    }

    /// Everything this module reads, before the first window.
    #[must_use]
    pub fn traits(&self) -> PortalTraits {
        let until = Instant::now() + TRAITS_LIMIT;
        traits_of(&KEYS.map(|(namespace, key)| self.read_by(namespace, key, until)))
    }

    /// [`Self::traits`], for the thread that shows the windows once there
    /// are some: it waits for no answer, and `answered` gets them.
    pub(crate) fn traits_later(&self, answered: impl FnOnce(PortalTraits) + 'static) {
        let Some(proxy) = self.proxy.clone() else { return };
        glib::MainContext::ref_thread_default().spawn_local(async move {
            let until = Instant::now() + TRAITS_LIMIT;
            let mut answers = [const { None }; KEYS.len()];
            for (answer, (namespace, key)) in answers.iter_mut().zip(KEYS) {
                *answer = read_later(&proxy, namespace, key, until).await;
            }
            answered(traits_of(&answers));
        });
    }

    /// Calls `changed` whenever the portal reports a setting this module
    /// reads changed, and when a portal comes to the bus.
    pub fn connect_changed(&self, changed: impl Fn() + 'static) {
        let Some(proxy) = &self.proxy else { return };
        let changed = Rc::new(changed);
        let arrived = Rc::clone(&changed);
        proxy.connect_notify_local(
            Some("g-name-owner"),
            crate::gtk::callbacks::callback!(
                "settings portal owner",
                None,
                || (),
                move |proxy, _| {
                    if proxy.g_name_owner().is_some() {
                        arrived();
                    }
                }
            ),
        );
        proxy.connect_local(
            "g-signal",
            false,
            crate::gtk::callbacks::callback!("settings g-signal", None, || None, move |values| {
                let signal = values.get(2).and_then(|value| value.get::<String>().ok());
                if signal.as_deref() == Some("SettingChanged") {
                    changed();
                }
                None
            }),
        );
    }

    /// Whether a portal answered at all.
    #[must_use]
    pub fn is_available(&self) -> bool {
        self.read(APPEARANCE, "color-scheme").is_some()
    }
}

/// How long a call may take that is to be over by `until`, in milliseconds;
/// `None` when there is no time left.
fn time_left(until: Instant) -> Option<i32> {
    let left = until.saturating_duration_since(Instant::now()).min(KEY_LIMIT);
    i32::try_from(left.as_millis()).ok().filter(|left| *left > 0)
}

/// The value in an answer of `ReadOne`.
fn read_one(reply: &glib::Variant) -> Option<glib::Variant> {
    reply.child_value(0).as_variant()
}

/// The value in an answer of `Read`: a `v`, whose value some portals wrap in a
/// second `v`.
fn read(reply: &glib::Variant) -> Option<glib::Variant> {
    let outer = read_one(reply)?;
    Some(outer.as_variant().unwrap_or(outer))
}

/// [`SettingsPortal::read_by`], which waits for nothing.
async fn read_later(
    proxy: &gio::DBusProxy,
    namespace: &str,
    key: &str,
    until: Instant,
) -> Option<glib::Variant> {
    let arguments = (namespace, key).to_variant();
    let call = |method: &'static str| {
        let left = time_left(until)?;
        Some(proxy.call_future(method, Some(&arguments), gio::DBusCallFlags::NONE, left))
    };
    match call("ReadOne")?.await {
        Ok(reply) => read_one(&reply),
        Err(error) if refused(&error) => read(&call("Read")?.await.ok()?),
        Err(_) => None,
    }
}

/// What the portal's answers for [`KEYS`] say.
fn traits_of(answers: &[Option<glib::Variant>; KEYS.len()]) -> PortalTraits {
    let [scheme_said, contrast, motion, accent_said, scale] = answers;
    let number =
        |answer: &Option<glib::Variant>| answer.as_ref().and_then(glib::Variant::get::<u32>);
    PortalTraits {
        scheme: number(scheme_said).and_then(scheme),
        contrast: number(contrast)
            .map(|value| if value == 1 { Contrast::High } else { Contrast::Standard }),
        motion: number(motion).map(|value| {
            if value == 1 { MotionPreference::Reduced } else { MotionPreference::Full }
        }),
        accent: accent_said.as_ref().and_then(accent),
        text_scale: scale.as_ref().and_then(glib::Variant::get::<f64>).and_then(text_scale),
    }
}

const fn scheme(value: u32) -> Option<ColorScheme> {
    match value {
        1 => Some(ColorScheme::Dark),
        2 => Some(ColorScheme::Light),
        // 0: no preference, which leaves the toolkit's own answer.
        _ => None,
    }
}

fn accent(value: &glib::Variant) -> Option<Color> {
    let (red, green, blue) = value.get::<(f64, f64, f64)>()?;
    // Out of range means "no accent" in the portal's documentation.
    let channel = |value: f64| {
        (0.0..=1.0).contains(&value).then(|| {
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a channel in 0–1, scaled to 0–255 and rounded"
            )]
            let byte = (value * 255.0).round() as u8;
            byte
        })
    };
    Some(Color::rgb(channel(red)?, channel(green)?, channel(blue)?))
}

fn text_scale(value: f64) -> Option<f32> {
    #[allow(clippy::cast_possible_truncation, reason = "a text scale, 0.5 to 3")]
    let scale = value as f32;
    (scale.is_finite() && scale > 0.0).then_some(scale.clamp(0.5, 3.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Review A17
    #[test]
    fn a_portal_that_hangs_holds_the_first_window_for_a_second_at_most() {
        use crate::desktop::fake_bus::{FakeService, Object, hold};
        crate::gtk::testing::on_gtk(|| {
            let xml = r#"<node><interface name="org.freedesktop.portal.Settings">
                <method name="ReadOne"><arg type="s" direction="in"/><arg type="s" direction="in"/>
                  <arg type="v" direction="out"/></method>
                <method name="Read"><arg type="s" direction="in"/><arg type="s" direction="in"/>
                  <arg type="v" direction="out"/></method>
                </interface></node>"#;
            let portal = FakeService::start(
                PORTAL,
                vec![Object {
                    path: PATH.into(),
                    xml: xml.into(),
                    handler: std::sync::Arc::new(|_, _| {
                        hold();
                        Err("too late".to_owned())
                    }),
                }],
            );
            let started = Instant::now();
            assert_eq!(SettingsPortal::connect().traits(), PortalTraits::default());
            let took = started.elapsed();
            assert!(took < TRAITS_LIMIT * 2, "{took:?}");
            assert!(!portal.calls_to("ReadOne").is_empty(), "it was asked");
        });
    }

    #[test]
    fn portal_values_map_to_the_portable_traits() {
        assert_eq!(scheme(1), Some(ColorScheme::Dark));
        assert_eq!(scheme(2), Some(ColorScheme::Light));
        assert_eq!(scheme(0), None);
        assert_eq!(
            accent(&(1.0_f64, 0.5_f64, 0.0_f64).to_variant()),
            Some(Color::rgb(255, 128, 0))
        );
        assert_eq!(accent(&(2.0_f64, 0.0_f64, 0.0_f64).to_variant()), None);
        assert_eq!(text_scale(1.25), Some(1.25));
        assert_eq!(text_scale(-1.0), None);
    }
}
