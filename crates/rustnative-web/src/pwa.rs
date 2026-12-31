//! Offline applications and installation (Web milestone I).
//!
//! An application that declares a [`Pwa`] gets, on every page:
//!
//! - a service worker (`/_rn/sw.js`, versioned by the build, its bytes
//!   fixed by the build): the runtime precached, and client and WebAssembly
//!   modules cached as pages load them, all served from the cache (they are
//!   immutable);
//!   pages network-first, with their last copy and then an offline page
//!   when there is no network — but only pages the server marked as
//!   shaped by nothing personal (`x-rn-offline: keep`; the
//!   [`precache`](Pwa::precache) pages and the start address are fetched
//!   at install under the same rule) and, behind a guard, only where the
//!   route says `.kept_on_device()`;
//! - server calls made offline queued and delivered when the network is
//!   back — through Background Sync where the browser has it, and when the
//!   page sees it is online otherwise — under the server's deferred-write
//!   contract (`rustnative_server::deferred`): each call carries an
//!   idempotency key, so the server runs it once even when an attempt's
//!   answer was lost; the owner it was queued under, so it never runs in
//!   another person's session; and an expiry of a day. At most 100 calls
//!   wait; past that a call is answered `503` and not queued. A queued
//!   call is removed once the server answers it definitely (it ran, or is
//!   refused); it is kept and tried again, after a growing delay, on `408`,
//!   `425`, `429`, `5xx`, and a `409` saying an earlier attempt still runs
//!   (it may yet fail), and the calls after it wait, to keep their order (a live call
//!   answered "still running" is queued the same way). A call made
//!   for an earlier build (a version `409`) never runs: the calls after it
//!   go on, and it is kept, marked stale, until a page has been told (see
//!   `rn:stale-calls` below), then removed. When the owner
//!   the server names changes (signing in or out), the worker drops the
//!   kept pages and the previous owner's calls;
//! - **`rn:stale-calls`** is a `CustomEvent` dispatched on `document`, once
//!   for each queued call that a new build refused, with
//!   `detail: { url, body }` — the call's address and its JSON body, as it
//!   was sent. It reaches every page open when the call is refused, or,
//!   with none open, the next page that starts. It is the only signal that
//!   such a call will never run: an application that queues calls offline
//!   should listen for it (`document.addEventListener("rn:stale-calls",
//!   …)`) and tell the person, or make the call again;
//! - **`rn:unknown-calls`** is the same event for a queued call that may or
//!   may not have taken effect: an earlier attempt was cut short, or its
//!   success left as an error, and the server does not run it again (`409`,
//!   `x-rn-first-status`: `interrupted` or a `5xx`). It is not delivered
//!   and not refused: ask the person to look, not to send it again unseen.
//!   The worker does not send it again, and with no page open keeps it,
//!   marked, for the next page that starts;
//! - the worker's scope is the application's own addresses (its prefix,
//!   when it is mounted below one);
//! - persistent islands keep their state per owner, as each tab does what its
//!   pages were left with, and those of other owners are removed when a page
//!   from the server loads, not with one that the worker had kept: somebody
//!   may have come since, unheard of.
//!
//! Migration (2026-12): a queued call whose outcome is unknown was dropped
//! as delivered; listen for `rn:unknown-calls`. [`Pwa::manifest`] and [`Pwa::head`] take the
//! application's base. Calls queued by an earlier worker (no key, owner, or
//! expiry) are dropped unsent when the new worker first opens its queue,
//! and island state kept before it was kept per owner
//! (`rn:persist:<name>`) is removed, not read: once, on upgrade. The state
//! of an island that has drawn a masked input is kept nowhere: it
//! starts again after a return, a reload or an update, and is removed where
//! a persistent island kept it before.
//!
//! The application also gets:
//!
//! - an update flow: a new build's worker waits; the runtime announces it
//!   (`rn:update`), and applying it (`rn.applyUpdate()`) reloads the page
//!   with its islands' state kept (but for passwords, see above);
//! - a web app manifest (`/manifest.webmanifest`), linked from the head,
//!   with the application's name, colours, and icons.
//!
//! ```
//! use rustnative_web::pwa::Pwa;
//!
//! let pwa = Pwa::new("Notes").short_name("Notes").theme_color("#1f6feb");
//! let manifest = pwa.manifest("");
//! assert_eq!(manifest["name"], "Notes");
//! assert_eq!(manifest["display"], "standalone");
//! ```

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// An installable, offline-capable application (`[web.pwa]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pwa {
    /// The application's name.
    pub name: String,
    /// Its short name, under an installed icon.
    pub short_name: String,
    /// Where an installed application starts.
    pub start_url: String,
    /// How it is shown once installed (`standalone`, `minimal-ui`, …).
    pub display: String,
    /// The colour of the browser's chrome around it.
    pub theme_color: String,
    /// The colour of its splash screen.
    pub background_color: String,
    /// Its icons; empty: the framework draws plain ones in the theme colour.
    pub icons: Vec<Icon>,
    /// Further pages to cache when the worker installs.
    pub precache: Vec<String>,
}

