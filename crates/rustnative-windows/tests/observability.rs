//! Milestone 51 on Windows: crash capture with the tree at failure, the
//! isolated worker's sandbox, industrial services, and accelerator answers.
//! The crash tests run a child copy of this test binary that crashes on
//! purpose, then read what it left behind.

#![cfg(windows)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "a failed expectation in an integration test is the test failing; the children crash on purpose"
)]

use std::os::windows::io::AsRawHandle as _;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use rustnative_windows::crash;
use rustnative_windows::isolated::{IsolatedWorker, Sandbox};
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::WaitForSingleObject;

fn scratch(name: &str) -> PathBuf {
    let directory =
        std::env::temp_dir().join(format!("rustnative-m51-{name}-{}", std::process::id()));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

/// Runs the child test `name` with `LOCALAPPDATA` at `appdata`, and answers
/// how it ended and after how long. One that has not ended after two minutes
/// never will.
fn crash_child(name: &str, appdata: &std::path::Path) -> (std::process::ExitStatus, Duration) {
    let started = Instant::now();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env("RUSTNATIVE_CRASH_CHILD", "1")
        .env("LOCALAPPDATA", appdata)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    // SAFETY: the child's own handle, which is open as long as `child` is.
    let waited = unsafe { WaitForSingleObject(child.as_raw_handle(), 120_000) };
    if waited != WAIT_OBJECT_0 {
        child.kill().unwrap();
        child.wait().unwrap();
        panic!("{name} crashed and did not end");
    }
    (child.wait().unwrap(), started.elapsed())
}

fn is_child() -> bool {
    std::env::var_os("RUSTNATIVE_CRASH_CHILD").is_some()
}

#[test]
fn child_panics() {
    if !is_child() {
        return;
    }
    crash::install("dev.rustnative.crashes", "1.2.3");
    crash::record_tree(|| {
        r#"{"kind":"Column","children":[{"kind":"Button","text":"Save"}]}"#.to_owned()
    });
    the_save_button_breaks();
}

/// A frame of its own in the backtrace, also in an optimized build. That makes
/// one of a function and what calls it, and without debug information Windows
/// knows only the names a linker sees: any other frame gets a neighbour's.
#[inline(never)]
// SAFETY: no other symbol of this program has the name.
#[unsafe(no_mangle)]
extern "C-unwind" fn the_save_button_breaks() {
    panic!("the save button broke");
}

/// Something the program knows, in its data segment.
static GLOBAL: std::sync::Mutex<[u8; 32]> = std::sync::Mutex::new([0; 32]);

/// One byte of a text no binary contains, as it is made here.
fn marked(index: usize) -> u8 {
    std::hint::black_box(b"BCDEFGHIJKLMNOPQRSTUVWXYZ0123456")[31 - index] ^ 0x20
}

#[test]
fn child_faults() {
    if !is_child() {
        return;
    }
    crash::install("dev.rustnative.crashes", "1.2.3");
    // Byte by byte: a copy of the whole would be left on the stack, which a
    // dump does hold.
    for (index, byte) in GLOBAL.lock().unwrap().iter_mut().enumerate() {
        *byte = marked(index);
    }
    // SAFETY: none; this deliberately reads address zero to raise an
    // access violation, the crash this test is about.
    let value = unsafe { std::ptr::read_volatile(std::ptr::null::<u8>()) };
    std::hint::black_box(value);
}

// req: E-OB-1
#[test]
fn a_panic_leaves_a_report_with_the_tree_and_a_dump() {
    let appdata = scratch("panic");
    let (status, _) = crash_child("child_panics", &appdata);
    assert!(!status.success(), "the child crashed");
    let reports = crash::reports(&crash::directory_in(&appdata, "dev.rustnative.crashes").unwrap());
    let report = reports.first().expect("a report was written");
    assert!(report.message.contains("the save button broke"), "{}", report.message);
    assert_eq!(report.app_version, "1.2.3");
    assert!(
        report.tree.as_deref().is_some_and(|tree| tree.contains("Save")),
        "the tree at failure is kept"
    );
    assert!(
        report.backtrace.contains("the_save_button_breaks"),
        "symbolicated in process: {}",
        report.backtrace
    );
    let dump = PathBuf::from(report.dump.as_ref().expect("a minidump"));
    assert!(std::fs::metadata(&dump).unwrap().len() > 0);
}

#[test]
fn an_access_violation_leaves_a_report_and_a_dump() {
    let appdata = scratch("fault");
    let (status, lived) = crash_child("child_faults", &appdata);
    assert!(!status.success());
    let reports = crash::reports(&crash::directory_in(&appdata, "dev.rustnative.crashes").unwrap());
    // A report may take ten seconds, and then the process ends without.
    let report = reports.first();
    let report = report.unwrap_or_else(|| panic!("no report: {status} after {lived:?}"));
    assert!(report.message.contains("0xC0000005"), "{}", report.message);
    // L6-F20: it held every global of every module.
    let dump = std::fs::read(report.dump.as_ref().expect("a minidump")).unwrap();
    assert!(dump.starts_with(b"MDMP"));
    let marker: Vec<u8> = (0..32).map(marked).collect();
    assert!(
        !dump.windows(32).any(|window| window == marker.as_slice()),
        "the program's data is left out"
    );
}

#[test]
fn child_cannot_report() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    static HELD: AtomicBool = AtomicBool::new(false);
    if !is_child() {
        return;
    }
    // Another thread was in the allocator, and does not come out: if nothing
    // else ends the process by then, it says so by ending it well. It is there
    // as soon as capture is on, before anything `install` started can be late.
    std::thread::spawn(|| {
        use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapLock};
        while !INSTALLED.load(Ordering::Acquire) {
            std::hint::spin_loop();
        }
        // SAFETY: the process's own heap; locked for good, on purpose.
        if unsafe { HeapLock(GetProcessHeap()) } == 0 {
            // Ends well, which fails the test. A panic would end this thread
            // alone, and the process would wait for it below without end.
            std::process::exit(0);
        }
        HELD.store(true, Ordering::Release);
        let (_never, nothing) = std::sync::mpsc::channel::<()>();
        let waited = nothing.recv_timeout(std::time::Duration::from_secs(60));
        std::process::exit(i32::from(waited.is_ok()));
    });
    crash::install("dev.rustnative.crashes", "1.2.3");
    INSTALLED.store(true, Ordering::Release);
    while !HELD.load(Ordering::Acquire) {
        std::hint::spin_loop();
    }
    // SAFETY: none; as in `child_faults`.
    let value = unsafe { std::ptr::read_volatile(std::ptr::null::<u8>()) };
    std::hint::black_box(value);
}

