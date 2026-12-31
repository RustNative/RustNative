//! The process's terminal on Unix: `termios`, `TIOCGWINSZ`, `poll`, and
//! signals through a self-pipe.
//!
//! # Restoration
//!
//! The terminal's original `termios` and file-status flags are saved before
//! anything is changed, and [`restore_now`] puts them back together with
//! what [`super::Pushes::take_restore`] says the session set and pushed. It
//! uses only async-signal-safe calls (`write`, `poll`, `tcgetpgrp`,
//! `tcsetattr`, `fcntl`), so the same function serves `Drop`, the panic
//! hook, and a signal handler.
//!
//! A second `SIGTERM`, `SIGINT`, or `SIGQUIT`, a second or more after the
//! first, restores from the handler and exits with `128 + signal`: the loop
//! is stuck. One that comes sooner is the same request, which a wrapper
//! (`timeout`, a script) forwarded to a child that got it from the process
//! group too, and is ignored: the loop may be saving. The loop may be
//! stuck in its own give-back, writing to a terminal that takes nothing, so
//! the handler always puts the mode back again itself: that is idempotent,
//! needs nothing from the terminal, and waits for nobody. `SIGHUP` never
//! ends the process from the handler, however many come: a closed terminal
//! sends two (the shell's to its jobs, and the kernel's when the shell
//! exits), and a service manager sends one after `SIGTERM`, while the loop
//! may still be saving state.
//!
//! It bounds the session in time instead: one still open 30 s
//! ([`hangup_grace`]) after the first `SIGHUP` is ended the same way, or a
//! stuck application would outlive its closed terminal, with nobody left to
//! end it. A thread of this module counts them ([`start_watchdog`]).
//! `alarm` would do without one, but a process has a single alarm and a
//! single `SIGALRM` disposition, and both are the application's.
//!
//! # Descriptors
//!
//! The self-pipe is made once per process and never closed. A handler or a
//! waker on another thread can therefore never write to a number that was
//! closed and now names another file (L6-F45), however late it runs. No test
//! shows that: it rests on the pipe staying open. The
//! terminal's own descriptor is written to by restoration alone, which
//! [`super::Hold::settle`] waits for before it is closed.

use std::cell::UnsafeCell;
use std::fs::{File, OpenOptions};
use std::io::{self, IsTerminal as _, Read as _, Write as _};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd as _, AsRawFd as _, RawFd};
use std::os::raw::c_int;
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use parking_lot::{Condvar, Mutex};

use super::{Claim, HOLD, Pushes, Readiness, Signal, Terminal, Waker};

/// The saved terminal state, written once per session before [`TTY`] names
/// the terminal, and read only while it does.
struct Saved(UnsafeCell<MaybeUninit<(libc::termios, c_int)>>);

// SAFETY: written only by the one thread holding the `Claim`, while `TTY`
// is -1 and after `Hold::settle` waited for the readers that saw it before;
// any number of threads read it, inside `Hold::using`, once `TTY` is set.
unsafe impl Sync for Saved {}

static SAVED: Saved = Saved(UnsafeCell::new(MaybeUninit::uninit()));
/// The terminal's descriptor, or -1 while there is none.
static TTY: AtomicI32 = AtomicI32::new(-1);
/// When this session got its first `SIGTERM`, `SIGINT`, or `SIGQUIT`, by
/// [`uptime`]; 0 while it got none.
static TERMINATED_AT: AtomicU64 = AtomicU64::new(0);
/// How many milliseconds after the first of those another one is a second
/// request, not the first arriving twice.
const SECOND_REQUEST_MS: u64 = 1000;
/// Whether this session was asked to end, by one of those or `SIGHUP`.
static ENDING: AtomicBool = AtomicBool::new(false);
/// Whether [`Terminal::suspend`] is stopping the process: the `SIGCONT`
/// that ends that stop is its own, and is not reported.
static STOPPING: AtomicBool = AtomicBool::new(false);
/// The self-pipe (its read end, its write end), for the process's lifetime.
static WAKE: OnceLock<(UnixStream, UnixStream)> = OnceLock::new();

