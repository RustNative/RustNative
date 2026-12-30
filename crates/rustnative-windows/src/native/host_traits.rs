//! Host traits, read from Windows and fed into the environment
//! (`rustnative_core::environment`), so no component queries the host.
//!
//! | Key | Windows source |
//! |---|---|
//! | `COLOR_SCHEME` | `HKCU\…\Themes\Personalize\AppsUseLightTheme` |
//! | `TEXT_SCALE` | `HKCU\Software\Microsoft\Accessibility\TextScaleFactor` (percent) |
//! | `CONTRAST` | `SPI_GETHIGHCONTRAST` |
//! | `REDUCED_MOTION` | `SPI_GETCLIENTAREAANIMATION`; each window's timeline takes it from `native::animation` |
//! | `LOCALE`, `LAYOUT_DIRECTION` | `GetUserDefaultLocaleName`, and its script's direction |
//! | `WINDOW_MODE` | the window's width against its monitor's work area, when snapped |
//! | `SAFE_AREA`, `POSTURE` | none: a desktop window has neither, so the defaults stand |
//! | host colors (`Application::set_host_palette`) | `DwmGetColorizationColor`, `GetSysColor` |
//!
//! Read once when the application starts and again on every
//! `WM_SETTINGCHANGE`; the window's mode on every `WM_SIZE` too, which is how
//! Windows tells of a snap. Setting an unchanged value invalidates nothing, so
//! re-reading everything on any change is cheap and cannot drift.

use rustnative_core::{
    Application, Color, ColorScheme, Contrast, HostPalette, Idioms, Locale, MotionPreference,
    Scalar, WindowId, WindowMode, keys,
};
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
use windows_sys::Win32::Graphics::Dwm::DwmGetColorizationColor;
use windows_sys::Win32::Graphics::Gdi::{
    COLOR_BTNSHADOW, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW,
    COLOR_WINDOWTEXT, GetSysColor,
};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, IsZoomed, SPI_GETCLIENTAREAANIMATION, SPI_GETHIGHCONTRAST, SystemParametersInfoW,
};

use super::context::ancestor;
use super::runtime::Runtime;
use super::util::{is_minimized, wide, window_rect};

/// Everything this module reads, in one value — what a test compares.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct HostTraits {
    pub(crate) scheme: ColorScheme,
    pub(crate) text_scale: Scalar,
    pub(crate) contrast: Contrast,
    pub(crate) motion: MotionPreference,
    pub(crate) locale: Locale,
    /// The colors host-following tokens take (`docs/tokens.md`).
    pub(crate) palette: HostPalette,
}

fn system_color(index: i32) -> Color {
    // SAFETY: a documented system-color index; no pointers.
    let value = unsafe { GetSysColor(index) };
    let [red, green, blue, _] = value.to_le_bytes();
    Color::rgb(red, green, blue)
}

/// The person's colors: the accent they chose (`DwmGetColorizationColor`)
/// and the system colors of windows, text, and selection.
pub(crate) fn palette() -> HostPalette {
    let mut colorization = 0_u32;
    let mut opaque = 0;
    // SAFETY: both out-parameters are valid for the call.
    let ok = unsafe { DwmGetColorizationColor(&raw mut colorization, &raw mut opaque) } >= 0;
    let fallback = HostPalette::default();
    let accent = if ok {
        let [blue, green, red, _] = colorization.to_le_bytes();
        Color::rgb(red, green, blue)
    } else {
        fallback.accent
    };
    // White or black text on the accent, whichever reads.
    let luminance =
        u32::from(accent.red) * 299 + u32::from(accent.green) * 587 + u32::from(accent.blue) * 114;
    let on_accent =
        if luminance > 150_000 { Color::rgb(0, 0, 0) } else { Color::rgb(255, 255, 255) };
    HostPalette {
        accent,
        on_accent,
        surface: system_color(COLOR_WINDOW),
        on_surface: system_color(COLOR_WINDOWTEXT),
        highlight: system_color(COLOR_HIGHLIGHT),
        on_highlight: system_color(COLOR_HIGHLIGHTTEXT),
        border: system_color(COLOR_BTNSHADOW),
        muted: system_color(COLOR_GRAYTEXT),
    }
}