// L6-F20: a crash while the heap was locked left a process that never ended.
#[test]
fn a_crash_that_cannot_be_reported_still_ends_the_process() {
    let appdata = scratch("stuck");
    let (status, _) = crash_child("child_cannot_report", &appdata);
    assert!(!status.success(), "only the test's own way out ended it");
}

// req: C67-1
#[test]
fn an_isolated_worker_talks_over_its_channel_and_cannot_write_the_users_files() {
    // `findstr` echoes each line it reads: a stand-in worker speaking
    // one JSON message per line.
    let mut worker = IsolatedWorker::spawn(r#"findstr.exe "^""#, Sandbox::default()).unwrap();
    worker.send(&serde_json::json!({ "parse": "notes.md" })).unwrap();
    // `findstr` may hold its output until its input ends.
    worker.close_input();
    let echoed: serde_json::Value = worker.recv().unwrap().expect("a reply");
    assert_eq!(echoed["parse"], "notes.md");
    assert!(worker.recv::<serde_json::Value>().unwrap().is_none(), "it ended with its input");

    // In its container it cannot write where the person's files are.
    let target = scratch("isolated").join("written-by-worker.txt");
    let mut writer = IsolatedWorker::spawn(
        &format!(r#"cmd.exe /d /c "echo x> "{}" & echo done""#, target.display()),
        Sandbox::default(),
    )
    .unwrap();
    // Its error ("Access is denied.") shares the channel; read to the end.
    let mut lines = Vec::new();
    while let Some(line) = writer.recv_line().unwrap() {
        lines.push(line);
    }
    assert_eq!(lines.last().map(String::as_str), Some("done"), "{lines:?}");
    assert!(!target.exists(), "the worker wrote the person's folder");
}

#[test]
fn printers_are_listed_and_print_to_a_file_where_a_document_writer_exists() {
    use rustnative_core::industrial::{PrintJob, PrintService};
    let printing = rustnative_windows::WindowsPrinting;
    let printers = printing.printers().unwrap();
    let Some(writer) = printers.iter().find(|name| name.contains("XPS Document Writer")) else {
        eprintln!("no XPS Document Writer on this machine: printing to a file is not checked");
        return;
    };
    let output = scratch("print").join("page.xps");
    printing
        .print(&PrintJob {
            title: "Milestone 51".into(),
            pages: vec![vec!["Hello, printer.".into()]],
            printer: Some(writer.clone()),
            output: Some(output.clone()),
        })
        .unwrap();
    assert!(std::fs::metadata(&output).is_ok_and(|metadata| metadata.len() > 0));
}

#[test]
fn a_missing_serial_port_is_an_error_not_a_hang() {
    use rustnative_core::industrial::{SerialService, SerialSettings};
    let serial = rustnative_windows::WindowsSerial;
    assert!(serial.open("COM255", SerialSettings::default()).is_err());
    assert!(!serial.ports().unwrap().contains(&"COM255".to_owned()));
}