/// The write end of what the watchdog reads, for the process's lifetime.
static BELL: OnceLock<UnixStream> = OnceLock::new();
/// Whether the session that is open got a `SIGHUP`.
static HUNG_UP: AtomicBool = AtomicBool::new(false);
/// How many sessions have closed, and that one just did.
static CLOSED: Mutex<u64> = Mutex::new(0);
static CLOSING: Condvar = Condvar::new();

/// How long a session may stay open after a `SIGHUP`: many times what
/// saving takes on a slow disk, and short enough for a person to never meet
/// the process again.
const HANGUP_GRACE: Duration = Duration::from_secs(30);

/// How long a write waits for a terminal that takes nothing before it looks
/// at whether it should give up.
const STALL_MS: c_int = 1000;

const SIGNALS: [c_int; 7] = [
    libc::SIGINT,
    libc::SIGTERM,
    libc::SIGHUP,
    libc::SIGQUIT,
    libc::SIGTSTP,
    libc::SIGCONT,
    libc::SIGWINCH,
];

/// Puts the terminal back as it was found, once; later calls do nothing
/// until it is taken again. Async-signal-safe.
pub(crate) fn restore_now() {
    HOLD.give_back(|sequences| {
        // The mode first: it needs nothing from the terminal, and the
        // sequences wait for one that is stalled. They are written while
        // the descriptor is still non-blocking, or that wait had no end.
        restore_mode(false);
        let fd = TTY.load(Ordering::SeqCst);
        for sequence in sequences {
            if !write_restoring(fd, sequence.as_bytes()) {
                break;
            }
        }
        restore_mode(true);
    });
}

/// Puts back the terminal's saved attributes and, when `flags`, the
/// descriptor's: any number of times, from any thread, whether or not
/// [`restore_now`] is in the middle; nothing once the terminal is closed.
/// Async-signal-safe.
fn restore_mode(flags: bool) {
    HOLD.using(|| {
        let fd = TTY.load(Ordering::SeqCst);
        if fd < 0 {
            return;
        }
        // SAFETY: `TTY` names the terminal, so `SAVED` was written before,
        // and neither changes until this has run (`Hold::settle`).
        unsafe {
            let (termios, saved_flags) = (*SAVED.0.get()).assume_init();
            // In the background the mode is the foreground job's, and
            // setting it would stop this process (`SIGTTOU`), not end it.
            // The group is 0 or less where it cannot be told.
            let foreground = libc::tcgetpgrp(fd);
            if foreground <= 0 || foreground == libc::getpgrp() {
                libc::tcsetattr(fd, libc::TCSANOW, &raw const termios);
            }
            if flags {
                libc::fcntl(fd, libc::F_SETFL, saved_flags);
            }
        }
    });
}

/// Writes `bytes` to the non-blocking `fd`, giving up on one that takes
/// nothing for [`STALL_MS`] (a stalled terminal must not keep the process
/// from ending); whether it took them all. Async-signal-safe.
fn write_restoring(fd: RawFd, mut bytes: &[u8]) -> bool {
    while !bytes.is_empty() {
        // SAFETY: writing from a slice of its stated length.
        let count = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
        if let Ok(count) = usize::try_from(count) {
            bytes = bytes.get(count..).unwrap_or_default();
            continue;
        }
        match io::Error::last_os_error().kind() {
            io::ErrorKind::Interrupted => {}
            io::ErrorKind::WouldBlock if writable(fd) => {}
            _ => return false,
        }
    }
    true
}

