//! The signing tests that only Windows can run. They make keys and
//! certificate stores among those of the person who runs them.
//!
//! So they run only where [`MAY`] says that they may, which is CI, on a machine
//! that is thrown away; elsewhere they are ignored, or fail before they make
//! anything. And each does its work in a process of its own, and [`Cleaner`], which is
//! there before that process is, takes away what it left, however it ended.
//! Every name is chosen before, and nothing with another name is touched. Two
//! things it cannot do: clean when its own process is killed, and find the key
//! of an import that ended before the certificate was in a store, since
//! Windows chose that name and nobody was told.

use std::ffi::OsStr;

use super::*;

/// Set to `1` where the tests may make keys and stores.
const MAY: &str = "RUSTNATIVE_SIGNING_TESTS";
/// What [`Names`] are made of. Set in the process that does the work, with
/// what follows; the tests' own process has none of it.
const NUMBER: &str = "RUSTNATIVE_TEST_SIGN_NUMBER";
/// The password of the certificates made here, and one that is not. Short:
/// Windows makes no `.pfx` with one of more than 255 characters.
const PASSWORD: &str = "RUSTNATIVE_TEST_SIGN_PASSWORD";
const WRONG: &str = "RUSTNATIVE_TEST_SIGN_WRONG";
/// Set where the work is to stop half way.
const STOPS: &str = "RUSTNATIVE_TEST_SIGN_STOPS";

/// What a test makes, by name.
struct Names {
    /// The number of a process that is gone.
    process: String,
    /// When that was, so that no key and no folder has had the name before.
    time: String,
}

impl Names {
    /// Those the process that does the work was given.
    fn told() -> Option<Self> {
        let told = std::env::var(NUMBER).ok()?;
        let (process, time) = told.split_once('-').unwrap();
        Some(Self { process: process.to_owned(), time: time.to_owned() })
    }

    /// The store of a signing that was killed.
    fn killed(&self) -> String {
        format!("{STORES}{}", self.process)
    }

    /// Another's name, and that of a process that is always there.
    fn others(&self) -> [String; 2] {
        [format!("{STORES}{}x", self.process), format!("{STORES}4")]
    }

    /// A key like one of the person's own, of either kind Windows has.
    fn key(&self, kind: &str) -> String {
        format!("rustnative-test-{kind}-{}-{}", self.process, self.time)
    }

    fn folder(&self) -> PathBuf {
        std::env::temp_dir().join(self.key("folder"))
    }
}

/// Removes what a test made and did not remove itself.
struct Cleaner {
    names: Names,
    /// The process that does the work, whose own store has its number.
    worker: Option<u32>,
}

impl Cleaner {
    /// Before anything is made. Fails if a store has one of the names.
    fn new() -> Self {
        let mut gone = Command::new("cmd.exe").args(["/c", "exit"]).spawn().unwrap();
        gone.wait().unwrap();
        let time = std::time::UNIX_EPOCH.elapsed().unwrap().as_millis().to_string();
        let names = Names { process: gone.id().to_string(), time };
        let there = names.others().into_iter().chain([names.killed()]);
        let there: Vec<_> = there.filter(|name| registry("query", name, &[])).collect();
        assert!(there.is_empty(), "not made here: {there:?}");
        Self { names, worker: None }
    }

    /// A line for each thing that was still there: that it was removed, or
    /// its name and why it stays.
    fn clean(&self) -> Vec<String> {
        let mut stores = vec![self.names.killed()];
        stores.extend(self.names.others());
        stores.extend(self.worker.map(|worker| format!("{STORES}{worker}")));
        let (stores, keys) = (stores.join(";"), ["cng", "csp"].map(|kind| self.names.key(kind)));
        let output = powershell(CLEAN)
            .envs([("RN_TEST_STORES", &stores), ("RN_TEST_KEYS", &keys.join(";"))])
            .output();
        let mut lines = Vec::new();
        match output {
            Ok(output) => {
                let said = String::from_utf8_lossy(&output.stdout);
                lines.extend(once(&said));
                if !output.status.success() {
                    let why = String::from_utf8_lossy(&output.stderr);
                    lines.push(format!("STAYS: perhaps some of {stores} and {keys:?}, {why}"));
                }
            }
            Err(why) => lines.push(format!("STAYS: perhaps {stores} and {keys:?}, {why}")),
        }
        let folder = self.names.folder();
        if folder.exists() {
            lines.push(match std::fs::remove_dir_all(&folder) {
                Ok(()) => format!("removed the folder {}", folder.display()),
                Err(why) => format!("STAYS: the folder {}, {why}", folder.display()),
            });
        }
        lines
    }
}

