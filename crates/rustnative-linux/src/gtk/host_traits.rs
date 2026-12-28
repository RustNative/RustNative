//! Host traits, read from the desktop and fed into the environment
//! (`rustnative_core::environment`), so no component queries the host.
//!
//! | Key | Source (portal first, then GTK's own settings) |
//! |---|---|
//! | `COLOR_SCHEME` | Settings portal `color-scheme`; `gtk-application-prefer-dark-theme`, a `-dark` theme |
//! | `TEXT_SCALE` | portal `text-scaling-factor`; `gtk-xft-dpi` / 96 |
//! | `CONTRAST` | portal `contrast`; a high-contrast theme name |
//! | `REDUCED_MOTION` | portal `reduced-motion`; `gtk-enable-animations` |
//! | `LOCALE`, `LAYOUT_DIRECTION` | `LC_ALL`/`LC_MESSAGES`/`LANG`, and the language's direction |
//! | host colours | portal `accent-color` |
//! | `SAFE_AREA`, `POSTURE` | none: a desktop window has neither, so the defaults stand |
//! | `WINDOW_MODE` | not read: GDK says that a window is tiled, not its share of the display |
//!
//! Read at startup and again whenever the portal reports a change or a GTK
//! setting changes. Setting an unchanged value invalidates nothing, so
//! re-reading everything on any change is cheap and cannot drift.
//!
//! GTK 4.14 does not follow the portal's colour scheme or contrast by
//! itself (libadwaita does that for its applications); this module does it
//! for GTK's own widgets, so an unstyled button is the desktop's button in
//! the desktop's scheme. It writes the same settings it reads when the portal
//! has no answer, so [`Followed`] keeps what they said before: GNOME's
//! `color-scheme` 0 ("no preference") after 1 would otherwise be answered by
//! the dark this module wrote.

use gtk::glib;
use rustnative_core::{
    Application, ColorScheme, Contrast, HostPalette, Idioms, Locale, MotionPreference, Scalar, keys,
};

use crate::desktop::settings::SettingsPortal;

/// Everything this module reads, in one value — what a test compares.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct HostTraits {
    pub(crate) scheme: ColorScheme,
    pub(crate) text_scale: Scalar,
    pub(crate) contrast: Contrast,
    pub(crate) motion: MotionPreference,
    pub(crate) locale: Locale,
    pub(crate) palette: HostPalette,
}

/// A setting this module wrote: what GTK said before, and what it says now.
#[derive(Debug)]
struct Written<T> {
    own: T,
    written: T,
}

/// What the toolkit says of itself where the setting reads `current`: what it
/// said before this module wrote it. One that somebody changed since is the
/// toolkit's own again.
fn own<T: Clone + PartialEq>(written: Option<&Written<T>>, current: T) -> T {
    match written {
        Some(ours) if ours.written == current => ours.own.clone(),
        _ => current,
    }
}

/// Has a setting that reads `current` read `wanted`, which `set` writes, and
/// keeps in `slot` what the toolkit's own value is while that is another.
fn write<T: Clone + PartialEq>(
    slot: &mut Option<Written<T>>,
    current: &T,
    wanted: T,
    set: impl FnOnce(&T),
) {
    let own = own(slot.as_ref(), current.clone());
    if *current != wanted {
        set(&wanted);
    }
    *slot = (own != wanted).then_some(Written { own, written: wanted });
}

/// GTK's settings as this module has written them, so that the toolkit's own
/// answer is still known, and given back with the run ([`Self::undo`]).
#[derive(Debug, Default)]
pub(crate) struct Followed {
    dark: Option<Written<bool>>,
    theme: Option<Written<Option<glib::GString>>>,
    animations: Option<Written<bool>>,
}

/// Whether `theme` (a theme's name) is one of high contrast.
fn is_high_contrast(theme: &str) -> bool {
    let theme = theme.to_lowercase();
    theme.contains("highcontrast") || theme.contains("-hc")
}

impl Followed {
    fn dark(&self, settings: &gtk::Settings) -> bool {
        own(self.dark.as_ref(), settings.is_gtk_application_prefer_dark_theme())
    }

    fn theme(&self, settings: &gtk::Settings) -> Option<glib::GString> {
        own(self.theme.as_ref(), settings.gtk_theme_name())
    }

    fn animations(&self, settings: &gtk::Settings) -> bool {
        own(self.animations.as_ref(), settings.is_gtk_enable_animations())
    }

    /// Makes GTK's own widgets follow the traits the portal stated: its dark
    /// variant for a dark scheme, its high-contrast theme for high contrast,
    /// and the desktop's own theme again without.
    pub(crate) fn follow(&mut self, traits: &HostTraits) {
        let Some(settings) = gtk::Settings::default() else { return };
        let dark = traits.scheme == ColorScheme::Dark;
        let theme = self.theme(&settings);
        let named = theme.as_ref().is_some_and(|theme| is_high_contrast(theme));
        let theme = if traits.contrast == Contrast::High && !named {
            // GTK 4's built-in high-contrast theme.
            Some(if dark { "Default-hc-dark" } else { "Default-hc" }.into())
        } else {
            theme
        };
        self.set(&settings, dark, theme, traits.motion == MotionPreference::Full);
    }

    /// Has the settings say what they would without this module.
    pub(crate) fn undo(&mut self) {
        let Some(settings) = gtk::Settings::default() else { return };
        let (dark, theme) = (self.dark(&settings), self.theme(&settings));
        let animations = self.animations(&settings);
        self.set(&settings, dark, theme, animations);
    }