/// macOS answers `POLLNVAL` for `/dev/tty` whatever its state; `select`
/// works on it, and is async-signal-safe too. A terminal that hung up is
/// readable here, and the read says so.
#[cfg(target_vendor = "apple")]
fn poll(descriptors: &mut [libc::pollfd], milliseconds: c_int) -> c_int {
    // SAFETY: the sets and the time are this function's own, and no
    // descriptor beyond the sets' size is put in them.
    unsafe {
        let mut sets: [libc::fd_set; 2] = std::mem::zeroed();
        let mut end = 0;
        for polled in descriptors.iter_mut() {
            polled.revents = 0;
            if !usize::try_from(polled.fd).is_ok_and(|fd| fd < libc::FD_SETSIZE) {
                *errno_location() = libc::EINVAL;
                return -1;
            }
            for (set, event) in sets.iter_mut().zip([libc::POLLIN, libc::POLLOUT]) {
                if polled.events & event != 0 {
                    libc::FD_SET(polled.fd, set);
                }
            }
            end = end.max(polled.fd + 1);
        }
        let mut time = libc::timeval {
            tv_sec: libc::time_t::from(milliseconds.max(0) / 1000),
            tv_usec: (milliseconds.max(0) % 1000) * 1000,
        };
        let time = if milliseconds < 0 { std::ptr::null_mut() } else { &raw mut time };
        let [read, write] = &mut sets;
        let ready = libc::select(end, read, write, std::ptr::null_mut(), time);
        if ready > 0 {
            for polled in descriptors {
                for (set, event) in sets.iter().zip([libc::POLLIN, libc::POLLOUT]) {
                    if libc::FD_ISSET(polled.fd, set) {
                        polled.revents |= event;
                    }
                }
            }
        }
        ready
    }
}

#[cfg(not(target_vendor = "apple"))]
fn poll(descriptors: &mut [libc::pollfd], milliseconds: c_int) -> c_int {
    let count = libc::nfds_t::try_from(descriptors.len()).unwrap_or(0);
    // SAFETY: `count` valid pollfds.
    unsafe { libc::poll(descriptors.as_mut_ptr(), count, milliseconds) }
}

/// Whether `fd` takes output within [`STALL_MS`] (or something else ended
/// the wait, which the next write finds out).
fn writable(fd: RawFd) -> bool {
    poll(&mut [libc::pollfd { fd, events: libc::POLLOUT, revents: 0 }], STALL_MS) != 0
}

/// The self-pipe, made at its first use.
fn wake_pipe() -> io::Result<&'static (UnixStream, UnixStream)> {
    if let Some(pipe) = WAKE.get() {
        return Ok(pipe);
    }
    let pipe = UnixStream::pair()?;
    pipe.0.set_nonblocking(true)?;
    pipe.1.set_nonblocking(true)?;
    Ok(WAKE.get_or_init(|| pipe))
}

/// Puts `code` into the self-pipe. Async-signal-safe: an atomic load and a
/// `write`; a full pipe already wakes the loop.
fn wake(code: u8) {
    if let Some((_, write)) = WAKE.get() {
        put(write, code);
    }
}

/// Writes `code` to a pipe that is never closed. Async-signal-safe.
fn put(pipe: &UnixStream, code: u8) {
    // SAFETY: one byte from a local, to an open descriptor.
    unsafe { libc::write(pipe.as_raw_fd(), (&raw const code).cast(), 1) };
}

/// Gives the terminal back and ends the process as `signal` would, whatever
/// any other thread is doing. Async-signal-safe.
fn end(signal: c_int) -> ! {
    // The loop may be the one giving the terminal back, stuck.
    restore_now();
    restore_mode(true);
    // SAFETY: `_exit` is async-signal-safe and ends the process.
    unsafe { libc::_exit(128 + signal) }
}