/// What Windows answers, before any of it is read as a trait. `None`: it
/// gave no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Answers {
    /// `AppsUseLightTheme`.
    light_theme: Option<u32>,
    /// `TextScaleFactor`, in percent.
    text_scale: Option<u32>,
    high_contrast: bool,
    /// "Animate controls and elements inside windows".
    animations: Option<bool>,
    locale: Option<String>,
}

/// Asks Windows. A test states the answers of its thread instead: these are
/// settings of the person's, which it must not change.
fn ask() -> Answers {
    #[cfg(test)]
    if let Some(stated) = tests::STATED.with_borrow(Clone::clone) {
        return stated;
    }
    Answers {
        light_theme: read_dword(
            r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            "AppsUseLightTheme",
        ),
        text_scale: read_dword(r"Software\Microsoft\Accessibility", "TextScaleFactor"),
        high_contrast: high_contrast(),
        animations: animations(),
        locale: user_locale(),
    }
}

/// Whether the person wants less motion, alone: each window asks for it on
/// every change of a setting.
pub(crate) fn motion() -> MotionPreference {
    #[cfg(test)]
    if let Some(stated) = tests::STATED.with_borrow(Clone::clone) {
        return motion_of(stated.animations);
    }
    motion_of(animations())
}

/// No answer is not a reason to take motion away.
fn motion_of(animations: Option<bool>) -> MotionPreference {
    if animations == Some(false) { MotionPreference::Reduced } else { MotionPreference::Full }
}

/// Reads the host's current traits.
pub(crate) fn read() -> HostTraits {
    let answers = ask();
    HostTraits {
        scheme: if answers.light_theme == Some(0) { ColorScheme::Dark } else { ColorScheme::Light },
        text_scale: answers.text_scale.map_or(Scalar::ONE, |percent| {
            #[allow(clippy::cast_precision_loss, reason = "a percentage, 100 to 225")]
            let scale = percent.clamp(100, 225) as f32 / 100.0;
            Scalar::new(scale)
        }),
        contrast: if answers.high_contrast { Contrast::High } else { Contrast::Standard },
        motion: motion_of(answers.animations),
        locale: answers.locale.map_or_else(Locale::default, Locale::new),
        palette: palette(),
    }
}

/// Feeds the host's traits into `application`'s environment.
pub(crate) fn apply(application: &mut Application, traits: &HostTraits) {
    application.set_environment(&keys::IDIOMS, Idioms::windows());
    application.set_environment(&keys::COLOR_SCHEME, traits.scheme);
    application.set_environment(&keys::TEXT_SCALE, traits.text_scale);
    application.set_environment(&keys::CONTRAST, traits.contrast);
    application.set_motion_preference(traits.motion);
    // A locale change also changes the direction; an unchanged one changes
    // neither, so this is safe to repeat on every settings change.
    if application.environment_for(WindowId::PRIMARY, &keys::LOCALE) != traits.locale {
        application.set_locale(traits.locale.clone());
    }
    application.set_host_palette(traits.palette);
}

/// Reads the window's mode and feeds it into that window's environment. A tree
/// in a host's window shares the monitor as that window does. A minimized one
/// keeps the mode it comes back to.
pub(crate) fn sync_window_mode(runtime: &mut Runtime) {
    let top = ancestor(runtime.window, GA_ROOT);
    if is_minimized(top) {
        return;
    }
    let mode = window_mode(top);
    let window = runtime.window_id;
    runtime.with_application(|application| {
        // `false`: the window closed meanwhile, and nobody reads its mode.
        let _ = application.set_window_environment(window, &keys::WINDOW_MODE, mode);
    });
}

/// Reports whether `window` shares its monitor with another window — a
/// snapped half or third — as `WindowMode::Split` with its share of the
/// work area's width.
fn window_mode(window: HWND) -> WindowMode {
    let Some(rect) = window_rect(window) else { return WindowMode::Full };
    // SAFETY: `window` is live.
    let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: u32::try_from(std::mem::size_of::<MONITORINFO>()).unwrap_or(40),
        ..MONITORINFO::default()
    };
    // SAFETY: `info.cbSize` is set as the API requires.
    let have_info = unsafe { GetMonitorInfoW(monitor, &raw mut info) } != 0;
    // SAFETY: `window` is live.
    let maximized = unsafe { IsZoomed(window) } != 0;
    if !have_info {
        return WindowMode::Full;
    }
    mode_of(rect, info.rcWork, maximized)
}

