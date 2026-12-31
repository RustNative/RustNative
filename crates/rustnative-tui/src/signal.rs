//! What a host tells a terminal application beside its input.

/// Something the host told the process, other than input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Signal {
    /// Asked to end politely (`SIGTERM`, `SIGINT` from outside, `SIGQUIT`,
    /// Ctrl+Break, logoff, shutdown).
    Terminate,
    /// The terminal went away (`SIGHUP`, the console window closed): end
    /// now; nobody sees the screen.
    Hangup,
    /// Asked to stop (`SIGTSTP` from outside): restore the terminal and
    /// stop until continued.
    Suspend,
    /// Continued after a stop (`SIGCONT`): retake the terminal and redraw.
    Continue,
}