/// [`HANGUP_GRACE`], or `RUSTNATIVE_TUI_HANGUP_SECONDS`, from 1.
fn hangup_grace() -> Duration {
    std::env::var("RUSTNATIVE_TUI_HANGUP_SECONDS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .map_or(HANGUP_GRACE, Duration::from_secs)
}

/// Starts the thread that ends a session [`hangup_grace`] after its first
/// `SIGHUP`, once per process. It sleeps in a read until there is one.
///
/// It cannot end a process whose session has closed: it decides holding
/// [`CLOSED`], which `Drop` counts up, and a `SIGHUP` of a session before is
/// no longer in [`HUNG_UP`].
fn start_watchdog() -> io::Result<()> {
    if BELL.get().is_some() {
        return Ok(());
    }
    let (mut bell, ring) = UnixStream::pair()?;
    ring.set_nonblocking(true)?;
    let grace = hangup_grace();
    std::thread::Builder::new().name("rustnative-tui-hangup".to_owned()).spawn(move || {
        while bell.read_exact(&mut [0]).is_ok() {
            let mut closed = CLOSED.lock();
            if !HUNG_UP.load(Ordering::SeqCst) {
                continue;
            }
            let session = *closed;
            CLOSING.wait_while_for(&mut closed, |closed| *closed == session, grace);
            if *closed == session {
                end(libc::SIGHUP);
            }
        }
    })?;
    // Only the thread holding the `Claim` sets it.
    BELL.get_or_init(|| ring);
    Ok(())
}

#[cfg(target_os = "linux")]
fn errno_location() -> *mut c_int {
    // SAFETY: always valid for the calling thread.
    unsafe { libc::__errno_location() }
}

// Bionic and the BSDs that spell it `__errno`.
#[cfg(any(target_os = "android", target_os = "openbsd", target_os = "netbsd"))]
fn errno_location() -> *mut c_int {
    // SAFETY: always valid for the calling thread.
    unsafe { libc::__errno() }
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "openbsd",
    target_os = "netbsd"
)))]
fn errno_location() -> *mut c_int {
    // SAFETY: always valid for the calling thread.
    unsafe { libc::__error() }
}

/// Milliseconds on the monotonic clock, never 0. Async-signal-safe.
fn uptime() -> u64 {
    // SAFETY: a `timespec` may be all zeros, and the call only writes it.
    let now = unsafe {
        let mut now: libc::timespec = std::mem::zeroed();
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut now);
        now
    };
    let seconds = u64::try_from(now.tv_sec).unwrap_or(0);
    let nanoseconds = u64::try_from(now.tv_nsec).unwrap_or(0);
    (seconds * 1000 + nanoseconds / 1_000_000).max(1)
}

/// Notes a request to end. How many milliseconds after the first one it
/// came; `None` for the first. Async-signal-safe.
fn since_first_termination() -> Option<u64> {
    let now = uptime();
    let first =
        TERMINATED_AT.compare_exchange(0, now, Ordering::AcqRel, Ordering::Acquire).err()?;
    // Another thread's may have been read after this one's.
    Some(now.saturating_sub(first))
}

/// Whether `signal`, now, belongs to a request to end this session already
/// had: [`on_signal`] would let it pass.
/// A pending signal does not tell when it was sent: one that waited longer
/// than [`SECOND_REQUEST_MS`] counts as a request of its own.
fn already_asked(signal: c_int) -> bool {
    let first = TERMINATED_AT.load(Ordering::Acquire);
    ENDING.load(Ordering::Acquire)
        && match signal {
            libc::SIGHUP => true,
            libc::SIGINT | libc::SIGTERM | libc::SIGQUIT => {
                first == 0 || uptime().saturating_sub(first) < SECOND_REQUEST_MS
            }
            _ => false,
        }
}

extern "C" fn on_signal(signal: c_int) {
    // SAFETY: the errno location is the calling thread's own.
    let errno = unsafe { *errno_location() };
    let code = match signal {
        libc::SIGWINCH => b'W',
        libc::SIGHUP => b'H',
        libc::SIGTSTP => b'S',
        libc::SIGCONT => b'C',
        _ => b'T',
    };
    if matches!(code, b'T' | b'H') {
        ENDING.store(true, Ordering::Release);
    }
    let since = if code == b'T' { since_first_termination() } else { None };
    if since.is_some_and(|since| since >= SECOND_REQUEST_MS) {
        // The loop did not end after the first: end from here.
        end(signal);
    }
    if code == b'H' {
        // For a session that is still open: `Drop` waits for this.
        HOLD.using(|| {
            if TTY.load(Ordering::SeqCst) >= 0 {
                HUNG_UP.store(true, Ordering::SeqCst);
                if let Some(bell) = BELL.get() {
                    put(bell, code);
                }
            }
        });
    }
    // The loop hears one request once.
    if since.is_none() && (code != b'C' || !STOPPING.load(Ordering::Acquire)) {
        wake(code);
    }
    // SAFETY: as above.
    unsafe { *errno_location() = errno };
}