/// An icon of the manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Icon {
    /// Its address.
    pub src: String,
    /// Its sizes (`192x192`).
    pub sizes: String,
    /// Its media type.
    #[serde(rename = "type")]
    pub kind: String,
}

impl Default for Pwa {
    fn default() -> Self {
        Self {
            name: "Application".into(),
            short_name: String::new(),
            start_url: "/".into(),
            display: "standalone".into(),
            theme_color: "#1f6feb".into(),
            background_color: "#ffffff".into(),
            icons: Vec::new(),
            precache: Vec::new(),
        }
    }
}

impl Pwa {
    /// An application named `name`.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into(), ..Self::default() }
    }

    /// Its short name.
    #[must_use]
    pub fn short_name(mut self, name: impl Into<String>) -> Self {
        self.short_name = name.into();
        self
    }

    /// Its theme colour (`#rrggbb`).
    #[must_use]
    pub fn theme_color(mut self, color: impl Into<String>) -> Self {
        self.theme_color = color.into();
        self
    }

    /// Where it starts.
    #[must_use]
    pub fn start_url(mut self, url: impl Into<String>) -> Self {
        self.start_url = url.into();
        self
    }

    /// Caches `url` too when the worker installs.
    #[must_use]
    pub fn precache(mut self, url: impl Into<String>) -> Self {
        self.precache.push(url.into());
        self
    }

    /// The icons, the framework's when none are given.
    #[must_use]
    pub fn icons(&self) -> Vec<Icon> {
        if !self.icons.is_empty() {
            return self.icons.clone();
        }
        self.drawn_icons().map(|(icon, _)| icon).to_vec()
    }

    /// The icons the framework draws, each with its file. An address carries
    /// the hash of its file, as every other script's and image's does: a
    /// changed icon is another address, and a browser asks for it.
    #[must_use]
    pub fn drawn_icons(&self) -> [(Icon, Vec<u8>); 2] {
        [192, 512].map(|size| {
            let png = self.icon_png(size);
            let hash: String = crate::hash::sha256(&[&png]).chars().take(16).collect();
            let icon = Icon {
                src: format!("/_rn/icon-{size}.{hash}.png"),
                sizes: format!("{size}x{size}"),
                kind: "image/png".into(),
            };
            (icon, png)
        })
    }

    /// The web app manifest of the application mounted at `base` (`""` at
    /// the root, `/app` below a prefix).
    ///
    /// Migration (2026-12): it takes the base; `manifest()` is
    /// `manifest("")`.
    #[must_use]
    pub fn manifest(&self, base: &str) -> Value {
        let short = if self.short_name.is_empty() { &self.name } else { &self.short_name };
        let start = format!("{base}{}", self.start_url);
        let mut icons = self.icons();
        for icon in &mut icons {
            if icon.src.starts_with('/') {
                icon.src = format!("{base}{}", icon.src);
            }
        }
        json!({
            "name": self.name,
            "short_name": short,
            "id": start,
            "start_url": start,
            "scope": format!("{base}/"),
            "display": self.display,
            "theme_color": self.theme_color,
            "background_color": self.background_color,
            "icons": icons,
        })
    }

    /// A plain icon `size` pixels square in the theme colour, as PNG.
    #[must_use]
    pub fn icon_png(&self, size: u32) -> Vec<u8> {
        let hex = self.theme_color.trim_start_matches('#');
        let channel = |index: usize| {
            hex.get(index..index + 2)
                .and_then(|text| u8::from_str_radix(text, 16).ok())
                .unwrap_or(0)
        };
        let pixel = [channel(0), channel(2), channel(4), 255];
        let pixels: Vec<u8> =
            pixel.iter().copied().cycle().take((size * size * 4) as usize).collect();
        rustnative_core::ImageData::rgba(size, size, pixels, false)
            .map(|image| crate::png::encode(&image))
            .unwrap_or_default()
    }

    /// The service worker: `sw.js` with this build's `version`, the assets
    /// to precache with the offline page, and the pages to keep at install
    /// (the start address and [`precache`](Self::precache)'s). Addresses
    /// are the application's own; the worker adds its prefix.
    #[must_use]
    pub fn service_worker(&self, version: &str, assets: &[String]) -> String {
        let mut precache: Vec<String> = assets.to_vec();
        precache.push(OFFLINE.to_owned());
        let mut pages = vec![self.start_url.clone()];
        pages.extend(self.precache.iter().cloned());
        let list = |items: &[String]| serde_json::to_string(items).unwrap_or_else(|_| "[]".into());
        crate::runtime::SW_JS
            .replace("__RN_VERSION__", &version.replace(['"', '\\'], ""))
            .replace("__RN_PRECACHE__", &list(&precache))
            .replace("__RN_KEEP__", &list(&pages))
            .replace("__RN_OFFLINE__", OFFLINE)
            .replace(
                "__RN_LIFETIME__",
                &rustnative_core::server_fn::DEFERRED_LIFETIME.as_millis().to_string(),
            )
    }

    /// The page shown for an address never visited, with no network.
    #[must_use]
    pub fn offline_page(&self) -> String {
        let mut name = String::new();
        crate::html::escape_into(&mut name, &self.name);
        format!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
             <title>{name}</title></head><body><main><h1>{name}</h1><p>You are offline, and this page has not been saved for offline use. \
             It will load when the network is back.</p></main></body></html>"
        )
    }

    /// The head markup of the application mounted at `base`: the manifest
    /// link and the theme colour.
    ///
    /// Migration (2026-12): it takes the base.
    #[must_use]
    pub fn head(&self, base: &str) -> String {
        let mut color = String::new();
        crate::html::escape_into(&mut color, &self.theme_color);
        let mut link = String::new();
        crate::html::escape_into(&mut link, &format!("{base}/manifest.webmanifest"));
        format!(
            "<link rel=\"manifest\" href=\"{link}\"><meta name=\"theme-color\" content=\"{color}\">"
        )
    }
}