/// Removes the stores and the keys it is told, with nothing of what the
/// signing removes its own with. The names are looked at again: with an empty
/// one the path would be that of all the person's stores.
const CLEAN: &str = r#"
$ErrorActionPreference = 'Stop'
$ns = 'System.Security.Cryptography'
function Say($what) { [Console]::Out.WriteLine(($what -replace '\s+', ' ')) }
function Remove-Key($key) {
    if ($key.Key) { $key.Key.Delete() } else { $key.PersistKeyInCsp = $false; $key.Clear() }
}
foreach ($name in $env:RN_TEST_STORES -split ';') {
    if ($name -cnotmatch '^rustnative-signing-[0-9]+x?$') { throw "'$name' is no store of a test" }
    $place = "HKCU:\Software\Microsoft\SystemCertificates\$name"
    if (-not (Test-Path $place)) { continue }
    try {
        if (Test-Path "Cert:\CurrentUser\$name") {
            foreach ($certificate in @(Get-ChildItem "Cert:\CurrentUser\$name")) {
                if ($certificate.HasPrivateKey) {
                    Remove-Key ([Security.Cryptography.X509Certificates.RSACertificateExtensions]::GetRSAPrivateKey($certificate))
                }
                Remove-Item $certificate.PSPath
            }
        }
        Remove-Item $place -Recurse
        Say "removed the store $name"
    } catch { Say "STAYS: the store $name, $_" }
}
foreach ($name in $env:RN_TEST_KEYS -split ';') {
    if ($name -cnotmatch '^rustnative-test-[a-z]+-[0-9]+-[0-9]+$') { throw "'$name' is no key of a test" }
    try {
        if ([Security.Cryptography.CngKey]::Exists($name)) {
            [Security.Cryptography.CngKey]::Open($name).Delete()
            Say "removed the key $name"
        }
        $where = New-Object "$ns.CspParameters" 24, 'Microsoft Enhanced RSA and AES Cryptographic Provider', $name
        $where.Flags = 'UseExistingKey'
        try { $key = New-Object "$ns.RSACryptoServiceProvider" $where } catch {
            # NTE_BAD_KEYSET, 0x80090016: there is no such key.
            if ($_.Exception.GetBaseException().HResult -eq -2146893802) { continue }
            throw
        }
        Remove-Key $key
        Say "removed the key $name"
    } catch { Say "STAYS: the key $name, $_" }
}
exit 0
"#;

/// The lines of `said`, each once: a key of the older kind is found in both
/// ways, and named twice.
fn once(said: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for line in said.lines() {
        if !lines.iter().any(|before| before == line) {
            lines.push(line.to_owned());
        }
    }
    lines
}

impl Drop for Cleaner {
    fn drop(&mut self) {
        for line in self.clean() {
            eprintln!("cleaned after a test: {line}");
        }
    }
}

/// Windows PowerShell running `script`.
fn powershell(script: &str) -> Command {
    let mut command = Command::new("powershell.exe");
    command.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", script]);
    command.env_remove("PSModulePath");
    command
}

/// What `reg.exe` does with the person's certificate store `name`.
fn registry(what: &str, name: &str, more: &[&str]) -> bool {
    let key = format!(r"HKCU\Software\Microsoft\SystemCertificates\{name}");
    let output = Command::new("reg.exe").args([what, &key]).args(more).output().unwrap();
    output.status.success()
}

