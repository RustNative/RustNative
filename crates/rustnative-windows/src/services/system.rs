//! Native shell integration: launching URLs and posting tray notifications.

#[cfg(windows)]
use super::{notifications, run_blocking};
#[cfg(windows)]
use crate::ffi::wide_string;

/// Native shell integration. `open_url` hands a URL its [`UrlPolicy`]
/// allows (by default `http`, `https`, and `mailto`) to the user's
/// registered handler and returns an explicit error when Windows rejects
/// the request. `ShellExecuteW` would otherwise run a local executable, a
/// UNC path, or any protocol handler it is given.
///
/// [`UrlPolicy`]: rustnative_core::UrlPolicy
#[cfg(windows)]
#[derive(Debug, Default)]
pub struct WindowsSystem {
    url_policy: rustnative_core::UrlPolicy,
}

#[cfg(windows)]
impl WindowsSystem {
    /// This service, opening the URLs `policy` allows.
    #[must_use]
    pub fn with_url_policy(mut self, policy: rustnative_core::UrlPolicy) -> Self {
        self.url_policy = policy;
        self
    }

    /// Opens `url` with `launch`: a test launches no program.
    async fn open_with(
        &self,
        url: String,
        launch: impl FnOnce(&str) -> Result<(), rustnative_core::ServiceError> + Send + 'static,
    ) -> Result<(), rustnative_core::ServiceError> {
        self.url_policy.check(&url)?;
        run_blocking(move || launch(&url)).await
    }
}

/// Hands `url` to the program registered for it.
#[cfg(windows)]
fn launch(url: &str) -> Result<(), rustnative_core::ServiceError> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let file = wide_string(url);
    // SAFETY: all pointer arguments are either null (hwnd, verb,
    // directory) or point at `file`, a NUL-terminated UTF-16 buffer
    // we own for the duration of this synchronous call.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            std::ptr::null(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if (result as isize) <= 32 {
        return Err(rustnative_core::ServiceError::new("ShellExecuteW failed to open URL"));
    }
    Ok(())
}

#[cfg(windows)]
#[async_trait::async_trait]
impl rustnative_core::SystemService for WindowsSystem {
    async fn open_url(&self, url: String) -> Result<(), rustnative_core::ServiceError> {
        self.open_with(url, launch).await
    }

    async fn notify(
        &self,
        title: String,
        body: String,
    ) -> Result<(), rustnative_core::ServiceError> {
        run_blocking(move || {
            notifications::notify(&title, &body).map_err(rustnative_core::ServiceError::new)
        })
        .await
    }
}

#[cfg(all(test, windows))]
mod tests {
    use rustnative_core::SystemService;

    use super::*;

    // Review A14. The scheme is this test's own, registered for this person
    // and removed again.
    #[test]
    fn a_url_the_policy_allows_reaches_the_program_registered_for_it() {
        struct Scheme(String);
        impl Drop for Scheme {
            fn drop(&mut self) {
                drop(reg(&["delete", &self.0, "/f"]));
            }
        }
        fn reg(arguments: &[&str]) -> std::io::Result<std::process::Output> {
            std::process::Command::new("reg.exe").args(arguments).output()
        }
        // Its handler is another process, which would inherit what another
        // test starts one with.
        let _exclusive = crate::native::harness::exclusive();
        let scheme = format!("rustnative-u42-{}", std::process::id());
        let made = std::env::temp_dir().join(&scheme);
        let key = Scheme(format!(r"HKCU\Software\Classes\{scheme}"));
        let command = format!("{}\\shell\\open\\command", key.0);
        let handler = format!("cmd.exe /d /c mkdir \"{}\"", made.display());
        for arguments in [
            ["add", &key.0, "/f", "/v", "URL Protocol"].as_slice(),
            &["add", &command, "/f", "/ve", "/d", &handler],
        ] {
            assert!(reg(arguments).unwrap().status.success(), "{arguments:?}");
        }
        let policy = rustnative_core::UrlPolicy::standard().allow_scheme(&scheme).unwrap();
        let system = WindowsSystem::default().with_url_policy(policy);
        let runtime = tokio::runtime::Builder::new_current_thread().build().expect("a runtime");
        let opened = runtime.block_on(system.open_url(format!("{scheme}:opened")));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !made.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        drop(key);
        opened.unwrap();
        std::fs::remove_dir(&made).expect("the handler ran");
    }

    // U45 review R14, as the terminal's.
    #[test]
    fn a_url_the_policy_allows_reaches_the_opener() {
        let runtime = tokio::runtime::Builder::new_current_thread().build().expect("a runtime");
        let system = WindowsSystem::default();
        for (url, reaches) in [
            ("https://example.com/a?b=c&d", true),
            ("mailto:someone@example.com", true),
            ("file:///C:/no-such-file", false),
        ] {
            let (open, opened) = std::sync::mpsc::channel();
            let answer = runtime.block_on(system.open_with(url.into(), move |url| {
                open.send(url.to_owned())
                    .map_err(|error| rustnative_core::ServiceError::new(error.to_string()))
            }));
            assert_eq!(answer.is_ok(), reaches, "{url}");
            let expected = reaches.then(|| url.to_owned());
            assert_eq!(opened.iter().collect::<Vec<_>>(), Vec::from_iter(expected), "{url}");
        }
        let failing = |_: &str| Err(rustnative_core::ServiceError::new("no handler"));
        let failed = runtime.block_on(system.open_with("https://example.com/".into(), failing));
        assert_eq!(failed, Err(rustnative_core::ServiceError::new("no handler")));
    }

    /// `ShellExecuteW` runs what it is given.
    #[test]
    fn a_url_the_policy_refuses_never_reaches_the_shell() {
        let runtime = tokio::runtime::Builder::new_current_thread().build().expect("a runtime");
        for url in [r"C:\Windows\System32\no-such-program.exe", "file:///C:/no-such-file", "x:y"] {
            let refused = runtime.block_on(WindowsSystem::default().open_url(url.into()));
            let error = refused.expect_err("a web address or a mail address only").to_string();
            assert!(!error.contains("ShellExecuteW"), "{url}: {error}");
        }
    }
}