/// The mode of a window at `rect` on a monitor whose work area is `work`:
/// split, with its share of the width, when it fills the work area's height
/// but less than 90 % of its width (snapped to a half or a third); full
/// otherwise, and always when maximized.
fn mode_of(rect: RECT, work: RECT, maximized: bool) -> WindowMode {
    if maximized {
        return WindowMode::Full;
    }
    let work_width = (work.right - work.left).max(1);
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    let full_height = (height - (work.bottom - work.top)).abs() <= 16;
    let fraction = f64::from(width) / f64::from(work_width);
    if full_height && fraction < 0.9 {
        #[allow(clippy::cast_possible_truncation, reason = "a fraction between 0 and 1")]
        let fraction = fraction as f32;
        WindowMode::Split { fraction: Scalar::new(fraction) }
    } else {
        WindowMode::Full
    }
}

fn read_dword(subkey: &str, value: &str) -> Option<u32> {
    let subkey = wide(subkey);
    let value = wide(value);
    let mut data: u32 = 0;
    let mut size = u32::try_from(std::mem::size_of::<u32>()).unwrap_or(4);
    // SAFETY: both strings are NUL-terminated wide strings that outlive the
    // call; `data`/`size` describe a writable `u32`.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut data).cast(),
            &raw mut size,
        )
    };
    (status == 0).then_some(data)
}

fn high_contrast() -> bool {
    let mut contrast = HIGHCONTRASTW {
        cbSize: u32::try_from(std::mem::size_of::<HIGHCONTRASTW>()).unwrap_or(16),
        dwFlags: 0,
        lpszDefaultScheme: std::ptr::null_mut(),
    };
    // SAFETY: `SPI_GETHIGHCONTRAST` fills a `HIGHCONTRASTW` whose `cbSize`
    // is set; `uiParam` must be the structure size.
    let read = unsafe {
        SystemParametersInfoW(SPI_GETHIGHCONTRAST, contrast.cbSize, (&raw mut contrast).cast(), 0)
    } != 0;
    read && contrast.dwFlags & HCF_HIGHCONTRASTON != 0
}

/// The system's "animate controls and elements inside windows" setting,
/// which is what Windows exposes as the reduced-motion preference.
fn animations() -> Option<bool> {
    let mut enabled: i32 = 1;
    // SAFETY: `SPI_GETCLIENTAREAANIMATION` writes one `BOOL` through the
    // pointer; `enabled` is a valid, exclusively borrowed `i32` and the
    // `fWinIni` argument of 0 means "do not broadcast a change".
    let read = unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut enabled).cast(), 0)
    } != 0;
    read.then_some(enabled != 0)
}