/// One test at a time: each removes what killed signings left, and the names
/// of some stores are the same in all.
fn alone() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Runs `test` in a process of its own: whether it passed there, and what
/// it left.
fn apart(test: &str, stops: bool) -> (bool, Vec<String>) {
    let may = std::env::var(MAY).is_ok_and(|may| may == "1");
    assert!(
        may,
        "{MAY} is not 1: the signing tests make signing keys and certificate stores in the \
         profile of whoever runs them, and remove them again. Set it on a machine that is \
         thrown away."
    );
    let _one = alone();
    let mut cleaner = Cleaner::new();
    let mut worker = Command::new(std::env::current_exe().unwrap());
    worker
        .args(["--exact", &format!("package::sign::windows_tests::{test}"), "--nocapture"])
        .arg("--include-ignored")
        .env(NUMBER, format!("{}-{}", cleaner.names.process, cleaner.names.time))
        .envs([(PASSWORD, "made for one test"), (WRONG, "another")])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if stops {
        worker.env(STOPS, "1");
    }
    let worker = worker.spawn().unwrap();
    let number = worker.id();
    // A signing that was killed can have had this number, and its store is
    // for the next signing to remove. The worker makes none this soon.
    if !registry("query", &format!("{STORES}{number}"), &[]) {
        cleaner.worker = Some(number);
    }
    let (tell, told) = std::sync::mpsc::channel();
    std::thread::spawn(move || tell.send(worker.wait_with_output()));
    let output = told.recv_timeout(std::time::Duration::from_secs(300)).unwrap_or_else(|_| {
        // With what it started, which could make more after the cleaning.
        let mut kill = Command::new("taskkill.exe");
        kill.args(["/t", "/f", "/pid", &number.to_string()]).status().unwrap();
        told.recv().unwrap()
    });
    let output = output.unwrap();
    let said = String::from_utf8_lossy(&output.stdout);
    eprintln!("{said}{}", String::from_utf8_lossy(&output.stderr));
    let mut left = cleaner.clean();
    // What it removed is gone.
    left.extend(cleaner.clean().iter().map(|line| format!("STAYS: found again, {line}")));
    std::mem::forget(cleaner);
    eprintln!("{test} left: {left:#?}");
    (output.status.success() && said.contains("1 passed"), left)
}

/// `test` passes in a process of its own, and leaves nothing.
fn passes(test: &str) {
    let (passed, left) = apart(test, false);
    assert!(passed, "{test}");
    assert!(left.is_empty(), "{left:?}");
}

fn stop_if_asked() {
    assert!(std::env::var_os(STOPS).is_none(), "stopped half way, as asked");
}

/// What Windows PowerShell prints for `script`, about `store`.
fn asked(store: &TemporaryStore, script: &str, more: &[(&str, &OsStr)]) -> String {
    let output = store.script(script).envs(more.iter().copied()).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// The file of the one private key in `store`, wherever Windows put it. The
/// person's folder is left out of what is printed, since their name may have
/// letters that the console's code page has not.
const KEY_IN_STORE: &str = r#"
Get-ChildItem "Cert:\CurrentUser\$env:RUSTNATIVE_SIGN_STORE" | Where-Object { $_.HasPrivateKey } |
    ForEach-Object { [Console]::Out.Write((Get-KeyFile $_).Substring($env:APPDATA.Length + 1)) }
"#;

fn key_file(store: &TemporaryStore) -> PathBuf {
    let within = asked(store, KEY_IN_STORE, &[]);
    let file = Path::new(&std::env::var_os("APPDATA").unwrap()).join(within);
    assert!(file.is_file(), "{}", file.display());
    file
}

/// Makes `$made`, a certificate of the key `$key` that may sign programs,
/// and `$pfx`, the two in a file's bytes.
const CERTIFICATE: &str = r#"
$request = New-Object "$ns.X509Certificates.CertificateRequest" 'CN=RustNative test', $key, 'SHA256', `
    ([Security.Cryptography.RSASignaturePadding]::Pkcs1)
$oids = New-Object "$ns.OidCollection"
[void]$oids.Add((New-Object "$ns.Oid" '1.3.6.1.5.5.7.3.3'))
$request.CertificateExtensions.Add(
    (New-Object "$ns.X509Certificates.X509EnhancedKeyUsageExtension" $oids, $true))
$now = [DateTimeOffset]::UtcNow
$made = $request.CreateSelfSigned($now.AddDays(-1), $now.AddDays(1))
$pfx = $made.Export('Pfx', $env:RUSTNATIVE_TEST_SIGN_PASSWORD)
"#;

/// Begins a script that makes a certificate.
const NAMESPACE: &str = "
$ns = 'System.Security.Cryptography'
";

/// A key that is in memory only.
const KEY_IN_MEMORY: &str = r#"
$key = New-Object "$ns.RSACng" 2048
"#;

const WRITE: &str = r"
[IO.File]::WriteAllBytes($env:RN_TEST_PFX, $pfx)
";

/// `Open-Key` opens the key `RN_TEST_KEY` of the kind `RN_TEST_KIND`.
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

const MAKE_KEY: &str = r#"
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
$key = Open-Key
"#;

const STILL_SIGNS: &str = r"
$signed = (Open-Key).SignData([byte[]](1, 2, 3), [Security.Cryptography.HashAlgorithmName]::SHA256, `
    [Security.Cryptography.RSASignaturePadding]::Pkcs1)
