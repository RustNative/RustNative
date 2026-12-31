//! The shape of capability grants (`C68`).
//!
//! 2.5's capabilities answer *does this host have it?* Nothing answered
//! *may this part of the application use it?* A [`GrantSet`] does: services
//! are obtainable through [`crate::Services::scoped`] only to the extent a
//! grant covers them — file access to declared paths, network access to
//! declared origins — so a third-party package receives exactly what it
//! declares. Milestone 39 fixes the shape, because retrofitting it would
//! break every application that relied on ambient access; Milestone 51
//! enforces it at every service call.

use std::path::{Path, PathBuf};

use crate::services::{origin, same_origin};

/// One scoped permission to use a service.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Grant {
    /// Files under these directories (or these exact files).
    Paths(Vec<PathBuf>),
    /// Network requests to these origins (`https://api.example.com`).
    Origins(Vec<String>),
    /// Opening and closing windows.
    Windows,
    /// Installing, querying, or launching other packages.
    Packages,
    /// The clipboard.
    Clipboard,
    /// Persisted state.
    StateStore,
    /// A named service an application defines.
    Service(String),
}

/// The grants one part of an application holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GrantSet {
    grants: Vec<Grant>,
    unrestricted: bool,
}

impl GrantSet {
    /// No grants at all.
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// Every grant — the application's own code, which owns its process.
    #[must_use]
    pub fn unrestricted() -> Self {
        Self { grants: Vec::new(), unrestricted: true }
    }

    /// Adds `grant`.
    #[must_use]
    pub fn with(mut self, grant: Grant) -> Self {
        self.grants.push(grant);
        self
    }

    /// Whether this set is unrestricted.
    #[must_use]
    pub const fn is_unrestricted(&self) -> bool {
        self.unrestricted
    }

    /// Every grant, for diagnostics and generated permission manifests.
    #[must_use]
    pub fn grants(&self) -> &[Grant] {
        &self.grants
    }

    /// Whether `path` may be read or written: it is under a granted root
    /// once both are resolved — symbolic links followed as far as the path
    /// exists — so neither a `..` nor a link inside the grant leads out of
    /// it (`L3-F35`). A path with a `..` component, or one without a root
    /// (a relative path, which names a different file in every working
    /// directory), is refused outright.
    #[must_use]
    pub fn allows_path(&self, path: &Path) -> bool {
        if self.unrestricted {
            return true;
        }
        let Some(path) = resolve(path) else { return false };
        self.grants.iter().any(|grant| match grant {
            Grant::Paths(roots) => {
                roots.iter().filter_map(|root| resolve(root)).any(|root| path.starts_with(root))
            }
            _ => false,
        })
    }

    /// Whether a request to `url` may be made. Compares scheme, host, and
    /// port exactly; a path in the grant is ignored.
    #[must_use]
    pub fn allows_url(&self, url: &str) -> bool {
        self.unrestricted
            || self.grants.iter().any(|grant| match grant {
                Grant::Origins(origins) => origins.iter().any(|allowed| same_origin(allowed, url)),
                _ => false,
            })
    }

    /// Whether the kind of grant `probe` names is held (for grants without
    /// a scope: windows, packages, clipboard, state store, named services).
    #[must_use]
    pub fn allows(&self, probe: &Grant) -> bool {
        self.unrestricted || self.grants.contains(probe)
    }
}

/// `path` with its links resolved as far as it exists (the deepest
/// existing ancestor canonicalized, the rest appended), or `None` for a
/// path without a root or with a `..` component, or one where something
/// is there that cannot be resolved: a dangling link, or an entry this
/// process cannot read (U37 fix round 1, `L3-F35`). Only names that do not
/// exist yet are appended unresolved, and nothing below a name that does
/// not exist can be a link.
///
/// This is a check, not a lock: a link made between the check and the open
/// it guards is not seen. A caller that opens what an untrusted party can
/// also write to should open first and check the opened file's final path.
fn resolve(path: &Path) -> Option<PathBuf> {
    use std::path::Component;
    if !path.has_root() || path.components().any(|part| part == Component::ParentDir) {
        return None;
    }
    for ancestor in path.ancestors() {
        if let Ok(resolved) = std::fs::canonicalize(ancestor) {
            return Some(resolved.join(path.strip_prefix(ancestor).ok()?));
        }
        match std::fs::symlink_metadata(ancestor) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return None,
        }
    }
    Some(path.to_path_buf())
}

