//! Signing a package with the SDK's `signtool`.
//!
//! A certificate's password never appears in a command line, where every
//! process of the same person, and anything that records process starts, can
//! read it. `signtool` takes one only as an argument (`/p`), so `rustnative`
//! does not give it one: `--password-env` names an environment variable, and
//! a protected `.pfx` is opened by a child process that reads the password
//! from that variable and puts the certificate in a certificate store made
//! for this one signing. `signtool` signs with it by its thumbprint, and the
//! store is removed with its key. If `rustnative` is killed in between, the
//! store stays, named `rustnative-signing-<pid>`, in the person's own
//! registry (`HKCU\Software\Microsoft\SystemCertificates`).
//!
//! The certificate's subject has to match the package's `Publisher`.
//! `rustnative` checks what it can see — that the publisher is an X.500 name at all
//! — and lets `signtool` make the real comparison against the certificate,
//! which it does and reports precisely; a package signed by a mismatched
//! certificate would install nowhere, so failing here is the point.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::{Error, Result};

/// How a package is to be signed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signing {
    /// The `.pfx` certificate file.
    pub certificate: PathBuf,
    /// The environment variable holding its password, if it has one.
    pub password_env: Option<String>,
    /// The time stamp server (RFC 3161) that `signtool` asks to stamp the
    /// signature, if one is named. There is no default: the request goes to
    /// whoever runs that server.
    pub timestamp: Option<String>,
}

impl Signing {
    /// What the person has to know of a signature with no time stamp.
    fn ends_with_the_certificate(&self) -> Option<&'static str> {
        self.timestamp.is_none().then_some(
            "package: the signature has no time stamp, so it ends with the certificate: Windows \
             does not install the package after that day. `--timestamp URL` names a server that \
             stamps it.",
        )
    }
}

/// The certificate `signtool` is to sign with.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Certificate<'a> {
    /// A `.pfx` with no password.
    File(&'a Path),
    /// One in a store of the person's, by its thumbprint.
    Store { store: &'a str, thumbprint: &'a str },
}

/// The `signtool sign` arguments for `package`, stamped by the server
/// `timestamp` if there is one.
fn arguments(
    certificate: &Certificate<'_>,
    timestamp: Option<&str>,
    package: &Path,
) -> Vec<OsString> {
    // SHA-256: SHA-1 signatures are not accepted by Windows for MSIX.
    let mut arguments = ["sign", "/fd", "SHA256"].map(OsString::from).to_vec();
    match certificate {
        Certificate::File(path) => {
            arguments.extend([OsString::from("/f"), path.as_os_str().to_owned()]);
        }
        Certificate::Store { store, thumbprint } => {
            arguments.extend(["/s", *store, "/sha1", *thumbprint].map(OsString::from));
        }
    }
    if let Some(server) = timestamp {
        // `/td` is the stamp's own digest, SHA-1 if it is not given.
        arguments.extend(["/tr", server, "/td", "SHA256"].map(OsString::from));
    }
    arguments.push(package.as_os_str().to_owned());
    arguments
}

/// Checks that the certificate and its password are there, and that the
/// time stamp server is an address, before anything is run with them.
pub(super) fn check(signing: &Signing) -> Result<()> {
    if let Some(server) = &signing.timestamp {
        let address = server.strip_prefix("http://").or_else(|| server.strip_prefix("https://"));
        if address.is_none_or(|host| host.is_empty() || host.starts_with('/')) {
            return Err(Error::Usage(format!(
                "--timestamp takes the address of a server, `http://…` or `https://…`, not \
                 `{server}`"
            )));
        }
    }
    if !signing.certificate.is_file() {
        return Err(Error::Usage(format!(
            "{} is not a certificate file",
            signing.certificate.display()
        )));
    }
    match &signing.password_env {
        Some(variable) if std::env::var_os(variable).is_none() => {
            Err(Error::Usage(format!("the environment variable {variable} is not set")))
        }
        _ => Ok(()),
    }
}

