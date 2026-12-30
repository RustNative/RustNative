//! Signing a package with the SDK's `signtool`.
//!
//! A certificate's password never appears in a command line, where every
//! process of the same person, and anything that records process starts, can
//! read it. `signtool` takes one only as an argument (`/p`), so `rustnative`
//! does not give it one: `--password-env` names an environment variable, and
//! a protected `.pfx` is opened by a child process that reads the password
//! from that variable and puts the certificate in a certificate store made
//! for this one signing. `signtool` signs with it by its thumbprint, and the
//! store is removed with its key. If `rustnative` is killed in between, both
//! stay, the store as `rustnative-signing-<pid>` in the person's own registry
//! (`HKCU\Software\Microsoft\SystemCertificates`), until the next signing
//! with a password removes them: it looks for stores of that name whose
//! process is gone, and touches no other.
//!
//! A `.pfx` can carry the name its key had where it was exported, so a person
//! who signs with one may have that very key among their own. Only a key whose
//! file was not there before goes into the store, since what is in the store
//! is removed; with any other the signing is refused.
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

/// Begins every script here: the file Windows keeps a certificate's private
/// key in, or nothing if it is in none.
const KEY_FILE: &str = r#"
$ErrorActionPreference = 'Stop'
$keys = "$env:APPDATA\Microsoft\Crypto"
function Get-KeyFiles { if (Test-Path $keys) { Get-ChildItem $keys -Recurse -Force -File } }
function Get-KeyFile($certificate) {
    $key = [Security.Cryptography.X509Certificates.RSACertificateExtensions]::GetRSAPrivateKey($certificate)
    if (-not $key) {
        $key = [Security.Cryptography.X509Certificates.ECDsaCertificateExtensions]::GetECDsaPrivateKey($certificate)
    }
    $name = if ($key.Key) { $key.Key.UniqueName } else { $key.CspKeyContainerInfo.UniqueKeyContainerName }
    if ($name) {
        $name = Split-Path $name -Leaf
        Get-KeyFiles | Where-Object { $_.Name -eq $name } | ForEach-Object { $_.FullName }
    }
}
"#;

/// Opens the `.pfx` and puts it in the store; prints the thumbprint of the
/// certificate that has the key. Everything it is told, the password
/// included, comes from its environment. A certificate whose key was there
/// before, or whose key's place is not known, never gets into the store: a
/// word for [`refusal`] and its thumbprint are printed instead. What was there
/// is decided by the files of the keys, so a key counts whose certificate is
/// not installed.
const IMPORT: &str = r#"
$ns = 'System.Security.Cryptography.X509Certificates'
$password = [Environment]::GetEnvironmentVariable($env:RUSTNATIVE_SIGN_PASSWORD_ENV)
$flags = [Enum]::Parse([type]"$ns.X509KeyStorageFlags", 'UserKeySet,PersistKeySet')
$before = @(Get-KeyFiles | ForEach-Object { $_.FullName })
$all = New-Object "$ns.X509Certificate2Collection"
$all.Import($env:RUSTNATIVE_SIGN_CERTIFICATE, $password, $flags)
$store = New-Object "$ns.X509Store" $env:RUSTNATIVE_SIGN_STORE, 'CurrentUser'
$store.Open('ReadWrite')
$refused = $null
foreach ($certificate in $all) {
    if ($certificate.HasPrivateKey) {
        $file = @(Get-KeyFile $certificate)
        if ($file.Count -ne 1) {
            $refused = "unknown $($certificate.Thumbprint)"
            continue
        }
        if ($before -contains $file[0]) {
            $refused = "there $($certificate.Thumbprint)"
            continue
        }
    }
    $store.Add($certificate)
}
$store.Close()
if ($refused) { [Console]::Out.Write($refused); exit 1 }
$signer = $all | Where-Object { $_.HasPrivateKey } | Select-Object -First 1
if (-not $signer) { throw 'the certificate file holds no private key' }
[Console]::Out.Write($signer.Thumbprint)
"#;