fn check(result: c_int) -> io::Result<c_int> {
    if result < 0 { Err(io::Error::last_os_error()) } else { Ok(result) }
}

fn attributes(fd: RawFd) -> io::Result<libc::termios> {
    let mut termios = MaybeUninit::<libc::termios>::uninit();
    // SAFETY: `termios` is written by a successful `tcgetattr`.
    check(unsafe { libc::tcgetattr(fd, termios.as_mut_ptr()) })?;
    // SAFETY: initialized by the successful call above.
    Ok(unsafe { termios.assume_init() })
}

/// The process's own terminal, in raw mode while this value lives.
pub struct ProcessTerminal {
    tty: File,
    previous: Vec<(c_int, libc::sigaction)>,
    raw: libc::termios,
    /// Last: another session may open the terminal once this one's is
    /// closed.
    _claim: Claim,
}

impl std::fmt::Debug for ProcessTerminal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessTerminal").field("tty", &self.tty).finish_non_exhaustive()
    }
}

fn make_raw(original: &libc::termios) -> libc::termios {
    let mut raw = *original;
    raw.c_iflag &= !(libc::IGNBRK
        | libc::BRKINT
        | libc::PARMRK
        | libc::ISTRIP
        | libc::INLCR
        | libc::IGNCR
        | libc::ICRNL
        | libc::IXON);
    raw.c_oflag &= !libc::OPOST;
    raw.c_lflag &= !(libc::ECHO | libc::ECHONL | libc::ICANON | libc::ISIG | libc::IEXTEN);
    raw.c_cflag &= !(libc::CSIZE | libc::PARENB);
    raw.c_cflag |= libc::CS8;
    raw.c_cc[libc::VMIN] = 1;
    raw.c_cc[libc::VTIME] = 0;
    raw
}

