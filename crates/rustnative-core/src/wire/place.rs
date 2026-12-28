//! What a page knows of the place a component of it goes on in: the
//! `env` a WebAssembly subtree and a Live session are begun with, and the
//! traits of the person's browser that they are told from then on.
//!
//! A page is rendered before any browser is known, so a server assumes one: a
//! light scheme, ordinary contrast, full motion, a fine pointer, a window 1024
//! wide, the idioms of Windows. The first view of the other side assumes the
//! same, or it would not be the server's markup; the runtime tells it the real
//! ones as soon as it has taken the markup over, and again at each change.
//! What the page itself provides around the component stays.
//!
//! Here is what crosses. What reads it from a component's environment and
//! gives it to a tree is in `component`, below this module in the map.

use serde::{Deserialize, Serialize};

use crate::{Capability, Idioms, PlatformCapabilities};

/// The host traits that are known. In [`WirePlace::provided`]: those the page
/// provides around the component. From a browser: its own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WireTraits {
    /// Whether the colour scheme is dark.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dark: Option<bool>,
    /// Whether the person wants less motion.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reduced: Option<bool>,
    /// Whether the person wants more contrast.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contrast: Option<bool>,
    /// Whether the pointer is a coarse one, a finger.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coarse: Option<bool>,
    /// The window's width.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// A width and a height of the window's size classes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area: Option<(u32, u32)>,
    /// How things are laid out and dismissed. Only a page says it: a browser
    /// names its platform ([`WirePlace::platform`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idioms: Option<Idioms>,
}

/// Where on a page a component goes on, as the page says it: `env` in a
/// subtree's data. It comes back by way of the browser, so a session trusts
/// none of it: it chooses words and their direction, and grants nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WirePlace {
    /// The language, a BCP 47 tag. What is none, or is longer than 255
    /// characters, counts as absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    /// The layout direction: `ltr` or `rtl`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    /// What the page provides around the component, which its host does not
    /// change.
    #[serde(skip_serializing_if = "WireTraits::is_empty")]
    pub provided: WireTraits,
    /// The platform the browser says it runs on, as it spells it (`macOS`,
    /// `Win32`): the runtime adds it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
}

/// What a component can do whose Live session a browser shows: what its
/// elements and the session's frames carry. Its services are the server's, and
/// no pointer event reaches it.
#[must_use]
pub fn session_capabilities() -> PlatformCapabilities {
    PlatformCapabilities::new([
        Capability::Cursors,
        Capability::Ime,
        Capability::RightToLeft,
        Capability::HostTraits,
        Capability::CustomDrawing,
    ])
}

impl WireTraits {
    /// Whether none is known.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}