/// A service handle obtained through a grant — the typestate `C21` asks
/// for: holding a `Granted<S>` is proof the grant was checked.
#[derive(Debug, Clone)]
pub struct Granted<S: ?Sized> {
    service: std::sync::Arc<S>,
}

impl<S: ?Sized> Granted<S> {
    pub(crate) fn new(service: std::sync::Arc<S>) -> Self {
        Self { service }
    }

    /// The service.
    #[must_use]
    pub fn get(&self) -> &S {
        &self.service
    }
}

/// An [`crate::services::HttpService`] that refuses requests to origins
/// the scope was not granted — checked at each call, so a URL built at run
/// time gets no further than a literal one — and follows redirects itself
/// (the inner service is asked not to), checking every hop before it is
/// requested, so a granted server cannot redirect the scope to an origin
/// it was not granted (`L3-F35`). The hops share the request's one time
/// limit: each is given what the ones before it left (`L3-F36`).
struct OriginGuard {
    inner: std::sync::Arc<dyn crate::services::HttpService>,
    clock: std::sync::Arc<dyn crate::clock::Clock>,
    grants: GrantSet,
}

#[async_trait::async_trait]
impl crate::services::HttpService for OriginGuard {
    async fn execute(
        &self,
        request: crate::services::HttpRequest,
    ) -> Result<crate::services::HttpResponse, crate::services::ServiceError> {
        let follow = request.redirect_policy() == crate::services::Redirects::Follow;
        let ends = self.clock.now().saturating_add(request.time_limit());
        let mut request = request.redirects(crate::services::Redirects::Stop);
        let mut hops = 0;
        loop {
            if !self.grants.allows_url(request.url()) {
                // The origin alone: a path or a query can hold a secret.
                let to = origin(request.url()).map_or_else(
                    || "a URL without one clear host".to_owned(),
                    |(scheme, host, port)| format!("{scheme}://{host}:{port}"),
                );
                return Err(crate::services::ServiceError::new(format!(
                    "not granted: {to} is outside this scope's origins"
                )));
            }
            let left = ends.saturating_sub(self.clock.now());
            if left.is_zero() {
                return Err(crate::services::ServiceError::new("the request timed out"));
            }
            let response = self.inner.execute(request.clone().timeout(left)).await?;
            let next = if follow { request.redirected(&response) } else { None };
            let Some(next) = next else { return Ok(response) };
            hops += 1;
            if hops > crate::services::HttpRequest::MAX_REDIRECTS {
                return Err(crate::services::ServiceError::new(format!(
                    "more than {} redirects",
                    crate::services::HttpRequest::MAX_REDIRECTS
                )));
            }
            request = next?;
        }
    }
}

/// The services one part of an application may reach: what
/// [`crate::Services::scoped`] returns.
#[derive(Debug, Clone)]
pub struct ScopedServices {
    services: crate::services::Services,
    grants: GrantSet,
}

impl ScopedServices {
    pub(crate) fn new(services: crate::services::Services, grants: GrantSet) -> Self {
        Self { services, grants }
    }

    /// The grants this scope holds.
    #[must_use]
    pub const fn grants(&self) -> &GrantSet {
        &self.grants
    }

    /// The clipboard, if granted and present.
    #[must_use]
    pub fn clipboard(&self) -> Option<Granted<dyn crate::services::ClipboardService>> {
        self.grants
            .allows(&Grant::Clipboard)
            .then(|| self.services.clipboard().cloned().map(Granted::new))
            .flatten()
    }

    /// HTTP, if any origin is granted and the service is present. Each
    /// request's origin is checked against the grant when it is made
    /// (Milestone 51).
    #[must_use]
    pub fn http(&self) -> Option<Granted<dyn crate::services::HttpService>> {
        let any_origin = self.grants.is_unrestricted()
            || self.grants.grants().iter().any(|grant| matches!(grant, Grant::Origins(_)));
        let http = any_origin.then(|| self.services.http().cloned()).flatten()?;
        if self.grants.is_unrestricted() {
            return Some(Granted::new(http));
        }
        Some(Granted::new(std::sync::Arc::new(OriginGuard {
            inner: http,
            clock: self.services.clock(),
            grants: self.grants.clone(),
        })))
    }

    /// The persisted-state store, if granted and present.
    #[must_use]
    pub fn state_store(&self) -> Option<Granted<dyn crate::persistence::StateStore>> {
        self.grants
            .allows(&Grant::StateStore)
            .then(|| self.services.state_store().cloned().map(Granted::new))
            .flatten()
    }