/// Where the offline page is served.
pub const OFFLINE: &str = "/_rn/offline";

/// Where the service worker is served, below the application's prefix (its
/// scope is the application's addresses).
pub const SERVICE_WORKER: &str = "/_rn/sw.js";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_worker_carries_its_version_and_what_to_precache() {
        let pwa = Pwa::new("Notes").precache("/about");
        let script = pwa.service_worker("build-7", &["/_rn/rn.abc.js".to_owned()]);
        assert!(script.contains("const VERSION = \"build-7\";"));
        assert!(script.contains("const PRECACHE = [\"/_rn/rn.abc.js\",\"/_rn/offline\"];"));
        assert!(script.contains("const KEEP = [\"/\",\"/about\"];"));
        assert!(!script.contains("__RN_"));
    }

    #[test]
    fn the_framework_draws_icons_in_the_theme_colour() {
        let pwa = Pwa::new("Notes").theme_color("#ff0000");
        let png = pwa.icon_png(192);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(pwa.manifest("")["icons"][1]["sizes"], "512x512");
    }

    // Found reviewing web-hosts-worker: a browser kept the old icon for a year.
    #[test]
    fn a_changed_icon_has_another_address() {
        let icons = |color: &str| {
            Pwa::new("Notes").theme_color(color).icons().into_iter().map(|icon| icon.src)
        };
        assert!(icons("#ff0000").eq(icons("#ff0000")));
        assert!(icons("#ff0000").zip(icons("#ff0001")).all(|(red, other)| red != other));
    }
}