impl ProcessTerminal {
    pub(crate) fn open() -> io::Result<Self> {
        let claim = Claim::take()?;
        let tty = match OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY)
            .open("/dev/tty")
        {
            Ok(tty) => tty,
            Err(_) if io::stdin().is_terminal() => {
                File::from(io::stdin().as_fd().try_clone_to_owned()?)
            }
            Err(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "no terminal: the process has no controlling terminal and standard input is not one",
                ));
            }
        };
        let fd = tty.as_raw_fd();
        let original = attributes(fd)?;
        // SAFETY: `fd` is open.
        let flags = check(unsafe { libc::fcntl(fd, libc::F_GETFL) })?;
        // A signal or a wake left by the session before is not this one's.
        while matches!((&wake_pipe()?.0).read(&mut [0; 64]), Ok(1..)) {}
        start_watchdog()?;
        // SAFETY: this thread holds the claim, and `TTY` is -1 since the
        // terminal before was closed, so nothing reads `SAVED` now.
        unsafe { (*SAVED.0.get()).write((original, flags)) };
        TTY.store(fd, Ordering::SeqCst);
        // For the whole session: a signal that came before a suspension
        // still counts after it.
        TERMINATED_AT.store(0, Ordering::Release);
        ENDING.store(false, Ordering::Release);
        let mut terminal =
            Self { tty, previous: Vec::new(), raw: make_raw(&original), _claim: claim };
        crate::guard::install_panic_hook();
        terminal.retake()?;
        terminal.install_handlers()?;
        Ok(terminal)
    }

    fn install_handlers(&mut self) -> io::Result<()> {
        for signal in SIGNALS {
            // SAFETY: `action` is zeroed then filled; `previous` receives the
            // old disposition.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = on_signal as *const () as usize;
                action.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&raw mut action.sa_mask);
                let mut previous: libc::sigaction = std::mem::zeroed();
                check(libc::sigaction(signal, &raw const action, &raw mut previous))?;
                self.previous.push((signal, previous));
            }
        }
        Ok(())
    }

    fn uninstall_handlers(&mut self) {
        for (signal, previous) in self.previous.drain(..) {
            if already_asked(signal) {
                // One may still wait for a thread to take it, and would find
                // the application's action, by default the process's end.
                // Ignoring a signal discards it, for every thread.
                // SAFETY: a plain disposition, replaced below.
                unsafe { libc::signal(signal, libc::SIG_IGN) };
            }
            // SAFETY: restoring a disposition `sigaction` returned.
            unsafe { libc::sigaction(signal, &raw const previous, std::ptr::null_mut()) };
        }
    }

    fn read_available(&self, into: &mut Vec<u8>) -> io::Result<bool> {
        let mut buffer = [0_u8; 4096];
        loop {
            match (&self.tty).read(&mut buffer) {
                Ok(0) => return Ok(false),
                Ok(count) => into.extend_from_slice(&buffer[..count]),
                Err(error) => match error.kind() {
                    io::ErrorKind::WouldBlock => return Ok(true),
                    io::ErrorKind::Interrupted => {}
                    _ => return Err(error),
                },
            }
        }
    }
}

impl super::sealed::Sealed for ProcessTerminal {}

impl Terminal for ProcessTerminal {
    fn size(&self) -> (u16, u16) {
        // SAFETY: `size` is written by the ioctl.
        let mut size: libc::winsize = unsafe { std::mem::zeroed() };
        // SAFETY: TIOCGWINSZ writes a winsize.
        let result = unsafe { libc::ioctl(self.tty.as_raw_fd(), libc::TIOCGWINSZ, &raw mut size) };
        if result < 0 || size.ws_col == 0 || size.ws_row == 0 {
            // A serial console reports nothing: the VT100 default.
            (80, 24)
        } else {
            (size.ws_col, size.ws_row)
        }
    }