    fn set(
        &mut self,
        settings: &gtk::Settings,
        dark: bool,
        theme: Option<glib::GString>,
        animations: bool,
    ) {
        let now = settings.is_gtk_application_prefer_dark_theme();
        write(&mut self.dark, &now, dark, |dark| {
            settings.set_gtk_application_prefer_dark_theme(*dark);
        });
        write(&mut self.theme, &settings.gtk_theme_name(), theme, |theme| {
            settings.set_gtk_theme_name(theme.as_deref());
        });
        write(
            &mut self.animations,
            &settings.is_gtk_enable_animations(),
            animations,
            |animations| {
                settings.set_gtk_enable_animations(*animations);
            },
        );
    }
}

/// Reads the host's current traits: the portal's, and where it has none the
/// toolkit's own, which `followed` knows where this module wrote over them.
pub(crate) fn read(portal: &SettingsPortal, followed: &Followed) -> HostTraits {
    let from_portal = portal.traits();
    let settings = gtk::Settings::default();
    let theme = settings
        .as_ref()
        .and_then(|settings| followed.theme(settings))
        .unwrap_or_default()
        .to_lowercase();
    let gtk_dark = settings.as_ref().is_some_and(|settings| followed.dark(settings))
        || theme.ends_with("-dark")
        || theme.ends_with(":dark");
    let gtk_high_contrast = is_high_contrast(&theme);
    let gtk_animations = settings.as_ref().is_none_or(|settings| followed.animations(settings));
    // `gtk-xft-dpi` is 1024 × the DPI; 96 is a text scale of one.
    let gtk_scale =
        settings.as_ref().map(gtk::Settings::gtk_xft_dpi).filter(|dpi| *dpi > 0).map(|dpi| {
            #[allow(
                clippy::cast_precision_loss,
                reason = "a DPI × 1024, far inside f32's exact range"
            )]
            let scale = dpi as f32 / (96.0 * 1024.0);
            scale
        });
    let mut palette = HostPalette::default();
    if let Some(accent) = from_portal.accent {
        palette.accent = accent;
        palette.on_accent = readable_on(accent);
    }
    HostTraits {
        scheme: from_portal.scheme.unwrap_or(if gtk_dark {
            ColorScheme::Dark
        } else {
            ColorScheme::Light
        }),
        text_scale: Scalar::new(
            from_portal.text_scale.or(gtk_scale).unwrap_or(1.0).clamp(0.5, 3.0),
        ),
        contrast: from_portal.contrast.unwrap_or(if gtk_high_contrast {
            Contrast::High
        } else {
            Contrast::Standard
        }),
        motion: from_portal.motion.unwrap_or(if gtk_animations {
            MotionPreference::Full
        } else {
            MotionPreference::Reduced
        }),
        locale: crate::desktop::locale::current(),
        palette,
    }
}

/// White or black, whichever reads on `color`.
fn readable_on(color: rustnative_core::Color) -> rustnative_core::Color {
    let luminance =
        u32::from(color.red) * 299 + u32::from(color.green) * 587 + u32::from(color.blue) * 114;
    if luminance > 150_000 {
        rustnative_core::Color::rgb(0, 0, 0)
    } else {
        rustnative_core::Color::rgb(255, 255, 255)
    }
}

/// Feeds the host's traits into `application`'s environment.
pub(crate) fn apply(application: &mut Application, traits: &HostTraits) {
    application.set_environment(&keys::IDIOMS, Idioms::gnome());
    application.set_environment(&keys::COLOR_SCHEME, traits.scheme);
    application.set_environment(&keys::TEXT_SCALE, traits.text_scale);
    application.set_environment(&keys::CONTRAST, traits.contrast);
    application.set_motion_preference(traits.motion);
    if application.environment_for(rustnative_core::WindowId::PRIMARY, &keys::LOCALE)
        != traits.locale
    {
        application.set_locale(traits.locale.clone());
    }
    application.set_host_palette(traits.palette);
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Blank;

    impl rustnative_core::Component for Blank {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> rustnative_core::Node {
            rustnative_core::Node::label("blank", "")
        }
        fn update(&mut self, _: rustnative_core::Event) {}
    }

    // Task 3.6
    #[test]
    fn every_trait_read_reaches_its_key() {
        let window = rustnative_core::Window::new("t", rustnative_core::Size::new(100, 100));
        let mut application = Application::new(Blank, window);
        let traits = HostTraits {
            scheme: ColorScheme::Dark,
            text_scale: Scalar::new(1.5),
            contrast: Contrast::High,
            motion: MotionPreference::Reduced,
            locale: Locale::new("ar-EG"),
            palette: HostPalette::default(),
        };
        apply(&mut application, &traits);
        let of = rustnative_core::WindowId::PRIMARY;
        assert_eq!(application.environment_for(of, &keys::IDIOMS), Idioms::gnome());
        assert_eq!(application.environment_for(of, &keys::COLOR_SCHEME), traits.scheme);
        assert_eq!(application.environment_for(of, &keys::TEXT_SCALE), traits.text_scale);
        assert_eq!(application.environment_for(of, &keys::CONTRAST), traits.contrast);
        assert_eq!(application.environment_for(of, &keys::REDUCED_MOTION), traits.motion);
        assert_eq!(application.environment_for(of, &keys::LOCALE), traits.locale);
        assert_eq!(
            application.environment_for(of, &keys::LAYOUT_DIRECTION),
            rustnative_core::LayoutDirection::Rtl
        );
    }

    #[test]
    fn text_on_an_accent_is_whichever_reads() {
        assert_eq!(
            readable_on(rustnative_core::Color::rgb(255, 255, 0)),
            rustnative_core::Color::rgb(0, 0, 0)
        );
        assert_eq!(
            readable_on(rustnative_core::Color::rgb(20, 40, 120)),
            rustnative_core::Color::rgb(255, 255, 255)
        );
    }
}
