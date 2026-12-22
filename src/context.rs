//! Post-daemonization context: parent notification, lockfile management,
//! and pidfile cleanup.

use std::ffi::{CStr, CString};
use std::fmt;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;

use nix::fcntl::Flock;

use crate::config::DaemonConfig;
use crate::error::{DaemonizeError, ErrorKind};
use crate::notify::NotifyChannel;
use crate::steps::{AbortGuard, Removal};

/// Context returned by a successful daemonization.
///
/// Returned by [`daemonize`](crate::daemonize) and
/// [`daemonize_with`](crate::daemonize_with) in the daemon, already running as
/// the configured user and group. Holds the lockfile (if configured) and the
/// notification channel's write end.
///
/// Dropping this without calling [`notify_parent`](DaemonContext::notify_parent)
/// writes a failure message to the notification channel, causing the parent to
/// exit non-zero. Ending without dropping it, because a signal killed the
/// daemon or it called [`std::process::exit`], closes the channel with no
/// message, which the parent also reads as a failure. Only
/// [`exec`](DaemonContext::exec) tells the parent to read that close as
/// success. Dropping also removes the pidfile from disk: always while the
/// launcher still waits for readiness, otherwise when
/// [`cleanup_on_drop`](crate::DaemonConfig::cleanup_on_drop) is `true` (the
/// default).
///
/// Until the launcher hears readiness, the start can still fail. Dropping,
/// [`report_error`](DaemonContext::report_error), or a failed
/// [`exec`](DaemonContext::exec) then rolls the start back as a failed
/// `init` does: it removes the files the start created, gives chowned files
/// their owners back, and sends the launcher what it could not put back
/// (R170).
///
/// **Signal caveat:** `Drop` does not run when the process is killed by a
/// signal. To clean up the pidfile on `SIGTERM`/`SIGINT`, either call
/// [`cleanup_on_term_signals`](DaemonContext::cleanup_on_term_signals) once
/// (built-in handlers that unlink and re-raise), or install a signal handler
/// that exits the main loop cleanly so this context can drop — see the
/// [README](https://github.com/camercu/blivet#recipes) for an example
/// using [`signal_hook`](https://docs.rs/signal-hook).
///
/// The lock is released when this value is dropped.
///
#[non_exhaustive]
pub struct DaemonContext {
    /// The validated config, carried whole. The single source of truth for
    /// post-daemonization fields (pidfile, user, group, …) rather than
    /// mirroring each one into a parallel field set.
    config: DaemonConfig,
    /// The lock, once no launcher waits. While one does, the start's guard
    /// holds it, so a failure gives the lockfile its owner back (R170).
    lockfile: Option<Flock<OwnedFd>>,
    launcher: Launcher,
    /// The pidfile this start wrote, until [`cleanup`](Self::cleanup) takes
    /// it: removed only while its path still names that file.
    pidfile: Option<Removal>,
}

/// Whether a launcher waits on this daemon's start.
///
/// Three decisions read it: whether a failure removes the pidfile whatever
/// `cleanup_on_drop` says (R154), whether an error goes to stderr (R161), and
/// whether `Drop` writes to the channel. Each matches every variant, so a new
/// one fails to compile until each decision handles it.
enum Launcher {
    /// The launcher reads the channel for the outcome. After a failed readiness
    /// send from `notify_parent_or_report` the channel is spent but the start
    /// still never succeeded, so the state stays here.
    ///
    /// The guard holds what the start changed, for a failure to undo as an
    /// init failure does (R164); leaving this state any other way keeps it.
    ///
    /// Asserted unwind-safe, so the context stays `UnwindSafe`: each owner
    /// leaves its record as it is given back, and the ledger takes every
    /// token out before it runs one, so a panic part way through never leaves
    /// a half-run change to run again. The ledger's tokens after the
    /// panicking one are lost; none panics today.
    Waiting(NotifyChannel, std::panic::AssertUnwindSafe<AbortGuard>),
    /// The launcher was told the start succeeded, or `notify_parent` handed
    /// its failure to a caller that may keep running.
    Released,
    /// Foreground mode: there is no launcher.
    Foreground,
}

impl fmt::Debug for DaemonContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        /// Helper that prints the inner value or `"none"`, avoiding `Some(…)` noise.
        struct OptFmt<'a, T: fmt::Debug>(&'a Option<T>);
        impl<T: fmt::Debug> fmt::Debug for OptFmt<'_, T> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                match self.0 {
                    Some(v) => v.fmt(f),
                    None => f.write_str("none"),
                }
            }
        }

        f.debug_struct("DaemonContext")
            .field("lockfile", &OptFmt(&self.lockfile_fd().map(|_| "held")))
            .field(
                "notify_pipe",
                &OptFmt(&match self.launcher {
                    Launcher::Waiting(..) => Some("open"),
                    Launcher::Released | Launcher::Foreground => None,
                }),
            )
            .field("pidfile", &OptFmt(&self.config.pidfile))
            .field(
                "lockfile_path",
                &OptFmt(&self.config.effective_lockfile().cloned()),
            )
            .field("stdout", &OptFmt(&self.config.stdout))
            .field("stderr", &OptFmt(&self.config.stderr))
            .field("user", &OptFmt(&self.config.user))
            .field("group", &OptFmt(&self.config.group))
            .field("cleanup_on_drop", &self.config.cleanup_on_drop)
            .finish()
    }
}

impl DaemonContext {
    /// Builds a context from the validated config plus the runtime
    /// resources acquired during daemonization: the pidfile written, the held
    /// lockfile, and the launcher's: the notification channel's write end with
    /// what the start changed, `None` in foreground mode. The config-derived
    /// fields are cloned from `config`.
    pub(crate) fn new(
        config: &DaemonConfig,
        pidfile: Option<Removal>,
        lockfile: Option<Flock<OwnedFd>>,
        launcher: Option<(NotifyChannel, AbortGuard)>,
    ) -> Self {
        Self {
            config: config.clone(),
            lockfile,
            launcher: launcher.map_or(Launcher::Foreground, |(pipe, start)| {
                Launcher::Waiting(pipe, std::panic::AssertUnwindSafe(start))
            }),
            pidfile,
        }
    }

    /// The launcher was told the start succeeded, or a caller that may keep
    /// running has the failure: the start's changes stay, and the files it
    /// held only to undo them close.
    fn release(&mut self) {
        if let Launcher::Waiting(_, start) = &mut self.launcher {
            start.keep();
            self.lockfile = start.files.take_lock();
        }
        self.launcher = Launcher::Released;
    }