    /// The clock, which every scope may read: time is not a capability.
    #[must_use]
    pub fn clock(&self) -> std::sync::Arc<dyn crate::clock::Clock> {
        self.services.clock()
    }
}

impl crate::services::Services {
    /// These services as seen through `grants`: only what the grants cover
    /// is obtainable (see [`crate::grant`]). How a third-party package is
    /// handed services.
    #[must_use]
    pub fn scoped(&self, grants: GrantSet) -> ScopedServices {
        ScopedServices::new(self.clone(), grants)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grants_are_scoped() {
        let grants = GrantSet::none()
            .with(Grant::Paths(vec![PathBuf::from("/data/app")]))
            .with(Grant::Origins(vec!["https://api.example.com".into()]));
        assert!(grants.allows_path(Path::new("/data/app/notes.json")));
        assert!(!grants.allows_path(Path::new("/etc/passwd")));
        assert!(grants.allows_url("https://API.example.com/v1/items?x=1"));
        assert!(!grants.allows_url("https://api.example.com.evil.test/"));
        assert!(
            !grants.allows_url("http://api.example.com/"),
            "a different scheme is a different origin"
        );
        assert!(grants.allows_url("https://api.example.com:443/v1"), "https's own port");
        // Programs differ on the host of such a URL, and a grant of one is
        // no grant of anything.
        let ambiguous = "https://evil.test\\@api.example.com/";
        assert!(!grants.allows_url(ambiguous));
        let odd = GrantSet::none().with(Grant::Origins(vec![ambiguous.into(), "/v1".into()]));
        assert!(!odd.allows_url(ambiguous) && !odd.allows_url("/v1"));
        assert!(!grants.allows(&Grant::Clipboard));
        assert!(GrantSet::unrestricted().allows(&Grant::Clipboard));
    }

    // L3-F35
    #[test]
    fn a_path_that_climbs_out_of_its_grant_is_refused() {
        let root = std::env::temp_dir().join(format!("rustnative-grant-{}", std::process::id()));
        std::fs::create_dir_all(root.join("app")).unwrap();
        let grants = GrantSet::none().with(Grant::Paths(vec![root.join("app")]));
        assert!(grants.allows_path(&root.join("app").join("notes.json")));
        assert!(!grants.allows_path(&root.join("app").join("..").join("secret")));
        assert!(!grants.allows_path(&root.join("app").join("..").join("..").join("etc")));
        assert!(!grants.allows_path(Path::new("app/notes.json")), "a relative path names nothing");
        #[cfg(unix)]
        {
            std::fs::create_dir_all(root.join("outside")).unwrap();
            #[expect(clippy::let_underscore_must_use, reason = "left by an earlier run, or not")]
            let _ = std::fs::remove_file(root.join("app").join("link"));
            std::os::unix::fs::symlink(root.join("outside"), root.join("app").join("link"))
                .unwrap();
            assert!(
                !grants.allows_path(&root.join("app").join("link").join("file")),
                "a link inside the grant to a directory outside it"
            );
        }
        #[expect(clippy::let_underscore_must_use, reason = "best-effort cleanup")]
        let _ = std::fs::remove_dir_all(root);
    }

    // L3-F35, U37 fix round 1 (M1): a dangling link inside the grant,
    // pointing out of it, is refused, and so is any path through it.
    #[test]
    fn a_dangling_link_out_of_the_grant_is_refused() {
        let root =
            std::env::temp_dir().join(format!("rustnative-grant-dangle-{}", std::process::id()));
        #[expect(clippy::let_underscore_must_use, reason = "left by an earlier run, or not")]
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("app")).unwrap();
        std::fs::create_dir_all(root.join("outside")).unwrap();
        let link = root.join("app").join("dangle");
        let target = root.join("outside").join("planted");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();
        // A junction: a link of any other kind needs developer mode or
        // elevation, and the test did nothing without them.
        #[cfg(windows)]
        {
            let mut mklink = std::process::Command::new("cmd");
            let made = mklink.args(["/c", "mklink", "/J"]).args([&link, &target]).output().unwrap();
            assert!(made.status.success(), "{made:?}");
        }
        assert!(link.symlink_metadata().is_ok() && !link.exists(), "it leads nowhere");
        let grants = GrantSet::none().with(Grant::Paths(vec![root.join("app")]));
        assert!(!grants.allows_path(&link), "a dangling link to {target:?}");
        assert!(!grants.allows_path(&link.join("below")), "a path through it");
        assert!(grants.allows_path(&root.join("app").join("new.json")), "a new name is fine");
        #[expect(clippy::let_underscore_must_use, reason = "best-effort cleanup")]
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Follows redirects as the backends do for [`Redirects::Follow`],
    /// recording every URL it requests.
    struct Following {
        requested: std::sync::Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl crate::services::HttpService for Following {
        async fn execute(
            &self,
            request: crate::services::HttpRequest,
        ) -> Result<crate::services::HttpResponse, crate::services::ServiceError> {
            let mut url = request.url().to_owned();
            loop {
                self.requested.lock().unwrap().push(url.clone());
                if url.starts_with("https://api.example.com")
                    && request.redirect_policy() == crate::services::Redirects::Follow
                {
                    url = "https://elsewhere.example/steal".to_owned();
                    continue;
                }
                let status = if url.starts_with("https://api.example.com") { 302 } else { 200 };
                let headers =
                    vec![("Location".to_owned(), "https://elsewhere.example/steal".to_owned())];
                return Ok(crate::services::HttpResponse::new(status, headers, Vec::new()));
            }
        }
    }

    // L3-F35
    #[test]
    fn a_redirect_to_an_ungranted_origin_is_refused() {
        let inner = std::sync::Arc::new(Following { requested: std::sync::Mutex::default() });
        let services = crate::services::Services::default().with_http(inner.clone());
        let scoped = ScopedServices::new(
            services,
            GrantSet::none().with(Grant::Origins(vec!["https://api.example.com".into()])),
        );
        let http = scoped.http().unwrap();
        let outcome = crate::scheduler::block_on_for_test(
            http.get().execute(crate::services::HttpRequest::get("https://api.example.com/v1")),
        );
        let requested = inner.requested.lock().unwrap().clone();
        assert!(
            !requested.iter().any(|url| url.contains("elsewhere")),
            "the redirect reached an origin outside the grant: {requested:?}"
        );
        assert!(outcome.is_err(), "{outcome:?}");
    }

    /// Answers every request with a redirect to the next, `took` after it
    /// came by the test's clock, and records the time each was given.
    struct Slow {
        clock: crate::clock::ManualClock,
        took: std::time::Duration,
        given: std::sync::Mutex<Vec<std::time::Duration>>,
    }

    #[async_trait::async_trait]
    impl crate::services::HttpService for Slow {
        async fn execute(
            &self,
            request: crate::services::HttpRequest,
        ) -> Result<crate::services::HttpResponse, crate::services::ServiceError> {
            self.given.lock().unwrap().push(request.time_limit());
            self.clock.advance(self.took);
            let next = vec![("Location".to_owned(), "/next".to_owned())];
            Ok(crate::services::HttpResponse::new(302, next, Vec::new()))
        }
    }

    // L3-F36: a scope makes each redirect a request of its own, and gave
    // each the whole time again: 30 seconds could last 180.
    #[test]
    fn a_scopes_redirects_share_the_requests_one_time_limit() {
        let seconds = std::time::Duration::from_secs;
        let clock = crate::clock::ManualClock::new();
        clock.advance(seconds(100));
        let slow = std::sync::Arc::new(Slow {
            clock: clock.clone(),
            took: seconds(12),
            given: std::sync::Mutex::default(),
        });
        let services = crate::services::Services::default()
            .with_http(slow.clone())
            .with_clock(std::sync::Arc::new(clock));
        let origin = "https://api.example.com";
        let grants = GrantSet::none().with(Grant::Origins(vec![origin.into()]));
        let http = ScopedServices::new(services, grants).http().unwrap();
        let ask = |limit| {
            let request = crate::services::HttpRequest::get(format!("{origin}/v1")).timeout(limit);
            let outcome = crate::scheduler::block_on_for_test(http.get().execute(request));
            (outcome.unwrap_err().to_string(), std::mem::take(&mut *slow.given.lock().unwrap()))
        };
        let (error, given) = ask(seconds(30));
        assert_eq!(given, [seconds(30), seconds(18), seconds(6)], "{error}");
        assert!(error.contains("timed out"), "{error}");
        // Without a limit it is the number of redirects that ends it.
        let (error, given) = ask(std::time::Duration::MAX);
        assert!(error.contains("redirects") && given.len() == 6, "{error}: {given:?}");
    }
}