    /// Waits for a terminal that takes nothing (a stalled reader, flow
    /// control), so at most one frame is ever held; once the process was
    /// asked to end, only for a second.
    fn write(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            match (&self.tty).write(bytes) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(count) => bytes = &bytes[count..],
                Err(error) => match error.kind() {
                    io::ErrorKind::Interrupted => {}
                    io::ErrorKind::WouldBlock => {
                        if !writable(self.tty.as_raw_fd()) && ENDING.load(Ordering::Acquire) {
                            return Err(io::Error::new(
                                io::ErrorKind::TimedOut,
                                "the terminal takes no output, and the process was asked to end",
                            ));
                        }
                    }
                    _ => return Err(error),
                },
            }
        }
        Ok(())
    }

    fn wait(&mut self, timeout: Option<Duration>) -> io::Result<Readiness> {
        let mut readiness = Readiness::default();
        let mut pipe = &wake_pipe()?.0;
        let mut descriptors = [self.tty.as_raw_fd(), pipe.as_raw_fd()].map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        let milliseconds = timeout.map_or(-1, |timeout| {
            c_int::try_from(timeout.as_millis().max(u128::from(!timeout.is_zero())))
                .unwrap_or(c_int::MAX)
        });
        if poll(&mut descriptors, milliseconds) < 0 {
            let error = io::Error::last_os_error();
            return if error.kind() == io::ErrorKind::Interrupted {
                Ok(readiness)
            } else {
                Err(error)
            };
        }
        if descriptors[1].revents & libc::POLLIN != 0 {
            let mut codes = [0_u8; 64];
            while let Ok(count @ 1..) = pipe.read(&mut codes) {
                for code in &codes[..count] {
                    match code {
                        b'W' => readiness.resized = true,
                        b'T' => readiness.signals.push(Signal::Terminate),
                        b'H' => readiness.signals.push(Signal::Hangup),
                        b'S' => readiness.signals.push(Signal::Suspend),
                        b'C' => readiness.signals.push(Signal::Continue),
                        _ => readiness.woken = true,
                    }
                }
            }
        }
        if descriptors[0].revents & libc::POLLIN != 0 {
            let alive = self.read_available(&mut readiness.input)?;
            if !alive {
                readiness.signals.push(Signal::Hangup);
            }
        } else if descriptors[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
            readiness.signals.push(Signal::Hangup);
        }
        Ok(readiness)
    }

    fn waker(&self) -> Waker {
        Arc::new(|| wake(b'w'))
    }

    fn pushes(&self) -> &Pushes {
        &HOLD.pushes
    }

    fn restore(&mut self) {
        crate::guard::restore();
    }

    fn is_held(&self) -> bool {
        super::is_taken()
    }

    fn was_reported_on(&mut self) -> bool {
        crate::guard::take_reported()
    }

    /// Raw mode and non-blocking input, with restoration armed first, so a
    /// failure from here on is restored. What was typed since the terminal
    /// was given back is kept: cut out of a paste, its start would leave the
    /// rest to be read as keys.
    fn retake(&mut self) -> io::Result<()> {
        let fd = self.tty.as_raw_fd();
        HOLD.arm();
        // SAFETY: `fd` is open.
        unsafe {
            let flags = check(libc::fcntl(fd, libc::F_GETFL))?;
            check(libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK))?;
        }
        loop {
            // SAFETY: `fd` is open; `raw` is a complete termios.
            match check(unsafe { libc::tcsetattr(fd, libc::TCSADRAIN, &raw const self.raw) }) {
                Ok(_) => return Ok(()),
                // Continued into the background and stopped by `SIGTTOU`
                // until the shell brought the process back.
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }

    fn suspend(&mut self) -> io::Result<()> {
        self.restore();
        STOPPING.store(true, Ordering::Release);
        // SAFETY: default disposition, then stop ourselves; on SIGCONT the
        // process continues here.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = libc::SIG_DFL;
            libc::sigaction(libc::SIGTSTP, &raw const action, std::ptr::null_mut());
            libc::raise(libc::SIGTSTP);
            let mut ours: libc::sigaction = std::mem::zeroed();
            ours.sa_sigaction = on_signal as *const () as usize;
            ours.sa_flags = libc::SA_RESTART;
            libc::sigaction(libc::SIGTSTP, &raw const ours, std::ptr::null_mut());
        }
        // A handler another thread runs only now still reports a
        // continuation; the session takes one balanced, at the cost of a
        // redraw.
        STOPPING.store(false, Ordering::Release);
        self.retake()
    }

    fn name(&self) -> String {
        std::env::var("TERM").unwrap_or_else(|_| "unknown".to_owned())
    }
}

impl ProcessTerminal {
    /// The current `termios` local flags (`ICANON`, `ECHO` …), for tests
    /// that read the mode back.
    #[must_use]
    pub fn local_flags(&self) -> Option<libc::tcflag_t> {
        attributes(self.tty.as_raw_fd()).ok().map(|termios| termios.c_lflag)
    }
}

impl Drop for ProcessTerminal {
    fn drop(&mut self) {
        self.restore();
        // One on another thread is let finish while `TTY` still names the
        // terminal; then nothing new may use the descriptor closed next,
        // and what already does is waited for.
        HOLD.settle();
        self.uninstall_handlers();
        TTY.store(-1, Ordering::SeqCst);
        HOLD.settle();
        // From here on the watchdog leaves the process alone.
        let mut closed = CLOSED.lock();
        *closed += 1;
        HUNG_UP.store(false, Ordering::SeqCst);
        CLOSING.notify_all();
    }
}