/// Opens the `.pfx` and puts it in the store; prints the thumbprint of the
/// certificate that has the key. Everything it is told, the password
/// included, comes from its environment.
const IMPORT: &str = r#"
$ErrorActionPreference = 'Stop'
$ns = 'System.Security.Cryptography.X509Certificates'
$password = [Environment]::GetEnvironmentVariable($env:RUSTNATIVE_SIGN_PASSWORD_ENV)
$flags = [Enum]::Parse([type]"$ns.X509KeyStorageFlags", 'UserKeySet,PersistKeySet')
$all = New-Object "$ns.X509Certificate2Collection"
$all.Import($env:RUSTNATIVE_SIGN_CERTIFICATE, $password, $flags)
$store = New-Object "$ns.X509Store" $env:RUSTNATIVE_SIGN_STORE, 'CurrentUser'
$store.Open('ReadWrite')
$store.AddRange($all)
$store.Close()
$signer = $all | Where-Object { $_.HasPrivateKey } | Select-Object -First 1
if (-not $signer) { throw 'the certificate file holds no private key' }
[Console]::Out.Write($signer.Thumbprint)
"#;

/// Removes the store, and the private keys of what is in it.
const REMOVE: &str = r#"
$ErrorActionPreference = 'Stop'
$name = $env:RUSTNATIVE_SIGN_STORE
$path = "Cert:\CurrentUser\$name"
if (Test-Path $path) {
    Get-ChildItem $path | ForEach-Object {
        if ($_.HasPrivateKey) { Remove-Item $_.PSPath -DeleteKey } else { Remove-Item $_.PSPath }
    }
}
$key = "HKCU:\Software\Microsoft\SystemCertificates\$name"
if (Test-Path $key) { Remove-Item $key -Recurse }
"#;

/// A certificate store that lives as long as this value.
struct TemporaryStore {
    name: String,
    thumbprint: String,
}