    /// Returns a borrowed reference to the lockfile fd, or `None` if no
    /// lock is held (no lockfile configured or derived, or locking disabled
    /// via [`DaemonConfig::no_lockfile`](crate::DaemonConfig::no_lockfile)).
    ///
    /// The returned fd has `O_CLOEXEC` set. [`exec`](Self::exec) clears it so
    /// the program keeps the lock; an `exec` of your own must clear it too.
    pub fn lockfile_fd(&self) -> Option<BorrowedFd<'_>> {
        match &self.launcher {
            Launcher::Waiting(_, start) => start.files.lock().map(|(_, flock)| flock.as_fd()),
            Launcher::Released | Launcher::Foreground => {
                self.lockfile.as_ref().map(|flock| flock.as_fd())
            }
        }
    }

    /// Sets whether [`cleanup`](DaemonContext::cleanup) runs automatically
    /// when this context is dropped.
    ///
    /// Overrides the value set by
    /// [`DaemonConfig::cleanup_on_drop`](crate::DaemonConfig::cleanup_on_drop).
    pub fn set_cleanup_on_drop(&mut self, cleanup: bool) {
        self.config.cleanup_on_drop = cleanup;
    }

    /// Removes the pidfile from disk (best-effort).
    ///
    /// The pidfile goes only while its path still names the file this daemon
    /// wrote. A file another process put there since stays, and so does a
    /// symlink, even one to the file. Only the pidfile is removed:
    /// standalone lockfiles are left on disk (the flock is released when
    /// this context is dropped).
    ///
    /// Errors are silently ignored — the daemon is shutting down and there
    /// is nothing useful to do with them. Safe to call multiple times
    /// (idempotent).
    ///
    /// Runs automatically on drop when
    /// [`cleanup_on_drop`](crate::DaemonConfig::cleanup_on_drop) is `true`
    /// (the default). Note that `Drop` **does not run** when the process is
    /// killed by a signal (`SIGTERM`, `SIGKILL`, etc.). To remove the pidfile
    /// on signal termination, call
    /// [`cleanup_on_term_signals`](Self::cleanup_on_term_signals) once, or
    /// install a signal handler (e.g., with
    /// [`signal_hook`](https://docs.rs/signal-hook)) that exits the main loop
    /// cleanly, allowing this context to drop or calling `cleanup()` explicitly.
    pub fn cleanup(&mut self) {
        if let Some(pidfile) = self.pidfile.take() {
            let _ = pidfile.restore();
        }
    }

    /// Installs handlers that remove the pidfile when `SIGINT` or `SIGTERM` is
    /// delivered, then re-raise so the process still terminates.
    ///
    /// Convenience wrapper over [`cleanup_on_signals`](Self::cleanup_on_signals)
    /// for the common case. This is the supported fix for the fact that
    /// [`cleanup`](Self::cleanup) does **not** run on signal termination
    /// (`Drop` is skipped when a signal kills the process), which otherwise
    /// leaves a stale pidfile after the usual `kill`/Ctrl-C shutdown.
    ///
    /// Opt-in: call once after [`daemonize`](crate::daemonize). No-op if no
    /// pidfile is configured.
    ///
    /// # Errors
    ///
    /// See [`cleanup_on_signals`](Self::cleanup_on_signals).
    pub fn cleanup_on_term_signals(&self) -> Result<(), DaemonizeError> {
        self.cleanup_on_signals(&[libc::SIGINT, libc::SIGTERM])
    }

    /// Installs async-signal-safe handlers that remove the pidfile when any of
    /// `signals` is delivered, then restore the default disposition and
    /// re-raise so the process terminates with a status reflecting the signal.
    ///
    /// `signals` are raw signal numbers (e.g. `15` for `SIGTERM`, or
    /// `libc::SIGTERM` if you depend on `libc`). For the usual termination
    /// signals prefer [`cleanup_on_term_signals`](Self::cleanup_on_term_signals),
    /// which needs no signal constants.
    ///
    /// The handler does nothing but `lstat` and `unlink` the pidfile and
    /// re-raise, so it is safe to run from signal context. Like
    /// [`cleanup`](Self::cleanup), it removes the pidfile only while its path
    /// still names the file this daemon wrote. Only the pidfile is removed; standalone
    /// lockfiles are left on disk (the flock releases when the process exits).
    ///
    /// One approach per signal: this replaces the signal's disposition, so it
    /// refuses a signal that already has a handler (one registered with
    /// [`signal_hook`](https://docs.rs/signal-hook), say) or is ignored. It also
    /// accepts only the catchable signals POSIX defines as terminating by
    /// default, except `SIGPIPE`, which reports a broken write rather than a
    /// request to stop:
    /// `SIGHUP`, `SIGINT`, `SIGQUIT`, `SIGTERM`, `SIGUSR1`, `SIGUSR2`,
    /// `SIGALRM`, `SIGVTALRM`, `SIGPROF`, `SIGXCPU`, `SIGXFSZ`, the crash
    /// signals (`SIGABRT`, `SIGBUS`, `SIGFPE`, `SIGILL`, `SIGSEGV`, `SIGSYS`,
    /// `SIGTRAP`), and the real-time signals on Linux and Android. The handler
    /// re-raises into the default action, so on a signal whose default does
    /// not end the process (`SIGCHLD`, or `SIGINFO` on the BSDs) it would
    /// remove the pidfile of a daemon that keeps running.
    ///
    /// Call this before any other thread installs signal handlers. The check
    /// and the install are separate steps, so a handler another thread
    /// registers between them is replaced. For a
    /// graceful shutdown, run your own signal loop instead and let this context
    /// drop, or call [`cleanup`](Self::cleanup) — see the
    /// [README](https://github.com/camercu/blivet#recipes).
    /// Registering a signal again replaces its pidfile target. Registrations
    /// for other signals keep their targets.
    ///
    /// Opt-in, and **library-only**: it has no effect for the `daemonize` CLI,
    /// whose `exec` of the target program resets all custom handlers to their
    /// default disposition. A process that `exec`s must clean up its own
    /// pidfile.
    ///
    /// No-op if no pidfile is configured, [`cleanup`](Self::cleanup) already
    /// removed it, or `signals` is empty.
    ///
    /// Call this once. Each call leaks a small, bounded copy of the pidfile
    /// path — kept live forever so the async-signal-safe handler can read it
    /// without touching freed memory — so repeated calls (e.g. in a loop) leak
    /// the prior copy each time.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::ValidationError`] if the pidfile path contains
    /// a NUL byte, if one of `signals` is not on the list above (which also
    /// refuses signals that cannot be caught, like `SIGKILL`, and invalid
    /// numbers), or if one already has a handler other than this method's or
    /// is ignored. The error names the signal. Every signal is checked before
    /// anything changes, so an `Err` leaves the process exactly as it was.
    pub fn cleanup_on_signals(&self, signals: &[i32]) -> Result<(), DaemonizeError> {
        let Some(ref pidfile) = self.pidfile else {
            return Ok(());
        };
        if signals.is_empty() {
            return Ok(());
        }
        let c_path = CString::new(pidfile.path().as_os_str().as_bytes())
            .map_err(|_| ErrorKind::ValidationError("pidfile path contains NUL byte".into()))?;
        crate::signals::install_pidfile_cleanup_signals(&c_path, pidfile.id(), signals)
            .map_err(|e| ErrorKind::ValidationError(format!("cleanup_on_signals: {e}")))?;
        Ok(())
    }

    /// Signals the parent that the daemon is ready.
    ///
    /// Writes the readiness message (`0x00 0x00`) to the notification channel
    /// and closes it. The parent reads this and exits 0.
    ///
    /// After this call, subsequent calls are no-ops (the channel is consumed).
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::NotifyFailed`] (exit code 71, `EX_OSERR`) if
    /// writing to the channel fails — e.g. the parent was killed before the
    /// daemon signalled. The write cannot raise SIGPIPE, whatever disposition
    /// the process has, so this is an error and not a death by signal.
    /// Returning `DaemonizeError` — rather than a
    /// bare `io::Error` — lets a `fn run() -> Result<(), DaemonizeError>` use
    /// `?` here without wrapping, and preserves the exit code via
    /// [`exit_code`](DaemonizeError::exit_code).
    #[must_use = "the parent process blocks until notified; ignoring this Result may leave it waiting"]
    pub fn notify_parent(&mut self) -> Result<(), DaemonizeError> {
        match &mut self.launcher {
            Launcher::Waiting(pipe, _) => {
                let sent = pipe.signal_ready();
                // Told, or the failure goes to a caller that may keep
                // running: either way this daemon reports nothing more.
                self.release();
                Ok(sent.map_err(ErrorKind::NotifyFailed)?)
            }
            Launcher::Released | Launcher::Foreground => Ok(()),
        }
    }

    /// Signals readiness like [`notify_parent`](Self::notify_parent), but on
    /// failure cleans up and `_exit`s with the `NotifyFailed` code (71) instead
    /// of returning a `Result`.
    ///
    /// Useful when there is nothing sensible to do on a notify failure but
    /// abort — it never returns on error, so the caller need not thread a
    /// `Result` through `main`. On success it returns normally.
    ///
    /// A failed readiness write closes the notification channel, and usually
    /// means the launcher is gone. The error goes to stderr instead (R161), the
    /// pidfile is removed whatever `cleanup_on_drop` says (R154), and a
    /// launcher still waiting exits 1, reading the closed channel as a failure.
    pub fn notify_parent_or_report(&mut self) {
        match &mut self.launcher {
            Launcher::Waiting(pipe, _) => match pipe.signal_ready() {
                Ok(()) => self.release(),
                // Still waiting, with the channel spent: the report sees a start
                // that never succeeded (R154) and prints its error (R161).
                Err(e) => self.report_error(&ErrorKind::NotifyFailed(e).into()),
            },
            Launcher::Released | Launcher::Foreground => {}
        }
    }

    /// Replaces the daemon with `program`, as the `daemonize` CLI does.
    ///
    /// Before `execvp`, it clears close-on-exec on the lockfile so the program
    /// keeps the lock, restores the default `SIGPIPE` disposition (daemonizing
    /// keeps the Rust runtime's ignored one, which would survive the exec), and
    /// tells the launcher an exec is pending. A successful exec closes the
    /// notification channel and the launcher exits 0. If the daemon dies
    /// between sending the marker and exec, the launcher sees the same close.
    /// A process the daemon forked earlier that has yet to exec holds a copy
    /// of the channel open, so the launcher waits for it to exit. `args` is
    /// the full argv, including `args[0]`. `execvp` searches `PATH` for a bare
    /// `program`.
    ///
    /// Never returns. If the exec fails, this reports the error like
    /// [`report_error`](Self::report_error): `ENOENT` and `EACCES` as
    /// [`ProgramNotFound`](ErrorKind::ProgramNotFound) (exit 66), any
    /// other errno as [`ExecFailed`](ErrorKind::ExecFailed) (exit 71).
    /// An empty `args` is refused before anything changes, as `ExecFailed`:
    /// a program run with no `argv[0]` can misread its arguments.
    pub fn exec<S: AsRef<CStr>>(mut self, program: &CStr, args: &[S]) -> ! {
        let err = self.try_exec(program, args);
        self.report_error(&err.into())
    }

    /// Everything [`exec`](Self::exec) does short of reporting: returns only
    /// if the exec did not happen, with the error to report.
    fn try_exec<S: AsRef<CStr>>(&mut self, program: &CStr, args: &[S]) -> ErrorKind {
        if args.is_empty() {
            return ErrorKind::ExecFailed(format!(
                "exec {}: args is empty; it must hold args[0] (R167)",
                program.to_string_lossy()
            ));
        }
        if let Some(lockfile) = self.lockfile_fd() {
            use nix::fcntl::{FcntlArg, FdFlag, fcntl};
            if let Err(e) = fcntl(lockfile, FcntlArg::F_SETFD(FdFlag::empty())) {
                return ErrorKind::ExecFailed(format!("clear close-on-exec on the lockfile: {e}"));
            }
        }
        // A broken pipe here means only that the launcher is gone: run the
        // program anyway (R157). The send cannot raise SIGPIPE (R165).
        match &mut self.launcher {
            Launcher::Waiting(pipe, _) => match pipe.signal_exec_pending() {
                Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => {
                    return ErrorKind::NotifyFailed(e);
                }
                _ => {}
            },
            Launcher::Released | Launcher::Foreground => {}
        }
        let caller_sigpipe = crate::signals::restore_default_sigpipe();
        let Err(errno) = nix::unistd::execvp(program, args);
        // The daemon reports instead of becoming the program: its own
        // disposition again (R127), not the default the program would have
        // had.
        caller_sigpipe.restore();
        let message = format!("exec {}: {errno}", program.to_string_lossy());
        exec_error(errno, message)
    }

    /// Reports an error to the parent process and exits.
    ///
    /// Removes the pidfile, then writes the error's exit code byte followed by
    /// the `Display` message to the notification channel, then calls `_exit()`.
    /// The parent reads this, prints the message to stderr, and exits with the
    /// code.
    ///
    /// Uses `libc::_exit` rather than `std::process::exit` to avoid running
    /// atexit handlers or flushing C stdio buffers inherited from the
    /// pre-fork parent, which could cause double-flush corruption or
    /// deadlocks.
    ///
    /// Because `_exit` bypasses [`Drop`], this replicates the drop-time pidfile
    /// cleanup itself: a daemon that aborts startup must not leave a stale
    /// pidfile behind, so while the launcher waits the pidfile goes whatever
    /// [`cleanup_on_drop`](crate::DaemonConfig::cleanup_on_drop) says. While
    /// the launcher waits, it also flushes stdout and rolls the start back,
    /// and the message gets one `rollback left` line per change the rollback
    /// could not put back (R170). If startup created the stderr log, the
    /// primary error goes there before rollback so the diagnostic survives
    /// a launcher disconnect.
    /// The launcher receives at most 65,535 bytes of the formatted error report.
    pub fn report_error(&mut self, err: &DaemonizeError) -> ! {
        let code = self.cleanup_and_signal_error(err);
        crate::sys::raw_exit(code as i32)
    }

    /// Removes the pidfile, signals the error to the parent, and returns the
    /// exit code — everything [`report_error`](Self::report_error) does except
    /// the terminal `_exit`. Split out so the observable sequence is testable
    /// in-process (calling `report_error` directly would kill the test).
    ///
    /// **Order matters**, and [`cleanup_then_signal`](Self::cleanup_then_signal)
    /// is where it is decided: cleanup runs *before* the parent is signaled.
    /// The parent unblocking is the synchronization point a caller waits on
    /// (e.g. the shell that ran `daemonize`, or a test observing the process
    /// exit), so any side effect that must be visible by then has to happen
    /// first. Signaling before cleanup let an observer see the parent exit
    /// while the pidfile was still being removed — a race.
    fn cleanup_and_signal_error(&mut self, err: &DaemonizeError) -> u8 {
        let logged = match &self.launcher {
            Launcher::Waiting(_, start) => start.log_start_error_before_exit(err),
            // No launcher to tell: say it on stderr instead of exiting with
            // only a code (R161).
            Launcher::Released | Launcher::Foreground => {
                crate::notify::print_on_stderr(err.report());
                false
            }
        };
        self.cleanup_then_signal(|pipe, left| pipe.signal_error_also(err, left, logged));
        err.exit_code()
    }

    /// Removes the pidfile, then tells the parent what happened.
    ///
    /// Both paths that write to the notification channel without a successful
    /// `notify_parent` — [`report_error`](Self::report_error) and [`Drop`] —
    /// go through here, so there is one ordering to get right instead of two
    /// that can drift apart. They did drift: `Drop` signalled first for long
    /// enough that a parent could wake to a pidfile still on disk, ten lines
    /// below the comment forbidding exactly that.
    ///
    /// A launcher still waiting means the start never succeeded. It rolls
    /// back as an init failure does, stdout flushed first so the log keeps
    /// what the daemon wrote, and `signal` gets what the rollback could not
    /// put back (R164). The pidfile goes whatever `cleanup_on_drop` says
    /// (R154).
    fn cleanup_then_signal(
        &mut self,
        signal: impl FnOnce(NotifyChannel, &[crate::RestoreFailure]),
    ) {
        let left = match &mut self.launcher {
            Launcher::Waiting(_, start) => Some(start.roll_back()),
            Launcher::Released | Launcher::Foreground => None,
        };
        if self.config.cleanup_on_drop || left.is_some() {
            self.cleanup();
        }
        match std::mem::replace(&mut self.launcher, Launcher::Released) {
            Launcher::Waiting(pipe, _) => signal(pipe, left.as_deref().unwrap_or_default()),
            Launcher::Released => {}
            Launcher::Foreground => self.launcher = Launcher::Foreground,
        }
    }

    /// Reports an application-level failure to the parent process and exits.
    ///
    /// Convenience wrapper over [`report_error`](Self::report_error) for the
    /// common case of surfacing your own startup error (e.g. a socket bind or
    /// database connect that failed during startup) without
    /// having to construct a [`DaemonizeError`] by hand. Equivalent to
    /// `self.report_error(&DaemonizeError::application(code, message))`.
    ///
    /// `code` is reported to the parent and used as the process exit
    /// code. A code of 0 is reported as 70. Pick a `sysexits.h` value such as
    /// `71` for `EX_OSERR` or `75` for `EX_TEMPFAIL`.
    ///
    /// ```no_run
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// # let config = blivet::DaemonConfig::new();
    /// # let mut ctx = blivet::daemonize(&config)?;
    /// let listener = match std::net::TcpListener::bind("0.0.0.0:80") {
    ///     Ok(l) => l,
    ///     Err(e) => ctx.report_error_msg(71, format!("bind failed: {e}")),
    /// };
    /// # let _ = listener;
    /// # ctx.notify_parent()?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn report_error_msg(&mut self, code: u8, message: impl Into<String>) -> ! {
        self.report_error(&ErrorKind::application(code, message).into())
    }
}