fn user_locale() -> Option<String> {
    let mut buffer = [0_u16; 85];
    // SAFETY: `buffer` holds `LOCALE_NAME_MAX_LENGTH` (85) wide characters.
    let length = unsafe { GetUserDefaultLocaleName(buffer.as_mut_ptr(), 85) };
    let length = usize::try_from(length).ok().filter(|length| *length > 1)?;
    Some(String::from_utf16_lossy(&buffer[..length - 1]))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use rustnative_conformance::host_keys::{Feed, HostKeys};
    use rustnative_core::{Platform as _, Size, SizeClasses, Window};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClientRect, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos, WM_SETTINGCHANGE,
    };

    use super::*;

    thread_local! {
        /// What [`ask`] answers on this thread, in Windows' place.
        pub(super) static STATED: RefCell<Option<Answers>> = const { RefCell::new(None) };
    }

    /// The person's settings, stated for this thread until dropped.
    struct Stated;

    impl Stated {
        fn now(answers: Answers) {
            STATED.set(Some(answers));
        }
    }

    impl Drop for Stated {
        fn drop(&mut self) {
            STATED.set(None);
        }
    }

    /// Who feeds each key in a window of this backend's.
    const FEEDS: [(&str, Feed); 15] = [
        (keys::LOCALE.name(), Feed::Host),
        (keys::LAYOUT_DIRECTION.name(), Feed::Host),
        (keys::TEXT_SCALE.name(), Feed::Host),
        (keys::SIZE_CLASS.name(), Feed::Host),
        (keys::COLOR_SCHEME.name(), Feed::Host),
        (keys::REDUCED_MOTION.name(), Feed::Host),
        (keys::CONTRAST.name(), Feed::Host),
        (keys::POSTURE.name(), Feed::Nothing("a desktop window has no hinge")),
        (keys::SAFE_AREA.name(), Feed::Nothing("a desktop window has no insets")),
        (keys::WINDOW_MODE.name(), Feed::Host),
        (keys::WINDOW_WIDTH.name(), Feed::Host),
        (keys::POINTER.name(), Feed::Nothing("not read: a tablet used by touch alone says fine")),
        // Once, before the first window: what changes later is not told (OWED.md).
        (keys::CAPABILITIES.name(), Feed::Host),
        (
            keys::KEY_NAMES.name(),
            Feed::Nothing("the machine the code runs on, which is its default"),
        ),
        (keys::IDIOMS.name(), Feed::Nothing("Windows' own, which are its default")),
    ];

    // Task 3.6 step 2: through the platform's own entry, so that what
    // `run` does before the first window is part of it.
    #[test]
    fn every_trait_the_host_feeds_arrives_in_a_real_window() {
        let _lock = super::super::harness::exclusive();
        let _stated = Stated;
        let first = Answers {
            light_theme: Some(0),
            text_scale: Some(150),
            high_contrast: true,
            animations: Some(false),
            locale: Some("ar-EG".to_owned()),
        };
        Stated::now(first.clone());
        let mut seen = HostKeys::new("windows", &FEEDS);
        let platform = crate::WindowsPlatform::new();
        let mut application =
            Application::new(seen.root(), Window::new("Host keys", Size::new(500, 300)));
        platform
            .with_external(&mut application, |guest| {
                let window = guest.window(WindowId::PRIMARY).expect("the window is open");
                // In the first window from the start.
                seen.arrived(&keys::COLOR_SCHEME, &ColorScheme::Dark);
                seen.arrived(&keys::TEXT_SCALE, &Scalar::new(1.5));
                seen.arrived(&keys::CONTRAST, &Contrast::High);
                seen.arrived(&keys::REDUCED_MOTION, &MotionPreference::Reduced);
                seen.arrived(&keys::LOCALE, &Locale::new("ar-EG"));
                seen.arrived(&keys::LAYOUT_DIRECTION, &rustnative_core::LayoutDirection::Rtl);
                seen.arrived(&keys::CAPABILITIES, &platform.capabilities());

                // Changed while it is open.
                Stated::now(Answers {
                    light_theme: Some(1),
                    text_scale: Some(125),
                    high_contrast: false,
                    animations: Some(true),
                    locale: Some("de-DE".to_owned()),
                });
                // SAFETY: `window` is live; the message carries no pointer.
                unsafe { SendMessageW(window, WM_SETTINGCHANGE, 0, 0) };
                seen.arrived(&keys::COLOR_SCHEME, &ColorScheme::Light);
                seen.arrived(&keys::TEXT_SCALE, &Scalar::new(1.25));
                seen.arrived(&keys::CONTRAST, &Contrast::Standard);
                seen.arrived(&keys::REDUCED_MOTION, &MotionPreference::Full);
                seen.arrived(&keys::LOCALE, &Locale::new("de-DE"));
                seen.arrived(&keys::LAYOUT_DIRECTION, &rustnative_core::LayoutDirection::Ltr);

                // Snapped to the left half: a move and size, and no word of
                // a setting.
                let work = work_area(window);
                let half = (work.right - work.left) / 2;
                // SAFETY: `window` is live; plain values.
                unsafe {
                    SetWindowPos(
                        window,
                        std::ptr::null_mut(),
                        work.left,
                        work.top,
                        half,
                        work.bottom - work.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                };
                #[expect(clippy::cast_possible_truncation, reason = "a fraction of one")]
                let fraction =
                    Scalar::new((f64::from(half) / f64::from(work.right - work.left)) as f32);
                seen.arrived(&keys::WINDOW_MODE, &WindowMode::Split { fraction });
                let mut client = RECT::default();
                // SAFETY: `window` is live and `client` writable.
                unsafe { GetClientRect(window, &raw mut client) };
                let dpi = super::super::dpi::dpi_of(window);
                let logical =
                    |device| u32::try_from(super::super::dpi::to_logical(device, dpi)).unwrap_or(0);
                let size = Size::new(logical(client.right), logical(client.bottom));
                seen.arrived(&keys::WINDOW_WIDTH, &size.width);
                seen.arrived(&keys::SIZE_CLASS, &SizeClasses::of(size.width, size.height));
                assert!(guest.error().is_none(), "{:?}", guest.error());
            })
            .expect("the window opens");
        seen.finish();
    }

    /// The work area of the monitor `window` is on.
    fn work_area(window: HWND) -> RECT {
        let mut info = MONITORINFO {
            cbSize: u32::try_from(std::mem::size_of::<MONITORINFO>()).unwrap_or(40),
            ..MONITORINFO::default()
        };
        // SAFETY: `window` is live and `info.cbSize` set.
        let answered = unsafe {
            GetMonitorInfoW(MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST), &raw mut info)
        };
        assert_ne!(answered, 0, "the window is on a monitor");
        info.rcWork
    }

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
        assert_eq!(application.environment_for(of, &keys::IDIOMS), Idioms::windows());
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

    /// Checklist row 4: `WINDOW_MODE` from the snapped width.
    #[test]
    fn the_window_mode_follows_the_snapped_width() {
        let rect = |left, top, right, bottom| RECT { left, top, right, bottom };
        let work = rect(0, 0, 1920, 1040);
        let split = |mode| match mode {
            WindowMode::Split { fraction } => Some(fraction.get()),
            _ => None,
        };
        // Snapped to a half, to a third, and a half with its frame's slack.
        assert_eq!(split(mode_of(rect(0, 0, 960, 1040), work, false)), Some(0.5));
        assert_eq!(split(mode_of(rect(1280, 0, 1920, 1040), work, false)), Some(640.0 / 1920.0));
        assert_eq!(split(mode_of(rect(-7, 0, 967, 1047), work, false)), Some(974.0 / 1920.0));
        // Full height but nearly full width, a floating window, and a
        // maximized one are full.
        assert_eq!(mode_of(rect(0, 0, 1800, 1040), work, false), WindowMode::Full);
        assert_eq!(mode_of(rect(100, 100, 900, 700), work, false), WindowMode::Full);
        assert_eq!(mode_of(rect(0, 0, 960, 1040), work, true), WindowMode::Full);
        // A monitor whose work area starts away from the origin.
        let second = rect(1920, 40, 3840, 1080);
        assert_eq!(split(mode_of(rect(2880, 40, 3840, 1080), second, false)), Some(0.5));
    }

    #[test]
    fn the_host_palette_reads_without_failing() {
        let palette = palette();
        assert_eq!(palette.accent.alpha, 255);
    }

    #[test]
    fn the_host_answers_every_trait() {
        let traits = read();
        assert!(!traits.locale.tag().is_empty(), "Windows always has a user locale");
        let scale = traits.text_scale.get();
        assert!((1.0..=2.25).contains(&scale), "{scale}");
    }

    #[test]
    fn host_traits_reach_the_environment() {
        use rustnative_core::{Component, Event, Node, Size, Window};
        struct Empty;
        impl Component for Empty {
            type Props = ();
            type Message = ();
            fn new((): ()) -> Self {
                Self
            }
            fn props(&self) -> &() {
                &()
            }
            fn set_props(&mut self, (): ()) {}
            fn view(&self) -> Node {
                Node::label("x", "")
            }
            fn update(&mut self, _: Event) {}
        }
        let mut application = Application::new(Empty, Window::new("t", Size::new(10, 10)));
        let traits = HostTraits {
            scheme: ColorScheme::Dark,
            text_scale: Scalar::new(1.5),
            contrast: Contrast::High,
            motion: MotionPreference::Reduced,
            locale: Locale::new("he-IL"),
            palette: HostPalette { accent: Color::rgb(1, 2, 3), ..HostPalette::default() },
        };
        application.set_theme(
            rustnative_core::Theme::default()
                .with_host_role("color-accent", rustnative_core::HostRole::Accent),
        );
        apply(&mut application, &traits);
        assert_eq!(
            application.theme().tokens().get("color-accent"),
            Some(&rustnative_core::StyleValue::Color(Color::rgb(1, 2, 3))),
            "a host-following token takes the host's color"
        );
        let id = WindowId::PRIMARY;
        assert_eq!(application.environment_for(id, &keys::COLOR_SCHEME), ColorScheme::Dark);
        assert_eq!(application.environment_for(id, &keys::CONTRAST), Contrast::High);
        assert_eq!(application.layout_direction(id), rustnative_core::LayoutDirection::Rtl);
    }
}