impl TemporaryStore {
    fn import(certificate: &Path, password_env: &str) -> Result<Self> {
        let name = format!("rustnative-signing-{}", std::process::id());
        // Made first, so what a failed import leaves is removed too.
        let mut store = Self { name, thumbprint: String::new() };
        let mut command = store.script(IMPORT);
        command
            .env(
                "RUSTNATIVE_SIGN_CERTIFICATE",
                std::path::absolute(certificate).map_err(|cause| Error::Io {
                    what: format!("find {}", certificate.display()),
                    cause,
                })?,
            )
            .env("RUSTNATIVE_SIGN_PASSWORD_ENV", password_env);
        let output = command.output().map_err(|cause| {
            crate::toolchain::start_error("powershell", "it is part of Windows", &command, cause)
        })?;
        let printed = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let is_thumbprint =
            printed.len() == 40 && printed.bytes().all(|byte| byte.is_ascii_hexdigit());
        if !output.status.success() || !is_thumbprint {
            return Err(Error::Failed(format!(
                "could not open {}: {}",
                certificate.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        store.thumbprint = printed;
        Ok(store)
    }

    /// Windows PowerShell running `script`, about this store.
    fn script(&self, script: &str) -> Command {
        let mut command = Command::new("powershell.exe");
        command
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", script])
            .env("RUSTNATIVE_SIGN_STORE", &self.name);
        command
    }
}

impl Drop for TemporaryStore {
    fn drop(&mut self) {
        let removed = self.script(REMOVE).output();
        if !removed.is_ok_and(|output| output.status.success()) {
            eprintln!(
                "package: warning: could not remove the certificate store {}, which holds the \
                 signing key: remove it with `certmgr.msc`",
                self.name
            );
        }
    }
}

/// Checks what can be checked before `signtool` is called: that the
/// package declares a publisher, and that it is an X.500 name.
///
/// # Errors
///
/// [`Error::Usage`] naming what is wrong.
pub fn check_publisher(publisher: Option<&str>) -> Result<()> {
    let Some(publisher) = publisher else {
        return Err(Error::Usage(
            "app.publisher is not set in rustnative.toml, and a signed package needs one that matches \
             the certificate's subject"
                .to_owned(),
        ));
    };
    if !publisher.split(',').map(str::trim).any(|part| part.starts_with("CN=")) {
        return Err(Error::Usage(format!(
            "app.publisher must be an X.500 name with a CN, like `CN=Example Ltd`, not `{publisher}`"
        )));
    }
    Ok(())
}

/// Signs `package`.
///
/// # Errors
///
/// [`Error::Usage`] if the certificate or its password is missing,
/// [`Error::Failed`] if the password does not open it,
/// [`Error::ToolMissing`] if `signtool` is not installed, or
/// [`Error::ToolFailed`] with its own message — which is where a
/// certificate that does not match the publisher is reported.
pub fn sign(signtool: &Path, signing: &Signing, package: &Path) -> Result<()> {
    check(signing)?;
    let store = signing
        .password_env
        .as_deref()
        .map(|variable| TemporaryStore::import(&signing.certificate, variable))
        .transpose()?;
    let certificate = store.as_ref().map_or(Certificate::File(&signing.certificate), |store| {
        Certificate::Store { store: &store.name, thumbprint: &store.thumbprint }
    });
    let mut command = Command::new(signtool);
    command.args(arguments(&certificate, signing.timestamp.as_deref(), package));
    if let Some(variable) = &signing.password_env {
        command.env_remove(variable);
    }
    let output = command.output().map_err(|cause| {
        crate::toolchain::start_error("signtool", "install the Windows SDK", &command, cause)
    })?;
    if output.status.success() {
        if let Some(line) = signing.ends_with_the_certificate() {
            eprintln!("{line}");
        }
        return Ok(());
    }
    // `signtool`'s own message says exactly what went wrong (a wrong
    // password, a subject that does not match the publisher); passing it
    // through is more useful than anything this could say instead.
    eprintln!("{}", String::from_utf8_lossy(&output.stdout).trim());
    eprintln!("{}", String::from_utf8_lossy(&output.stderr).trim());
    Err(Error::ToolFailed { tool: "signtool", code: output.status.code() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn certificate(test: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("rustnative-sign-{test}-{}.pfx", std::process::id()));
        std::fs::write(&path, b"not a real certificate").expect("a scratch file");
        path
    }

    // L10-F5: `signtool` was given `/p <password>`.
    #[test]
    fn the_arguments_ask_for_a_sha256_signature_and_never_hold_a_password() {
        let package = Path::new("demo.msix");
        let text = |certificate: &Certificate<'_>| -> Vec<String> {
            let arguments = arguments(certificate, None, package);
            arguments.into_iter().map(|argument| argument.into_string().unwrap()).collect()
        };
        assert_eq!(
            text(&Certificate::File(Path::new("demo.pfx"))),
            ["sign", "/fd", "SHA256", "/f", "demo.pfx", "demo.msix"]
        );
        assert_eq!(
            text(&Certificate::Store { store: "one", thumbprint: "AB" }),
            ["sign", "/fd", "SHA256", "/s", "one", "/sha1", "AB", "demo.msix"]
        );
        // The child that does read it is told only where.
        let store = TemporaryStore { name: "none".to_owned(), thumbprint: String::new() };
        let command = store.script(IMPORT);
        assert!(command.get_args().all(|argument| argument != "hunter2"));
        assert!(IMPORT.contains("GetEnvironmentVariable($env:RUSTNATIVE_SIGN_PASSWORD_ENV)"));
        std::mem::forget(store);
    }

    #[test]
    fn an_unset_password_variable_is_reported_before_anything_runs() {
        let certificate = certificate("unset-password");
        let signing = Signing {
            certificate: certificate.clone(),
            password_env: Some("RUSTNATIVE_TEST_NO_SUCH_VARIABLE".to_owned()),
            timestamp: None,
        };
        let error = check(&signing).expect_err("refused");
        assert!(error.to_string().contains("RUSTNATIVE_TEST_NO_SUCH_VARIABLE"), "{error}");
        std::fs::remove_file(certificate).ok();
    }

    // Found in the review of packaging, 12: a package signed in time could
    // not be installed any more once its certificate had expired.
    #[test]
    fn a_server_stamps_the_signature_only_when_it_is_named() {
        let certificate = Certificate::File(Path::new("demo.pfx"));
        let with = |server| arguments(&certificate, server, Path::new("demo.msix"));
        assert_eq!(
            with(Some("http://stamps.invalid/rfc3161")),
            [
                "sign",
                "/fd",
                "SHA256",
                "/f",
                "demo.pfx",
                "/tr",
                "http://stamps.invalid/rfc3161",
                "/td",
                "SHA256",
                "demo.msix"
            ]
        );
        assert!(!with(None).iter().any(|argument| argument == "/tr"), "nobody is asked");

        let file = self::certificate("stamp");
        let signing = |server: Option<&str>| Signing {
            certificate: file.clone(),
            password_env: None,
            timestamp: server.map(str::to_owned),
        };
        let line = signing(None).ends_with_the_certificate().expect("it is said");
        assert!(line.contains("ends with the certificate") && line.contains("--timestamp"));
        assert_eq!(signing(Some("http://stamps.invalid")).ends_with_the_certificate(), None);
        // What is no server's address is refused before anything runs.
        for server in ["http://stamps.invalid", "https://stamps.invalid/a"] {
            check(&signing(Some(server))).unwrap();
        }
        for server in ["", "stamps.invalid", "/t", "http://", "http:///path", "file:///c"] {
            let error = check(&signing(Some(server))).expect_err(server);
            assert!(error.to_string().contains("--timestamp"), "{error}");
        }
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn a_missing_certificate_is_refused() {
        let signing = Signing {
            certificate: PathBuf::from("no-such-file.pfx"),
            password_env: None,
            timestamp: None,
        };
        assert!(check(&signing).is_err());
    }

    // L10-F5, with a certificate made here, whose password is `Path`'s
    // value: a variable every process has, so none has to be set.
    #[cfg(windows)]
    #[test]
    fn a_protected_certificate_signs_and_leaves_no_store_behind() {
        let toolchain = crate::toolchain::windows_sdk::WindowsToolchain::detect();
        let found = toolchain.tool("signtool").and_then(|tool| tool.path.clone());
        let Some(signtool) = crate::package::linux::found_or_skip(found, "signtool") else {
            return;
        };
        let folder = std::env::temp_dir().join(format!("rustnative-sign-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let (certificate, program) = (folder.join("made here.pfx"), folder.join("program.exe"));
        std::fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
        let made = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command"])
            .arg(
                "$ErrorActionPreference = 'Stop'; \
                 $ns = 'System.Security.Cryptography'; \
                 $key = New-Object \"$ns.RSACng\" 2048; \
                 $request = New-Object \"$ns.X509Certificates.CertificateRequest\" \
                     'CN=RustNative test', $key, 'SHA256', \
                     ([Security.Cryptography.RSASignaturePadding]::Pkcs1); \
                 $oids = New-Object \"$ns.OidCollection\"; \
                 [void]$oids.Add((New-Object \"$ns.Oid\" '1.3.6.1.5.5.7.3.3')); \
                 $request.CertificateExtensions.Add((New-Object \
                     \"$ns.X509Certificates.X509EnhancedKeyUsageExtension\" $oids, $true)); \
                 $now = [DateTimeOffset]::UtcNow; \
                 $made = $request.CreateSelfSigned($now.AddDays(-1), $now.AddDays(1)); \
                 [IO.File]::WriteAllBytes($env:RN_TEST_PFX, $made.Export('Pfx', $env:Path))",
            )
            .env("RN_TEST_PFX", &certificate)
            .output()
            .unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));

        let before = std::fs::metadata(&program).unwrap().len();
        let signing = Signing {
            certificate: certificate.clone(),
            password_env: Some("Path".to_owned()),
            timestamp: None,
        };
        sign(&signtool, &signing, &program).unwrap();
        assert!(std::fs::metadata(&program).unwrap().len() > before, "a signature was added");
        // Task 9.2: Windows finds one thing wrong with it, that nobody
        // trusts a certificate made a moment ago. A digest that did not
        // match would be reported first.
        let verified =
            Command::new(&signtool).args(["verify", "/pa"]).arg(&program).output().unwrap();
        // It breaks its lines, and indents them, where it likes.
        let said = String::from_utf8_lossy(&verified.stderr);
        let said = said.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(said.contains("root certificate which is not trusted"), "{said}");
        let name = format!("rustnative-signing-{}", std::process::id());
        let left = Command::new("reg.exe")
            .arg("query")
            .arg(format!(r"HKCU\Software\Microsoft\SystemCertificates\{name}"))
            .output()
            .unwrap();
        assert!(!left.status.success(), "the store was left behind");

        // The wrong password is reported, and leaves nothing either.
        let wrong =
            Signing { certificate, password_env: Some("SystemRoot".to_owned()), timestamp: None };
        assert!(matches!(sign(&signtool, &wrong, &program), Err(Error::Failed(_))));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_publisher_must_be_an_x500_name() {
        check_publisher(Some("CN=Example Ltd, O=Example")).expect("valid");
        check_publisher(Some("O=Example, CN=Example Ltd")).expect("order does not matter");
        assert!(check_publisher(None).is_err());
        let error = check_publisher(Some("Example Ltd")).expect_err("refused");
        assert!(error.to_string().contains("CN="), "{error}");
    }
}