/// Removes the store and the private keys of what is in it, and those of a
/// signing that was killed: a store with exactly our name whose process is
/// gone. Prints a line for each that stays, its name and why, and fails if it
/// is this signing's own.
///
/// The name is looked at again right before the removal: with an empty one
/// the paths would be those of all the person's stores.
///
/// `Remove-Item -DeleteKey` takes the certificate out of the store first and
/// removes the key after that. If the key stays, the certificate is put back:
/// nothing else says which key it is, to the person or to the next signing.
const REMOVE: &str = r#"
$stores = 'HKCU:\Software\Microsoft\SystemCertificates'
$ours = '^rustnative-signing-([0-9]{1,9})$'
$own = $env:RUSTNATIVE_SIGN_STORE
$killed = Get-ChildItem $stores -ErrorAction SilentlyContinue | ForEach-Object { $_.PSChildName } | Where-Object {
    $_ -cmatch $ours -and -not (Get-Process -Id $Matches[1] -ErrorAction SilentlyContinue)
}
$failed = $false
foreach ($name in @($own) + @($killed | Where-Object { $_ -ne $own })) {
    if ($name -cnotmatch $ours) { throw "'$name' is no store of a signing" }
    try {
        $path = "Cert:\CurrentUser\$name"
        if (Test-Path $path) {
            foreach ($certificate in @(Get-ChildItem $path)) {
                if (-not $certificate.HasPrivateKey) {
                    Remove-Item $certificate.PSPath
                    continue
                }
                try { Remove-Item $certificate.PSPath -DeleteKey } catch {
                    $why = $_
                    $store = New-Object 'System.Security.Cryptography.X509Certificates.X509Store' `
                        $name, 'CurrentUser'
                    $store.Open('ReadWrite')
                    $store.Add($certificate)
                    $store.Close()
                    throw $why
                }
            }
        }
        $held = "$stores\$name\Certificates"
        if ((Test-Path $held) -and (Get-ChildItem $held)) { throw 'it still holds a certificate' }
        if (Test-Path "$stores\$name") { Remove-Item "$stores\$name" -Recurse }
    } catch {
        [Console]::Out.WriteLine("$name " + ("$_" -replace '\s+', ' '))
        if ($name -eq $own) { $failed = $true }
    }
}
if ($failed) { exit 1 }
"#;

/// What a person is told when [`IMPORT`] refuses the certificate, if that is
/// what it `printed`.
fn refusal(printed: &str) -> Option<String> {
    match printed.split_once(' ')? {
        ("there", thumbprint) => Some(format!(
            "its key is among your own keys already, and removing it after the signing would \
             take it from you. Nothing of it was changed, and nothing is signed.\n\
             `rustnative` cannot sign with an installed certificate. If this one is installed, \
             `signtool` can: make the package without `--sign`, then run\n  \
             signtool sign /fd SHA256 /sha1 {thumbprint} <the package>\n\
             With a time stamp, add `/tr <server> /td SHA256` before the package."
        )),
        ("unknown", _) => Some(
            "it is not known where Windows put its key, so the key could not be removed after \
             the signing. Nothing is signed and nothing was removed: a key that Windows made for \
             this is still where it put it."
                .to_owned(),
        ),
        _ => None,
    }
}

/// What the stores made here are called, before the process's number.
const STORES: &str = "rustnative-signing-";

/// What a person is told of the `store` that stays with its key, and `why`.
fn stays(store: &str, why: &str) -> String {
    format!(
        "the certificate store {store} could not be removed, and the SIGNING KEY IS STILL IN IT, \
         without its password: {why}\n\
         The next signing with a password tries again. To remove both now, in PowerShell:\n  \
         Get-ChildItem Cert:\\CurrentUser\\{store} | Remove-Item -DeleteKey\n  \
         Remove-Item HKCU:\\Software\\Microsoft\\SystemCertificates\\{store} -Recurse"
    )
}

/// A certificate store that lives as long as this value.
struct TemporaryStore {
    name: String,
    thumbprint: String,
    closed: bool,
}

impl TemporaryStore {
    fn import(certificate: &Path, password_env: &str) -> Result<Self> {
        Self::named(format!("{STORES}{}", std::process::id()), certificate, password_env)
    }

    fn named(name: String, certificate: &Path, password_env: &str) -> Result<Self> {
        // Made first, so what a failed import leaves is removed too.
        let mut store = Self { name, thumbprint: String::new(), closed: false };
        // What killed signings left goes before the import: with the same
        // `.pfx` its key could be taken for the person's own. If that fails,
        // `close` tries again, and says so.
        let _ = store.remove();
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
            let said = String::from_utf8_lossy(&output.stderr);
            let why = refusal(&printed).unwrap_or_else(|| said.trim().to_owned());
            return Err(Error::Failed(format!("could not use {}: {why}", certificate.display())));
        }
        store.thumbprint = printed;
        Ok(store)
    }

    /// Windows PowerShell running `script`, about this store.
    fn script(&self, script: &str) -> Command {
        let mut command = Command::new("powershell.exe");
        command
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"])
            .arg(format!("{KEY_FILE}{script}"))
            .env("RUSTNATIVE_SIGN_STORE", &self.name);
        command
    }

    /// Removes the store with its key. If it stays, that is said here, since
    /// the rest of the command can fail too, and is what the command ends with.
    fn close(mut self) -> Option<Error> {
        self.closed = true;
        let said = self.remove()?;
        eprintln!("package: warning: {said}");
        Some(Error::Failed(format!("the package is finished and signed, but {said}")))
    }

    /// Removes this store, and says of those that killed signings left what
    /// stays; what is to be said of its own if that stays.
    fn remove(&self) -> Option<String> {
        let output = match self.script(REMOVE).output() {
            Ok(output) => output,
            Err(cause) => return Some(stays(&self.name, &cause.to_string())),
        };
        let mut own = None;
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let (store, why) = line.split_once(' ').unwrap_or((line, ""));
            if store == self.name {
                own = Some(stays(store, why));
            } else {
                eprintln!("package: warning: of an earlier signing, {}", stays(store, why));
            }
        }
        if output.status.success() {
            return None;
        }
        let why = String::from_utf8_lossy(&output.stderr);
        Some(own.unwrap_or_else(|| stays(&self.name, why.trim())))
    }
}

impl Drop for TemporaryStore {
    fn drop(&mut self) {
        if let Some(said) = (!self.closed).then(|| self.remove()).flatten() {
            eprintln!("package: warning: {said}");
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

/// Signs `package`. `Some` is what is wrong although it is signed: the
/// certificate's key could not be removed from the person's own keys.
///
/// # Errors
///
/// [`Error::Usage`] if the certificate or its password is missing,
/// [`Error::Failed`] if the password does not open it,
/// [`Error::ToolMissing`] if `signtool` is not installed, or
/// [`Error::ToolFailed`] with its own message — which is where a
/// certificate that does not match the publisher is reported.
pub fn sign(signtool: &Path, signing: &Signing, package: &Path) -> Result<Option<Error>> {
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
        return Ok(store.and_then(TemporaryStore::close));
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
    #[cfg(windows)]
    use std::ffi::OsStr;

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
        let store =
            TemporaryStore { name: "none".to_owned(), thumbprint: String::new(), closed: true };
        let command = store.script(IMPORT);
        assert!(command.get_args().all(|argument| argument != "hunter2"));
        assert!(IMPORT.contains("GetEnvironmentVariable($env:RUSTNATIVE_SIGN_PASSWORD_ENV)"));
        // What is in the store is removed with its key, so what was there
        // before is known before the import, and never gets in.
        let at = |part: &str| IMPORT.find(part).expect(part);
        assert!(at("$before = @(Get-KeyFiles") < at("$all.Import("));
        assert!(at("$before -contains $file[0]") < at("$store.Add($certificate)"));
        assert!(!IMPORT.contains("AddRange"));
    }

    // Found by reading (17b55f9f): one line of a warning, and `certmgr.msc`,
    // which does not remove the key.
    #[test]
    fn a_key_that_stays_is_named_with_the_way_to_remove_it() {
        let said = stays("rustnative-signing-7", "Access is denied.");
        assert!(said.contains("SIGNING KEY IS STILL IN IT") && said.contains("Access is denied."));
        for command in [
            r"Get-ChildItem Cert:\CurrentUser\rustnative-signing-7 | Remove-Item -DeleteKey",
            r"Remove-Item HKCU:\Software\Microsoft\SystemCertificates\rustnative-signing-7 -Recurse",
        ] {
            assert!(said.lines().any(|line| line.trim() == command), "{said}");
        }
        // Only what is certainly ours, by its whole name, and only when its
        // process is gone.
        assert!(REMOVE.contains(&format!("$ours = '^{STORES}([0-9]{{1,9}})$'\n")));
        assert!(REMOVE.contains("$_ -cmatch $ours -and -not (Get-Process"));
        // And again as the loop's first line, before a path is made of it.
        let (_, body) = REMOVE.split_once("foreach ($name in ").unwrap();
        let first = body.lines().nth(1).unwrap().trim();
        assert!(first.starts_with("if ($name -cnotmatch $ours) { throw "), "{first}");
    }

    // Found in review (5a6a85b4): possible, never seen, and older than the
    // removal of killed signings.
    #[test]
    fn a_key_that_was_there_is_refused_with_another_way_to_sign() {
        let thumbprint = "AB".repeat(20);
        let said = refusal(&format!("there {thumbprint}")).unwrap();
        assert!(said.contains("among your own keys already"), "{said}");
        assert!(said.contains("Nothing of it was changed, and nothing is signed."), "{said}");
        let command = format!("signtool sign /fd SHA256 /sha1 {thumbprint} <the package>");
        assert!(said.lines().any(|line| line.trim() == command), "{said}");
        let said = refusal("unknown AB").unwrap();
        assert!(said.contains("Nothing is signed and nothing was removed"), "{said}");
        // The thumbprint alone is what a certificate that is used prints.
        assert_eq!((refusal(&thumbprint), refusal("")), (None, None));
        for word in ["there", "unknown"] {
            assert!(IMPORT.contains(&format!("$refused = \"{word} $($certificate.Thumbprint)\"")));
        }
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

    /// What `reg.exe` does with the person's certificate store `name`.
    #[cfg(windows)]
    fn registry(what: &str, name: &str, more: &[&str]) -> bool {
        let key = format!(r"HKCU\Software\Microsoft\SystemCertificates\{name}");
        let output = Command::new("reg.exe").args([what, &key]).args(more).output().unwrap();
        output.status.success()
    }

    /// The store is named by the process, so one test at a time has it.
    #[cfg(windows)]
    static STORE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// What Windows PowerShell prints for `script`, about `store`.
    #[cfg(windows)]
    fn asked(store: &TemporaryStore, script: &str, more: &[(&str, &OsStr)]) -> String {
        let output = store.script(script).envs(more.iter().copied()).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// The file of the one private key in `store`, wherever Windows put it.
    #[cfg(windows)]
    fn key_file(store: &TemporaryStore) -> PathBuf {
        let script = r#"
Get-ChildItem "Cert:\CurrentUser\$env:RUSTNATIVE_SIGN_STORE" | Where-Object { $_.HasPrivateKey } |
    ForEach-Object { Get-KeyFile $_ }
"#;
        let file = PathBuf::from(asked(store, script, &[]));
        assert!(file.is_file(), "{}", file.display());
        file
    }

    // Found in review (5a6a85b4): a `.pfx` carries the name of its key, and
    // what Windows does with one that is there already is not documented. The
    // key, of either kind Windows has, stands for the one of a certificate
    // the person has installed and exported.
    #[cfg(windows)]
    #[test]
    fn a_signing_never_removes_a_key_that_was_there_before() {
        const OPEN: &str = r#"
$ns = 'System.Security.Cryptography'
function Open-Key {
    if ($env:RN_TEST_KIND -eq 'cng') {
        return New-Object "$ns.RSACng" ([Security.Cryptography.CngKey]::Open($env:RN_TEST_KEY))
    }
    $where = New-Object "$ns.CspParameters" 24, 'Microsoft Enhanced RSA and AES Cryptographic Provider', $env:RN_TEST_KEY
    $where.Flags = 'UseExistingKey'
    New-Object "$ns.RSACryptoServiceProvider" $where
}
"#;
        const MAKE: &str = r#"
if ($env:RN_TEST_KIND -eq 'cng') {
    $how = New-Object "$ns.CngKeyCreationParameters"
    $how.ExportPolicy = 'AllowExport,AllowPlaintextExport'
    $how.Parameters.Add((New-Object "$ns.CngProperty" 'Length', ([BitConverter]::GetBytes(2048)), 'None'))
    [void][Security.Cryptography.CngKey]::Create(
        (New-Object "$ns.CngAlgorithm" 'RSA'), $env:RN_TEST_KEY, $how)
} else {
    $where = New-Object "$ns.CspParameters" 24, 'Microsoft Enhanced RSA and AES Cryptographic Provider', $env:RN_TEST_KEY
    [void](New-Object "$ns.RSACryptoServiceProvider" 2048, $where).ExportParameters($false)
}
$request = New-Object "$ns.X509Certificates.CertificateRequest" 'CN=RustNative test', (Open-Key), 'SHA256', `
    ([Security.Cryptography.RSASignaturePadding]::Pkcs1)
$now = [DateTimeOffset]::UtcNow
$made = $request.CreateSelfSigned($now.AddDays(-1), $now.AddDays(1))
[IO.File]::WriteAllBytes($env:RN_TEST_PFX, $made.Export('Pfx', $env:Path))
"#;
        const STILL_SIGNS: &str = r"
$signed = (Open-Key).SignData([byte[]](1, 2, 3), [Security.Cryptography.HashAlgorithmName]::SHA256, `
    [Security.Cryptography.RSASignaturePadding]::Pkcs1)
[Console]::Out.Write($signed.Length)
";
        const NAME: &str = r#"
Get-ChildItem "Cert:\CurrentUser\$env:RUSTNATIVE_SIGN_STORE" | ForEach-Object {
    $key = [Security.Cryptography.X509Certificates.RSACertificateExtensions]::GetRSAPrivateKey($_)
    if ($key.Key) { $key.Key.KeyName } else { $key.CspKeyContainerInfo.KeyContainerName }
}
"#;
        const DISCARD: &str = r"
$key = Open-Key
if ($env:RN_TEST_KIND -eq 'cng') { $key.Key.Delete() } else { $key.PersistKeyInCsp = $false; $key.Clear() }
";
        let _one = STORE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let nobody =
            TemporaryStore { name: "none".to_owned(), thumbprint: String::new(), closed: true };
        for kind in ["cng", "csp"] {
            let name = format!("rustnative-test-{kind}-{}", std::process::id());
            let certificate = std::env::temp_dir().join(format!("{name}.pfx"));
            let about: [(&str, &OsStr); 3] = [
                ("RN_TEST_KIND", kind.as_ref()),
                ("RN_TEST_KEY", name.as_ref()),
                ("RN_TEST_PFX", certificate.as_ref()),
            ];
            asked(&nobody, &format!("{OPEN}{MAKE}"), &about);
            // Either is right: a key of its own, or a refusal.
            let left = match TemporaryStore::import(&certificate, "Path") {
                Ok(store) => {
                    eprintln!("{kind}: Windows made another key");
                    store.close()
                }
                Err(refused) => {
                    eprintln!("{kind}: {refused}");
                    assert!(refused.to_string().contains("among your own keys already"));
                    None
                }
            };
            let signed = nobody.script(&format!("{OPEN}{STILL_SIGNS}")).envs(about).output();
            // Fails if the key is gone, which is said below.
            nobody.script(&format!("{OPEN}{DISCARD}")).envs(about).output().unwrap();
            // Whether the file carries the key's name at all: if this is
            // another, the answer above is to no question.
            let again = TemporaryStore::import(&certificate, "Path").map(|store| {
                let named = asked(&store, NAME, &[]);
                eprintln!("{kind}: with no such key there, the key is called {named}");
                store.close()
            });
            std::fs::remove_file(&certificate).unwrap();
            assert_eq!(String::from_utf8_lossy(&signed.unwrap().stdout), "256", "{kind}: the key");
            assert!(left.is_none(), "{left:?}");
            assert!(again.as_ref().is_ok_and(Option::is_none), "{again:?}");
        }
    }

    // L10-F5, with a certificate made here, whose password is `Path`'s
    // value: a variable every process has, so none has to be set.
    #[cfg(windows)]
    #[test]
    fn a_protected_certificate_signs_and_leaves_no_key_behind() {
        let toolchain = crate::toolchain::windows_sdk::WindowsToolchain::detect();
        let found = toolchain.tool("signtool").and_then(|tool| tool.path.clone());
        let Some(signtool) = crate::package::linux::found_or_skip(found, "signtool") else {
            return;
        };
        let _one = STORE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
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

        // Found by reading (17b55f9f): of a signing that was killed, the store
        // and the key stayed for good.
        let mut gone = Command::new("cmd.exe").args(["/c", "exit"]).spawn().unwrap();
        gone.wait().unwrap();
        let name = format!("{STORES}{}", gone.id());
        drop(gone);
        let killed = TemporaryStore::named(name.clone(), &certificate, "Path").unwrap();
        let killed_key = key_file(&killed);
        std::mem::forget(killed);
        // Another's name, and a process that is always there.
        let others = [format!("{name}x"), format!("{STORES}4")];
        for other in &others {
            assert!(registry("add", other, &["/f"]));
        }
        let own = TemporaryStore::import(&certificate, "Path").unwrap();
        let kept = others.each_ref().map(|other| registry("query", other, &[]));
        for other in &others {
            registry("delete", other, &["/f"]);
        }
        assert_eq!(kept, [true, true], "no other's store is touched");
        assert!(!registry("query", &name, &[]) && !killed_key.exists(), "a killed signing's");

        // A certificate that is put back, as when its key could not be
        // removed, still leads to the key.
        let (own_name, own_key) = (own.name.clone(), key_file(&own));
        asked(
            &own,
            r#"
$certificate = Get-ChildItem "Cert:\CurrentUser\$env:RUSTNATIVE_SIGN_STORE"
Remove-Item $certificate.PSPath
$store = New-Object 'System.Security.Cryptography.X509Certificates.X509Store' `
    $env:RUSTNATIVE_SIGN_STORE, 'CurrentUser'
$store.Open('ReadWrite')
$store.Add($certificate)
$store.Close()
"#,
            &[],
        );
        assert_eq!(key_file(&own), own_key);
        let left = own.close();
        assert!(left.is_none(), "{left:?}");
        assert!(!registry("query", &own_name, &[]) && !own_key.exists(), "its own");

        let before = std::fs::metadata(&program).unwrap().len();
        let signing = Signing {
            certificate: certificate.clone(),
            password_env: Some("Path".to_owned()),
            timestamp: None,
        };
        assert!(sign(&signtool, &signing, &program).unwrap().is_none());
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
        assert!(!registry("query", &own_name, &[]), "the store was left behind");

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