[Console]::Out.Write($signed.Length)
";

const NAME: &str = r#"
Get-ChildItem "Cert:\CurrentUser\$env:RUSTNATIVE_SIGN_STORE" | ForEach-Object {
    $key = [Security.Cryptography.X509Certificates.RSACertificateExtensions]::GetRSAPrivateKey($_)
    [Console]::Out.Write($(if ($key.Key) { $key.Key.KeyName } else { $key.CspKeyContainerInfo.KeyContainerName }))
}
"#;

const DISCARD: &str = r"
$key = Open-Key
if ($env:RN_TEST_KIND -eq 'cng') { $key.Key.Delete() } else { $key.PersistKeyInCsp = $false; $key.Clear() }
";

/// Takes the certificate out of the store and puts it back, its key left.
const PUT_BACK: &str = r#"
$certificate = Get-ChildItem "Cert:\CurrentUser\$env:RUSTNATIVE_SIGN_STORE"
Remove-Item $certificate.PSPath
$store = New-Object 'System.Security.Cryptography.X509Certificates.X509Store' `
    $env:RUSTNATIVE_SIGN_STORE, 'CurrentUser'
$store.Open('ReadWrite')
$store.Add($certificate)
$store.Close()
"#;

/// A store that nothing makes or removes, for scripts that need none.
fn nobody() -> TemporaryStore {
    TemporaryStore { name: "none".to_owned(), thumbprint: String::new(), closed: true }
}

// Seen in the first run that got so far (c97c619d): three lines for two keys.
#[test]
fn a_thing_that_is_found_in_two_ways_is_named_once() {
    let said =
        "removed the key a\r\nremoved the key b\r\nremoved the key b\r\nSTAYS: the key b, c\r\n";
    assert_eq!(once(said), ["removed the key a", "removed the key b", "STAYS: the key b, c"]);
}

// To be run before the others where they never ran: it does what they begin
// with, reads the scripts they and the signing run, and looks for things to
// clean that nobody made; but it keeps no key, makes no store and writes no
// file.
#[test]
fn a_certificate_is_made_and_opened_in_memory() {
    const READ: &str = r#"
if (Get-KeyFile $made) { throw 'a key in memory has a file' }
$read = New-Object "$ns.X509Certificates.X509Certificate2" $pfx, $env:RUSTNATIVE_TEST_SIGN_PASSWORD, 'EphemeralKeySet'
if (-not $read.HasPrivateKey -or $read.Thumbprint -ne $made.Thumbprint) { throw 'another certificate was read' }
$opened = $false
try { [void](New-Object "$ns.X509Certificates.X509Certificate2" $pfx, 'another', 'EphemeralKeySet'); $opened = $true } catch { }
if ($opened) { throw 'any password opens it' }
$where = New-Object "$ns.CspParameters" 24, 'Microsoft Enhanced RSA and AES Cryptographic Provider'
$where.Flags = 'CreateEphemeralKey'
$other = New-Object "$ns.RSACryptoServiceProvider" 2048, $where
foreach ($one in $key, $other) {
    function Open-Key { $one }
"#;
    let script = format!("{NAMESPACE}{KEY_IN_MEMORY}{CERTIFICATE}{READ}{STILL_SIGNS}}}");
    let password = OsStr::new("made for one test");
    assert_eq!(asked(&nobody(), &script, &[(PASSWORD, password)]), "256256");
    // Only read, not run.
    for script in
        [IMPORT, REMOVE, CLEAN, KEY_IN_STORE, PUT_BACK, NAME, DISCARD, OPEN, MAKE_KEY, WRITE]
    {
        let text = format!("{KEY_FILE}{script}");
        let read = "[void][ScriptBlock]::Create($env:RN_TEST_SCRIPT)";
        asked(&nobody(), read, &[("RN_TEST_SCRIPT", text.as_ref())]);
    }
    asked(&nobody(), "[void](Get-PSDrive Cert)", &[]);
    let _one = alone();
    let left = Cleaner::new().clean();
    assert!(left.is_empty(), "{left:?}");
}

// Found in review (5a6a85b4): a `.pfx` carries the name of its key, and
// what Windows does with one that is there already is not documented. The
// key, of either kind Windows has, stands for the one of a certificate
// the person has installed and exported.
#[test]
#[ignore = "makes keys and stores among the person's own; CI runs it"]
fn a_signing_never_removes_a_key_that_was_there_before() {
    let Some(names) = Names::told() else {
        return passes("a_signing_never_removes_a_key_that_was_there_before");
    };
    std::fs::create_dir_all(names.folder()).unwrap();
    let nobody = nobody();
    let kinds = ["cng", "csp"];
    let files = kinds.map(|kind| (names.key(kind), names.folder().join(format!("{kind}.pfx"))));
    let about = |kind| -> [(&str, &OsStr); 3] {
        let (key, file) = &files[usize::from(kind == "csp")];
        [
            ("RN_TEST_KIND", OsStr::new(kind)),
            ("RN_TEST_KEY", key.as_ref()),
            ("RN_TEST_PFX", file.as_ref()),
        ]
    };
    for kind in kinds {
        asked(&nobody, &format!("{OPEN}{MAKE_KEY}{CERTIFICATE}{WRITE}"), &about(kind));
    }
    stop_if_asked();
    for (kind, (_, certificate)) in kinds.iter().zip(&files) {
        let about = about(kind);
        // Either is right: a key of its own, or a refusal.
        let left = match TemporaryStore::import(certificate, PASSWORD) {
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
        assert_eq!(asked(&nobody, &format!("{OPEN}{STILL_SIGNS}"), &about), "256", "{kind}");
        assert!(left.is_none(), "{left:?}");
        asked(&nobody, &format!("{OPEN}{DISCARD}"), &about);
        // Whether the file carries the key's name at all: if this is
        // another, the answer above is to no question.
        let store = TemporaryStore::import(certificate, PASSWORD).unwrap();
        let called = asked(&store, NAME, &[]);
        eprintln!("{kind}: with no such key there, the key is called {called}");
        let left = store.close();
        assert!(left.is_none(), "{left:?}");
    }
    std::fs::remove_dir_all(names.folder()).unwrap();
}

// L10-F5, with a certificate made here.
#[test]
#[ignore = "makes keys and stores among the person's own; CI runs it"]
fn a_protected_certificate_signs_and_leaves_no_key_behind() {
    let toolchain = crate::toolchain::windows_sdk::WindowsToolchain::detect();
    let found = toolchain.tool("signtool").and_then(|tool| tool.path.clone());
    let Some(signtool) = crate::package::linux::found_or_skip(found, "signtool") else {
        return;
    };
    let Some(names) = Names::told() else {
        return passes("a_protected_certificate_signs_and_leaves_no_key_behind");
    };
    let folder = names.folder();
    std::fs::create_dir_all(&folder).unwrap();
    let (certificate, program) = (folder.join("made here.pfx"), folder.join("program.exe"));
    std::fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
    let make = format!("{NAMESPACE}{KEY_IN_MEMORY}{CERTIFICATE}{WRITE}");
    asked(&nobody(), &make, &[("RN_TEST_PFX", certificate.as_ref())]);

    // Found by reading (17b55f9f): of a signing that was killed, the store
    // and the key stayed for good.
    let killed = TemporaryStore::named(names.killed(), &certificate, PASSWORD).unwrap();
    let killed_key = key_file(&killed);
    std::mem::forget(killed);
    let others = names.others();
    for other in &others {
        assert!(registry("add", other, &["/f"]));
    }
    stop_if_asked();
    let own = TemporaryStore::import(&certificate, PASSWORD).unwrap();
    let kept = others.each_ref().map(|other| registry("query", other, &[]));
    for other in &others {
        registry("delete", other, &["/f"]);
    }
    assert_eq!(kept, [true, true], "no other's store is touched");
    assert!(!registry("query", &names.killed(), &[]) && !killed_key.exists(), "a killed one's");

    // A certificate that is put back, as when its key could not be
    // removed, still leads to the key.
    let (own_name, own_key) = (own.name.clone(), key_file(&own));
    asked(&own, PUT_BACK, &[]);
    assert_eq!(key_file(&own), own_key);
    let left = own.close();
    assert!(left.is_none(), "{left:?}");
    assert!(!registry("query", &own_name, &[]) && !own_key.exists(), "its own");

    let before = std::fs::metadata(&program).unwrap().len();
    let signing = Signing {
        certificate: certificate.clone(),
        password_env: Some(PASSWORD.to_owned()),
        timestamp: None,
    };
    assert!(sign(&signtool, &signing, &program).unwrap().is_none());
    assert!(std::fs::metadata(&program).unwrap().len() > before, "a signature was added");
    // Task 9.2: Windows finds one thing wrong with it, that nobody
    // trusts a certificate made a moment ago. A digest that did not
    // match would be reported first.
    let verified = Command::new(&signtool).args(["verify", "/pa"]).arg(&program).output().unwrap();
    // It breaks its lines, and indents them, where it likes.
    let said = String::from_utf8_lossy(&verified.stderr);
    let said = said.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(said.contains("root certificate which is not trusted"), "{said}");
    assert!(!registry("query", &own_name, &[]), "the store was left behind");

    // The wrong password is reported, and leaves nothing either.
    let wrong = Signing { certificate, password_env: Some(WRONG.to_owned()), timestamp: None };
    assert!(matches!(sign(&signtool, &wrong, &program), Err(Error::Failed(_))));
    std::fs::remove_dir_all(&folder).unwrap();
}

// The first run on Windows (6ba6f76d) stopped in both tests above, and left a
// key and a folder among the person's.
#[test]
#[ignore = "makes keys and stores among the person's own; CI runs it"]
fn what_a_stopped_test_made_is_removed() {
    let stopped = |test: &str, made: [(&str, usize); 2]| {
        let (passed, left) = apart(test, true);
        assert!(!passed, "{test} did not stop");
        for (what, times) in made {
            let removed = format!("removed the {what} ");
            assert_eq!(left.iter().filter(|line| line.starts_with(&removed)).count(), times);
        }
        assert_eq!(left.len(), made[0].1 + made[1].1, "{left:?}");
    };
    let test = "a_signing_never_removes_a_key_that_was_there_before";
    stopped(test, [("key", 2), ("folder", 1)]);
    let toolchain = crate::toolchain::windows_sdk::WindowsToolchain::detect();
    let found = toolchain.tool("signtool").and_then(|tool| tool.path.clone());
    if crate::package::linux::found_or_skip(found, "signtool").is_some() {
        let test = "a_protected_certificate_signs_and_leaves_no_key_behind";
        stopped(test, [("store", 3), ("folder", 1)]);
    }
}