impl Drop for DaemonContext {
    fn drop(&mut self) {
        self.cleanup_then_signal(NotifyChannel::signal_unnotified);
    }
}

/// Maps an `execvp` errno to the reported error. `ENOENT` (program or script
/// interpreter missing) and `EACCES` (program not executable) both become
/// [`ErrorKind::ProgramNotFound`], matching the CLI's pre-fork path check,
/// so a missing or unusable program is exit 66 either way. Every other errno is
/// a genuine OS-level exec failure ([`ErrorKind::ExecFailed`], exit 71)
/// (R130).
fn exec_error(errno: nix::errno::Errno, message: String) -> ErrorKind {
    use nix::errno::Errno;
    match errno {
        Errno::ENOENT | Errno::EACCES => ErrorKind::ProgramNotFound(message),
        _ => ErrorKind::ExecFailed(message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Covers: R130
    #[test]
    fn exec_enoent_maps_to_program_not_found() {
        assert!(matches!(
            exec_error(nix::errno::Errno::ENOENT, "m".into()),
            ErrorKind::ProgramNotFound(_)
        ));
    }

    // Covers: R130
    #[test]
    fn exec_eacces_maps_to_program_not_found() {
        // A missing-or-unusable program is one exit code (66) in both path and
        // bare form; EACCES is the bare-form counterpart to the path-form X_OK
        // check.
        assert!(matches!(
            exec_error(nix::errno::Errno::EACCES, "m".into()),
            ErrorKind::ProgramNotFound(_)
        ));
    }

    // Covers: R130
    #[test]
    fn exec_other_errno_stays_exec_failed() {
        // Anything that is not "program missing/unusable" is a genuine OS error
        // (exit 71). E2BIG stands in for that class; it is not integration-
        // reachable, hence the unit test.
        assert!(matches!(
            exec_error(nix::errno::Errno::E2BIG, "m".into()),
            ErrorKind::ExecFailed(_)
        ));
    }

    use crate::test_support::{make_pipe, read_pipe, writer_with_no_reader};
    use std::io::Read;

    /// Build a context directly from a configured `DaemonConfig` plus the
    /// optional runtime resources. Mirrors `DaemonContext::new` without a
    /// parallel field set — tests configure via the real builder.
    fn ctx(
        config: &DaemonConfig,
        lockfile: Option<Flock<OwnedFd>>,
        notify_pipe: Option<NotifyChannel>,
    ) -> DaemonContext {
        // The file at the pidfile path is the one this start wrote. With
        // none there, an identity no file has: the pidfile is already gone.
        let pidfile = config.pidfile.as_deref().map(|path| {
            let id = nix::sys::stat::lstat(path)
                .map_or(crate::file_identity::FileId { dev: 0, ino: 0 }, |st| {
                    crate::file_identity::FileId::of(&st)
                });
            Removal::new(path, id, crate::steps::Created::Pidfile)
        });
        // A start that changed nothing a rollback undoes.
        let launcher = notify_pipe.map(|pipe| (pipe, AbortGuard::new(false)));
        DaemonContext::new(config, pidfile, lockfile, launcher)
    }

    // Covers: R157
    //
    // A launcher that is gone must not stop the hand-off: the daemon runs the
    // program anyway. Writing the exec marker into a channel with no reader,
    // after SIGPIPE was restored to its default, killed the daemon instead.
    #[test]
    fn exec_runs_the_program_when_the_launcher_is_gone() {
        let Some(output) = crate::test_support::isolated_output() else {
            let wr = writer_with_no_reader();
            let ctx = ctx(&DaemonConfig::new(), None, Some(NotifyChannel::new(wr)));
            ctx.exec(c"sh", &[c"sh", c"-c", c"exit 7"]);
        };
        assert_eq!(
            output.status.code(),
            Some(7),
            "the program did not run: {}",
            crate::test_support::subprocess_report(&output)
        );
    }

    // Covers: R157
    //
    // R127 keeps whatever SIGPIPE disposition the caller had, and a caller
    // may have restored the default. The marker write must still fail, not
    // kill the daemon, when the launcher is gone.
    #[test]
    fn exec_runs_the_program_when_the_launcher_is_gone_and_sigpipe_is_default() {
        let Some(output) = crate::test_support::isolated_output() else {
            crate::signals::restore_default_sigpipe();
            let wr = writer_with_no_reader();
            let ctx = ctx(&DaemonConfig::new(), None, Some(NotifyChannel::new(wr)));
            ctx.exec(c"sh", &[c"sh", c"-c", c"exit 7"]);
        };
        assert_eq!(
            output.status.code(),
            Some(7),
            "the program did not run: {}",
            crate::test_support::subprocess_report(&output)
        );
    }

    // Covers: R127, R128
    /// R128 sets the default SIGPIPE just before execvp. The daemon that goes
    /// on to report a failed exec runs with the caller's disposition again,
    /// here the Rust runtime's SIG_IGN.
    #[test]
    fn a_failed_exec_puts_the_callers_sigpipe_back() {
        if !crate::test_support::isolated() {
            return;
        }
        let mut ctx = ctx(&DaemonConfig::new(), None, None);

        let err = ctx.try_exec(c"/nonexistent_blivet_program", &[c"x"]);

        let now = crate::signals::disposition(libc::SIGPIPE).unwrap();
        assert!(matches!(err, ErrorKind::ProgramNotFound(_)), "{err:?}");
        assert_eq!(
            now.sa_sigaction,
            libc::SIG_IGN,
            "the default was left in place"
        );
    }

    // Covers: R127, R165
    //
    // The daemon keeps running after notify_parent, so the caller's SIGPIPE
    // disposition must stay as it was, and a gone launcher must still cost
    // only an error (ADR 0006).
    #[test]
    fn notify_parent_reports_a_gone_launcher_when_sigpipe_is_default() {
        if !crate::test_support::isolated() {
            return;
        }
        crate::signals::restore_default_sigpipe();
        let wr = writer_with_no_reader();
        let mut ctx = ctx(&DaemonConfig::new(), None, Some(NotifyChannel::new(wr)));
        assert!(matches!(
            ctx.notify_parent().as_ref().map_err(DaemonizeError::kind),
            Err(ErrorKind::NotifyFailed(_))
        ));
    }

    // Covers: R161
    #[test]
    fn report_error_reaches_stderr_when_the_launcher_is_gone_and_sigpipe_is_default() {
        let Some(output) = crate::test_support::isolated_output() else {
            crate::signals::restore_default_sigpipe();
            let wr = writer_with_no_reader();
            let mut ctx = ctx(&DaemonConfig::new(), None, Some(NotifyChannel::new(wr)));
            ctx.report_error(&DaemonizeError::application(75, "database unreachable"));
        };
        assert_eq!(
            (
                output.status.code(),
                String::from_utf8_lossy(&output.stderr)
                    .contains("application error: database unreachable")
            ),
            (Some(75), true),
            "{}",
            crate::test_support::subprocess_report(&output)
        );
    }

    // Covers: R154
    //
    // A failed readiness send takes the channel with it, yet the daemon never
    // started and is about to exit, so its pidfile must go even with
    // cleanup_on_drop off.
    #[test]
    fn notify_parent_or_report_removes_the_pidfile_when_the_launcher_is_gone() {
        let setup = || {
            let dir = tempfile::tempdir().unwrap();
            let pidfile = dir.path().join("test.pid");
            std::fs::write(&pidfile, "12345\n").unwrap();
            (dir, pidfile)
        };
        let (_dir, pidfile, output) = crate::test_support::isolated_output_with(setup, |pidfile| {
            let wr = writer_with_no_reader();
            let mut ctx = ctx(&pidfile_config(pidfile), None, Some(NotifyChannel::new(wr)));
            ctx.notify_parent_or_report();
        });
        assert_eq!(
            (output.status.code(), pidfile.exists()),
            (Some(71), false),
            "{}",
            crate::test_support::subprocess_report(&output)
        );
    }

    // Covers: R154
    //
    // Once the launcher was told, the daemon started: its pidfile stays when
    // cleanup_on_drop is off.
    #[test]
    fn a_notified_daemon_keeps_its_pidfile_without_cleanup_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("test.pid");
        std::fs::write(&pidfile, "12345\n").unwrap();
        let (rd, wr) = make_pipe();
        let mut ctx = ctx(
            &pidfile_config(&pidfile),
            None,
            Some(NotifyChannel::new(wr)),
        );
        ctx.notify_parent().unwrap();

        drop(ctx);

        drop(rd);
        assert!(pidfile.exists());
    }

    // Covers: R154
    //
    // A failed notify_parent hands its error to a caller that may keep
    // running, so the daemon counts as released: dropping it later honours
    // cleanup_on_drop instead of reporting a start that never succeeded.
    #[test]
    fn a_failed_notify_parent_releases_the_launcher() {
        if !crate::test_support::isolated() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("test.pid");
        std::fs::write(&pidfile, "12345\n").unwrap();
        let wr = writer_with_no_reader();
        let mut ctx = ctx(
            &pidfile_config(&pidfile),
            None,
            Some(NotifyChannel::new(wr)),
        );
        assert!(ctx.notify_parent().is_err());

        drop(ctx);

        assert!(pidfile.exists());
    }

    // Covers: R161
    //
    // The launcher already read success, so an error after it has no one to
    // reach but stderr.
    #[test]
    fn report_error_after_notify_prints_the_error() {
        let Some(output) = crate::test_support::isolated_output() else {
            let (rd, wr) = make_pipe();
            let mut ctx = ctx(&DaemonConfig::new(), None, Some(NotifyChannel::new(wr)));
            ctx.notify_parent().unwrap();
            drop(rd);
            ctx.report_error(&DaemonizeError::application(75, "database unreachable"));
        };
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("application error: database unreachable"),
            "{}",
            crate::test_support::subprocess_report(&output)
        );
    }

    // Covers: R161
    //
    // The failed send spent the channel, so the report that follows has nothing
    // to write into: the error must reach stderr instead of vanishing.
    #[test]
    fn notify_parent_or_report_prints_the_error_when_the_launcher_is_gone() {
        let Some(output) = crate::test_support::isolated_output() else {
            let wr = writer_with_no_reader();
            let mut ctx = ctx(&DaemonConfig::new(), None, Some(NotifyChannel::new(wr)));
            ctx.notify_parent_or_report();
            std::process::exit(0);
        };
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("failed to notify parent"),
            "{}",
            crate::test_support::subprocess_report(&output)
        );
    }

    // Covers: R167
    //
    // A program run with argc 0 sees no argv[0]; some read argv[1] as their
    // first argument, or worse (CVE-2021-4034). The empty argv is refused
    // before anything changes, as a failed exec.
    #[test]
    fn exec_refuses_an_empty_argv() {
        let Some(output) = crate::test_support::isolated_output() else {
            let ctx = ctx(&DaemonConfig::new(), None, None);
            ctx.exec::<&CStr>(c"true", &[]);
        };
        assert_eq!(
            (
                output.status.code(),
                String::from_utf8_lossy(&output.stderr).contains("args[0]")
            ),
            (Some(71), true),
            "{}",
            crate::test_support::subprocess_report(&output)
        );
    }

    // Covers: R157
    //
    // Only a broken pipe means the launcher is gone. Any other failure to
    // write the marker leaves a launcher that will read the closed channel as a
    // failed start, so running the program anyway would put a live daemon
    // behind a reported failure.
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "a test's own descriptor, not the sequence's"
    )]
    fn exec_stops_when_the_marker_cannot_be_written() {
        let Some(output) = crate::test_support::isolated_output() else {
            // Not a socket: the send fails with ENOTSOCK, not EPIPE.
            let not_a_socket = std::fs::File::open("/dev/null").unwrap().into();
            let ctx = ctx(
                &DaemonConfig::new(),
                None,
                Some(NotifyChannel::new(not_a_socket)),
            );
            ctx.exec(c"sh", &[c"sh", c"-c", c"exit 7"]);
        };
        assert_eq!(
            output.status.code(),
            Some(71),
            "{}",
            crate::test_support::subprocess_report(&output)
        );
    }

    // Covers: R157, R161
    //
    // A failed exec reports into the channel after SIGPIPE was restored to its
    // default; with the launcher gone that write must not kill the daemon
    // before it exits with the exec's code, and the message nobody read goes
    // to stderr.
    #[test]
    fn exec_failure_exits_with_its_code_when_the_launcher_is_gone() {
        let Some(output) = crate::test_support::isolated_output() else {
            let wr = writer_with_no_reader();
            let ctx = ctx(&DaemonConfig::new(), None, Some(NotifyChannel::new(wr)));
            ctx.exec(c"/nonexistent_blivet_program", &[c"x"]);
        };
        assert_eq!(
            (
                output.status.code(),
                String::from_utf8_lossy(&output.stderr)
                    .contains("exec /nonexistent_blivet_program")
            ),
            (Some(66), true),
            "{}",
            crate::test_support::subprocess_report(&output)
        );
    }

    // Covers: R161
    //
    // Foreground mode has no notification channel, so the error goes to stderr,
    // or `daemonize -f -- missing-program` exits 66 having said nothing.
    #[test]
    fn report_error_without_a_launcher_prints_the_error() {
        let Some(output) = crate::test_support::isolated_output() else {
            default_ctx().report_error(&DaemonizeError::application(75, "database unreachable"));
        };
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.code() == Some(75)
                && stderr.contains("application error: database unreachable"),
            "{}",
            crate::test_support::subprocess_report(&output)
        );
    }

    /// Context with all defaults and no runtime resources.
    fn default_ctx() -> DaemonContext {
        ctx(&DaemonConfig::new(), None, None)
    }

    // Covers: R40
    #[test]
    fn notify_parent_writes_success_byte() {
        let (rd, wr) = make_pipe();
        let mut ctx = ctx(&DaemonConfig::new(), None, Some(NotifyChannel::new(wr)));
        ctx.notify_parent().unwrap();
        assert_eq!(read_pipe(rd), crate::notify::SUCCESS);
    }

    #[test]
    fn notify_parent_or_report_writes_success_byte() {
        let (rd, wr) = make_pipe();
        let mut ctx = ctx(&DaemonConfig::new(), None, Some(NotifyChannel::new(wr)));
        ctx.notify_parent_or_report(); // success path returns normally
        assert_eq!(read_pipe(rd), crate::notify::SUCCESS);
    }

    #[test]
    fn cleanup_on_signals_noop_without_pidfile() {
        // No pidfile -> nothing to clean -> Ok and no handler installed
        // (so the test process's SIGTERM disposition is left untouched).
        let dctx = default_ctx();
        assert!(dctx.cleanup_on_signals(&[libc::SIGTERM]).is_ok());
        assert!(dctx.cleanup_on_term_signals().is_ok());
        // Empty signal list is also a no-op.
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = DaemonConfig::new();
        cfg.pidfile(dir.path().join("x.pid"));
        assert!(ctx(&cfg, None, None).cleanup_on_signals(&[]).is_ok());
    }

    #[test]
    fn cleanup_on_signals_uncatchable_signal_rejected() {
        if !crate::test_support::isolated() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = DaemonConfig::new();
        cfg.pidfile(dir.path().join("x.pid"));
        // SIGKILL cannot be caught, so the allowlist refuses it before any
        // sigaction: a refusal, not a failed install.
        let result = ctx(&cfg, None, None).cleanup_on_signals(&[libc::SIGKILL]);
        assert!(
            matches!(result.as_ref().map_err(DaemonizeError::kind), Err(ErrorKind::ValidationError(m))
                if m.starts_with("cleanup_on_signals: signal 9 ")),
            "{result:?}"
        );
    }

    // Covers: R149
    /// Another library's handler (signal-hook's, say) on one signal of the
    /// slice: the call is refused, names that signal, and changes nothing,
    /// not even the signals earlier in the slice.
    #[test]
    #[expect(
        unsafe_code,
        reason = "the isolated test installs a signal disposition through unsafe sigaction"
    )]
    fn cleanup_on_signals_refuses_a_signal_that_already_has_a_handler() {
        use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction};

        if !crate::test_support::isolated() {
            return;
        }
        extern "C" fn theirs(_: libc::c_int) {}
        let handler = SigAction::new(
            SigHandler::Handler(theirs),
            SaFlags::empty(),
            SigSet::empty(),
        );
        // SAFETY: the handler does nothing, so it is async-signal-safe.
        unsafe { sigaction(Signal::SIGUSR2, &handler) }.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = DaemonConfig::new();
        cfg.pidfile(dir.path().join("x.pid"));

        let result = ctx(&cfg, None, None).cleanup_on_signals(&[libc::SIGUSR1, libc::SIGUSR2]);

        let query = SigAction::new(SigHandler::SigDfl, SaFlags::empty(), SigSet::empty());
        // SAFETY: SIG_DFL and the do-nothing handler are async-signal-safe.
        let usr1 = unsafe { sigaction(Signal::SIGUSR1, &query) }.unwrap();
        // SAFETY: as above.
        let usr2 = unsafe { sigaction(Signal::SIGUSR2, &handler) }.unwrap();
        assert!(
            matches!(result.as_ref().map_err(DaemonizeError::kind), Err(ErrorKind::ValidationError(m)) if m.contains(&libc::SIGUSR2.to_string())),
            "{result:?}"
        );
        assert!(
            matches!(usr1.handler(), SigHandler::SigDfl),
            "SIGUSR1 was changed"
        );
        assert!(
            matches!(usr2.handler(), SigHandler::Handler(_)),
            "SIGUSR2 lost its handler"
        );
    }

    // Covers: R149
    /// An ignored signal is a choice too: installing over it would make the
    /// signal kill the process.
    #[test]
    #[expect(
        unsafe_code,
        reason = "the isolated test installs a signal disposition through unsafe sigaction"
    )]
    fn cleanup_on_signals_refuses_an_ignored_signal() {
        use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction};

        if !crate::test_support::isolated() {
            return;
        }
        let ignore = SigAction::new(SigHandler::SigIgn, SaFlags::empty(), SigSet::empty());
        // SAFETY: SIG_IGN runs no code.
        unsafe { sigaction(Signal::SIGHUP, &ignore) }.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = DaemonConfig::new();
        cfg.pidfile(dir.path().join("x.pid"));

        let result = ctx(&cfg, None, None).cleanup_on_signals(&[libc::SIGHUP]);

        assert!(
            matches!(result.as_ref().map_err(DaemonizeError::kind), Err(ErrorKind::ValidationError(m)) if m.contains(&libc::SIGHUP.to_string())),
            "{result:?}"
        );
    }

    // Covers: R151
    /// SIGCHLD is ignored by default: a handler that unlinks the pidfile and
    /// re-raises would delete a running daemon's pidfile at its first child
    /// exit, and the daemon would carry on.
    #[test]
    fn cleanup_on_signals_refuses_a_signal_that_does_not_terminate() {
        if !crate::test_support::isolated() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = DaemonConfig::new();
        cfg.pidfile(dir.path().join("x.pid"));

        let result = ctx(&cfg, None, None).cleanup_on_signals(&[libc::SIGCHLD]);

        assert!(
            matches!(result.as_ref().map_err(DaemonizeError::kind), Err(ErrorKind::ValidationError(m)) if m.contains(&libc::SIGCHLD.to_string())),
            "{result:?}"
        );
    }

    // Covers: R149
    #[test]
    fn cleanup_on_signals_may_replace_its_own_handler() {
        if !crate::test_support::isolated() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = DaemonConfig::new();
        cfg.pidfile(dir.path().join("x.pid"));
        let ctx = ctx(&cfg, None, None);

        ctx.cleanup_on_signals(&[libc::SIGTERM]).unwrap();
        let again = ctx.cleanup_on_signals(&[libc::SIGTERM]);

        assert!(again.is_ok(), "{again:?}");
        let current = crate::signals::disposition(libc::SIGTERM).unwrap();
        assert_eq!(
            current.sa_sigaction,
            crate::signals::pidfile_cleanup_handler as extern "C" fn(i32) as usize,
            "SIGTERM is no longer the cleanup handler"
        );
    }

    /// Installs real handlers with `install` and raises `sig`, so it must run
    /// in its own process: the isolated child dies from the signal, then the
    /// parent asserts the handler removed the pidfile and the child ended
    /// *via* `sig` (proving the re-raise).
    fn assert_handler_removes_pidfile(install: fn(&DaemonContext), sig: nix::sys::signal::Signal) {
        use std::os::unix::process::ExitStatusExt;
        let setup = || {
            let dir = tempfile::tempdir().unwrap();
            let pidfile = dir.path().join("daemon.pid");
            (dir, pidfile)
        };
        let (_dir, pidfile, output) = crate::test_support::isolated_output_with(setup, |path| {
            std::fs::write(&path, "123").unwrap();
            let mut cfg = DaemonConfig::new();
            // Only the handler may remove the pidfile: the context's own drop
            // would hide a handler that never ran.
            cfg.pidfile(&path).cleanup_on_drop(false);
            let ctx = ctx(&cfg, None, None);
            install(&ctx);
            nix::sys::signal::raise(sig).unwrap();
            unreachable!("should have been killed by the re-raised {sig}");
        });

        assert_eq!(
            output.status.signal(),
            Some(sig as i32),
            "child should terminate via the re-raised {sig}; {}",
            crate::test_support::subprocess_report(&output)
        );
        assert!(
            !pidfile.exists(),
            "handler should have removed the pidfile before re-raising"
        );
    }

    // Covers: R72
    /// The signal handler, too, removes only the file this daemon wrote.
    #[test]
    fn the_signal_handler_leaves_a_pidfile_another_process_replaced() {
        use std::os::unix::process::ExitStatusExt;
        let setup = || {
            let dir = tempfile::tempdir().unwrap();
            let pidfile = dir.path().join("daemon.pid");
            (dir, pidfile)
        };
        let (_dir, pidfile, output) = crate::test_support::isolated_output_with(setup, |path| {
            std::fs::write(&path, "123").unwrap();
            let mut cfg = DaemonConfig::new();
            cfg.pidfile(&path).cleanup_on_drop(false);
            let ctx = ctx(&cfg, None, None);
            ctx.cleanup_on_signals(&[libc::SIGTERM]).unwrap();
            replace_with_another_file(std::path::Path::new(&path));
            nix::sys::signal::raise(nix::sys::signal::Signal::SIGTERM).unwrap();
            unreachable!("should have been killed by the re-raised SIGTERM");
        });

        assert_eq!(
            output.status.signal(),
            Some(libc::SIGTERM),
            "{}",
            crate::test_support::subprocess_report(&output)
        );
        assert_eq!(std::fs::read_to_string(&pidfile).unwrap(), "999\n");
    }

    #[test]
    fn cleanup_on_signals_removes_pidfile_on_signal() {
        assert_handler_removes_pidfile(
            |ctx| ctx.cleanup_on_signals(&[libc::SIGTERM]).unwrap(),
            nix::sys::signal::Signal::SIGTERM,
        );
    }

    // Covers: R72, R129
    #[test]
    fn cleanup_on_signals_keeps_disjoint_registrations() {
        use std::os::unix::process::ExitStatusExt;

        let setup = || {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().to_owned();
            (dir, path)
        };
        let (_dir, path, output) = crate::test_support::isolated_output_with(setup, |path| {
            let path = std::path::PathBuf::from(path);
            let first = path.join("first.pid");
            let second = path.join("second.pid");
            std::fs::write(&first, "123").unwrap();
            std::fs::write(&second, "123").unwrap();
            let first = ctx(&pidfile_config(first), None, None);
            let second = ctx(&pidfile_config(second), None, None);
            first.cleanup_on_signals(&[libc::SIGUSR1]).unwrap();
            second.cleanup_on_signals(&[libc::SIGUSR2]).unwrap();
            nix::sys::signal::raise(nix::sys::signal::Signal::SIGUSR1).unwrap();
            unreachable!("the re-raised SIGUSR1 should terminate the child");
        });

        assert_eq!(output.status.signal(), Some(libc::SIGUSR1));
        assert!(!path.join("first.pid").exists());
        assert!(path.join("second.pid").exists());
    }

    // The wrapper's whole value is that a caller names no signal constants, so
    // both signals it picks are part of the contract. SIGTERM had a test and
    // SIGINT did not, which left half the set free to be dropped silently —
    // and Ctrl-C is the half a developer meets first.
    #[test]
    fn cleanup_on_term_signals_installs_sigint_handler() {
        assert_handler_removes_pidfile(
            |ctx| ctx.cleanup_on_term_signals().unwrap(),
            nix::sys::signal::Signal::SIGINT,
        );
    }

    // Through the convenience wrapper: it must actually install handlers for
    // the standard termination signals, not just return Ok.
    #[test]
    fn cleanup_on_term_signals_installs_sigterm_handler() {
        assert_handler_removes_pidfile(
            |ctx| ctx.cleanup_on_term_signals().unwrap(),
            nix::sys::signal::Signal::SIGTERM,
        );
    }

    #[test]
    fn notify_parent_idempotent() {
        let (_rd, wr) = make_pipe();
        let mut ctx = ctx(&DaemonConfig::new(), None, Some(NotifyChannel::new(wr)));
        ctx.notify_parent().unwrap();
        ctx.notify_parent().unwrap();
    }

    // Covers: R41, R117
    #[test]
    fn drop_writes_failure_when_not_notified() {
        let (rd, wr) = make_pipe();
        {
            let _ctx = ctx(&DaemonConfig::new(), None, Some(NotifyChannel::new(wr)));
        }

        assert_eq!(
            crate::notify::decode(&read_pipe(rd)),
            crate::notify::Outcome::Failure {
                code: 1,
                message: "daemon exited without signaling readiness".into(),
            }
        );
    }

    // Covers: R143
    #[test]
    fn drop_removes_pidfile_before_signaling_parent() {
        // The parent wakes on the channel byte, so anything that must be true
        // by then has to happen before the write. An observer that checks the
        // instant the byte arrives can never see the pidfile when the order is
        // right: the unlink happens-before the write, which happens-before the
        // read. `Drop` had the two the wrong way round and nothing noticed,
        // because the sibling test below asserts only that the pidfile is gone
        // once the call has returned, by which time either order has removed
        // it. Both paths share `cleanup_then_signal`, so this pins both for as
        // long as they do.
        for _ in 0..20 {
            let dir = tempfile::tempdir().unwrap();
            let pidfile = dir.path().join("daemon.pid");
            std::fs::write(&pidfile, "123").unwrap();

            let (rd, wr) = make_pipe();
            let mut cfg = DaemonConfig::new();
            cfg.pidfile(&pidfile);

            let observer = {
                let pidfile = pidfile.clone();
                std::thread::spawn(move || {
                    let mut byte = [0u8; 1];
                    let mut pipe = std::fs::File::from(rd);
                    pipe.read_exact(&mut byte).expect("the failure byte");
                    pidfile.exists()
                })
            };

            drop(ctx(&cfg, None, Some(NotifyChannel::new(wr))));

            assert!(
                !observer.join().unwrap(),
                "the parent woke to a pidfile that was still on disk"
            );
        }
    }

    // Covers: R118
    #[test]
    fn report_error_removes_pidfile_before_signaling_parent() {
        if !crate::test_support::isolated() {
            return;
        }
        // Regression for a fork race: the pidfile must be gone by the time the
        // parent is signaled, since an observer (shell/test) wakes on that
        // signal. Tested in-process via cleanup_and_signal_error (report_error
        // itself would _exit and kill the test). Real pipe + real tempfile, no
        // mocks: after signaling, the pidfile is already removed.
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("daemon.pid");
        std::fs::write(&pidfile, "123").unwrap();

        let (rd, wr) = make_pipe();
        let mut cfg = DaemonConfig::new();
        cfg.pidfile(&pidfile);
        let mut ctx = ctx(&cfg, None, Some(NotifyChannel::new(wr)));

        let code = ctx.cleanup_and_signal_error(&ErrorKind::ExecFailed("boom".into()).into());

        assert_eq!(code, 71, "ExecFailed maps to exit 71");
        assert!(
            !pidfile.exists(),
            "pidfile must be removed before the parent is signaled"
        );
        assert_eq!(
            crate::notify::decode(&read_pipe(rd)),
            crate::notify::Outcome::Failure {
                code: 71,
                message: "exec failed: boom".into(),
            },
            "the error is signaled to the parent"
        );
    }

    /// A start whose rollback cannot put one change back.
    fn start_leaving(failure: &str) -> AbortGuard {
        let mut start = AbortGuard::new(false);
        let left = crate::RestoreFailure::new(
            crate::ChangedState::OutputFile,
            std::io::Error::other(failure.to_owned()),
        );
        start
            .ledger
            .record_lasting(crate::steps::Saved::Left(left))
            .unwrap();
        start
    }

    // Covers: R160, R164, R170
    /// A failure reported while the launcher waits undoes the start, and the
    /// launcher hears what the rollback could not put back after the error.
    #[test]
    fn report_error_before_readiness_tells_the_launcher_what_the_rollback_left() {
        if !crate::test_support::isolated() {
            return;
        }
        let (rd, wr) = make_pipe();
        let launcher = Some((NotifyChannel::new(wr), start_leaving("disk gone")));
        let mut ctx = DaemonContext::new(&DaemonConfig::new(), None, None, launcher);

        ctx.cleanup_and_signal_error(&ErrorKind::ExecFailed("boom".into()).into());

        assert_eq!(
            crate::notify::decode(&read_pipe(rd)),
            crate::notify::Outcome::Failure {
                code: 71,
                message: "exec failed: boom\nrollback left output file: disk gone".into(),
            }
        );
    }

    // Covers: R154
    //
    // A launcher still waiting means the start never succeeded: its pidfile
    // names a daemon that is not running, whatever cleanup_on_drop says.
    #[test]
    fn a_failed_start_removes_the_pidfile_even_without_cleanup_on_drop() {
        if !crate::test_support::isolated() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("daemon.pid");
        std::fs::write(&pidfile, "123").unwrap();

        let (_rd, wr) = make_pipe();
        let mut ctx = ctx(
            &pidfile_config(&pidfile),
            None,
            Some(NotifyChannel::new(wr)),
        );

        ctx.cleanup_and_signal_error(&ErrorKind::ExecFailed("boom".into()).into());

        assert!(!pidfile.exists(), "a failed start left its pidfile");
    }

    // Covers: R77
    #[test]
    fn report_error_after_readiness_respects_cleanup_on_drop_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("daemon.pid");
        std::fs::write(&pidfile, "123").unwrap();
        let mut ctx = ctx(&pidfile_config(&pidfile), None, None);

        ctx.cleanup_and_signal_error(&ErrorKind::ExecFailed("boom".into()).into());

        assert!(pidfile.exists(), "cleanup_on_drop=false keeps the pidfile");
    }

    #[test]
    fn drop_no_write_after_notify() {
        let (rd, wr) = make_pipe();
        {
            let mut ctx = ctx(&DaemonConfig::new(), None, Some(NotifyChannel::new(wr)));
            ctx.notify_parent().unwrap();
        }
        assert_eq!(read_pipe(rd), crate::notify::SUCCESS);
    }

    #[test]
    fn debug_format() {
        let ctx = default_ctx();
        let debug = format!("{:?}", ctx);
        assert!(
            debug.contains("none"),
            "all-None ctx should show 'none': {debug}"
        );
        assert!(
            !debug.contains("Some"),
            "should not contain 'Some': {debug}"
        );
        assert!(
            !debug.contains("None"),
            "should not contain 'None': {debug}"
        );
    }

    #[test]
    fn notify_parent_noop_without_pipe() {
        let mut ctx = default_ctx();
        assert!(ctx.notify_parent().is_ok());
    }

    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "a test probe; no stdio slot is in play"
    )]
    fn lockfile_fd_returns_some_with_lockfile() {
        use nix::fcntl::{Flock, FlockArg, OFlag, open};
        use nix::sys::stat::Mode;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.lock");
        let fd = open(
            &path,
            OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_CLOEXEC,
            Mode::from_bits_truncate(0o644),
        )
        .unwrap();
        let flock = Flock::lock(fd, FlockArg::LockExclusiveNonblock).unwrap();
        let ctx = ctx(&DaemonConfig::new(), Some(flock), None);
        assert!(ctx.lockfile_fd().is_some());
        drop(ctx);
    }

    // Covers: R54 — dropping the context releases the held flock, so the
    // lockfile can be re-acquired afterward.
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "a test probe; no stdio slot is in play"
    )]
    fn drop_releases_lockfile() {
        use nix::fcntl::{Flock, FlockArg, OFlag, open};
        use nix::sys::stat::Mode;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.lock");
        let open_lockfile = || {
            open(
                &path,
                OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_CLOEXEC,
                Mode::from_bits_truncate(0o644),
            )
            .unwrap()
        };

        // Hold the lock inside a context.
        let flock = Flock::lock(open_lockfile(), FlockArg::LockExclusiveNonblock).unwrap();
        let ctx = ctx(&DaemonConfig::new(), Some(flock), None);

        // While held, a second exclusive lock on the same file is refused.
        let held = Flock::lock(open_lockfile(), FlockArg::LockExclusiveNonblock);
        assert!(held.is_err(), "lock should be held while context is alive");
        drop(held);

        // Dropping the context releases the lock; it can now be re-acquired.
        drop(ctx);
        let reacquired = Flock::lock(open_lockfile(), FlockArg::LockExclusiveNonblock);
        assert!(
            reacquired.is_ok(),
            "lock should be released after the context is dropped"
        );
    }

    #[test]
    fn lockfile_fd_returns_none_without_lockfile() {
        let ctx = default_ctx();
        assert!(ctx.lockfile_fd().is_none());
    }

    // Covers: R120
    #[test]
    fn context_stores_config_fields() {
        let mut config = DaemonConfig::new();
        config
            .pidfile("/var/run/test.pid")
            .lockfile("/var/run/test.lock")
            .stdout("/var/log/test.out")
            .stderr("/var/log/test.err")
            .user("nobody")
            .group("nogroup");
        let ctx = ctx(&config, None, None);
        let debug = format!("{:?}", ctx);
        assert!(debug.contains("test.pid"));
        assert!(debug.contains("nobody"));
        assert!(debug.contains("nogroup"));
    }

    /// Config carrying a pidfile, with `cleanup_on_drop` disabled so tests
    /// control cleanup explicitly.
    fn pidfile_config(pidfile: impl Into<std::path::PathBuf>) -> DaemonConfig {
        let mut config = DaemonConfig::new();
        config.pidfile(pidfile).cleanup_on_drop(false);
        config
    }

    #[test]
    fn error_display_group_not_found() {
        let err = crate::ErrorKind::GroupNotFound("nobody".into());
        assert_eq!(err.to_string(), "group not found: nobody");
    }

    #[test]
    fn error_display_chown_error() {
        let err = crate::ErrorKind::ChownError("/a/foo: permission denied".into());
        assert_eq!(err.to_string(), "chown error: /a/foo: permission denied");
    }

    // --- cleanup ---

    // Covers: R72
    #[test]
    fn cleanup_removes_pidfile() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("test.pid");
        std::fs::write(&pidfile, "12345\n").unwrap();

        let mut ctx = ctx(&pidfile_config(&pidfile), None, None);
        ctx.cleanup();
        assert!(!pidfile.exists(), "pidfile should be removed after cleanup");
    }

    /// Puts another file at `pidfile`, created while the first still exists
    /// so the two cannot share an inode.
    fn replace_with_another_file(pidfile: &std::path::Path) {
        let other = pidfile.with_extension("other");
        std::fs::write(&other, "999\n").unwrap();
        std::fs::rename(&other, pidfile).unwrap();
    }

    // Covers: R72
    /// Only the file this daemon wrote is its to remove: a pidfile another
    /// process put at the path since stays.
    #[test]
    fn cleanup_leaves_a_pidfile_another_process_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("test.pid");
        std::fs::write(&pidfile, "12345\n").unwrap();
        let mut ctx = ctx(&pidfile_config(&pidfile), None, None);

        replace_with_another_file(&pidfile);
        ctx.cleanup();

        assert_eq!(std::fs::read_to_string(&pidfile).unwrap(), "999\n");
    }

    // Covers: R72
    /// A symlink at the path is not the file this daemon wrote, even one to
    /// it: removing it would hide the file it points to.
    #[test]
    fn cleanup_leaves_a_symlink_put_at_the_pidfile_path() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("test.pid");
        std::fs::write(&pidfile, "12345\n").unwrap();
        let mut ctx = ctx(&pidfile_config(&pidfile), None, None);

        let moved = dir.path().join("moved.pid");
        std::fs::rename(&pidfile, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &pidfile).unwrap();
        ctx.cleanup();

        assert!(
            pidfile.symlink_metadata().is_ok(),
            "cleanup removed the symlink"
        );
    }

    // Covers: R73
    #[test]
    fn cleanup_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("test.pid");
        std::fs::write(&pidfile, "12345\n").unwrap();

        let mut ctx = ctx(&pidfile_config(&pidfile), None, None);
        ctx.cleanup();
        ctx.cleanup(); // second call should not panic
        assert!(!pidfile.exists());
    }

    #[test]
    fn cleanup_noop_without_pidfile() {
        let mut config = DaemonConfig::new();
        config.cleanup_on_drop(false);
        let mut ctx = ctx(&config, None, None);
        ctx.cleanup(); // should not panic
    }

    // Covers: R74
    #[test]
    fn cleanup_ignores_missing_pidfile() {
        let mut ctx = ctx(&pidfile_config("/nonexistent_xyz/test.pid"), None, None);
        ctx.cleanup(); // best-effort, should not panic
    }

    // Covers: R19, R76
    #[test]
    fn drop_cleans_up_when_configured() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("test.pid");
        std::fs::write(&pidfile, "12345\n").unwrap();

        {
            let mut config = DaemonConfig::new();
            config.pidfile(&pidfile); // cleanup_on_drop defaults to true
            let _ctx = ctx(&config, None, None);
        }
        assert!(!pidfile.exists(), "pidfile should be removed on drop");
    }

    // Covers: R77
    #[test]
    fn drop_skips_cleanup_when_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("test.pid");
        std::fs::write(&pidfile, "12345\n").unwrap();

        {
            let _ctx = ctx(&pidfile_config(&pidfile), None, None);
        }
        assert!(
            pidfile.exists(),
            "pidfile should survive drop when cleanup_on_drop=false"
        );
    }

    // Covers: R78
    #[test]
    fn set_cleanup_on_drop_overrides_config() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("test.pid");
        std::fs::write(&pidfile, "12345\n").unwrap();

        {
            let mut ctx = ctx(&pidfile_config(&pidfile), None, None);
            ctx.set_cleanup_on_drop(true);
        }
        assert!(
            !pidfile.exists(),
            "pidfile should be removed after runtime override"
        );
    }

    // Covers: R75
    #[test]
    fn cleanup_leaves_standalone_lockfile() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("test.pid");
        let lockfile_path = dir.path().join("test.lock");
        std::fs::write(&pidfile, "12345\n").unwrap();
        std::fs::write(&lockfile_path, "").unwrap();

        let mut config = pidfile_config(&pidfile);
        config.lockfile(&lockfile_path);
        let mut ctx = ctx(&config, None, None);
        ctx.cleanup();
        assert!(!pidfile.exists(), "pidfile should be removed");
        assert!(
            lockfile_path.exists(),
            "standalone lockfile should be left on disk"
        );
    }
}
