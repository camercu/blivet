//! A correct, full-featured Unix daemon library and CLI for Rust.
//!
//! A [blivet] is the "impossible fork" optical illusion, also known as the
//! devil's fork. Daemons are created by forking — and this crate
//! performs the impossible double-fork to do it correctly.
//!
//! This crate provides a library and CLI tool for daemonizing processes on Unix
//! systems. It performs a double-fork, resets signal dispositions and
//! mask, and uses a notification channel so the parent can wait for daemon
//! readiness. When a user or group is configured, the daemon switches to it
//! before `daemonize()` returns; work that needs the original privileges runs
//! inside the call, through [`daemonize_with`].
//!
//! [blivet]: https://en.wikipedia.org/wiki/Impossible_trident
//!
//! # Example
//!
//! ```no_run
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use blivet::{DaemonConfig, daemonize};
//!
//! let mut config = DaemonConfig::new();
//! config.pidfile("/var/run/foo.pid").chdir("/var/lib/foo");
//!
//! let mut ctx = daemonize(&config)?;
//! // ... application initialization ...
//! ctx.notify_parent()?;
//! // daemon process continues here
//! # Ok(())
//! # }
//! ```
//!
//! # Choosing an entry point
//!
//! There are two entry points, each with a `_with` form that also runs a
//! privileged `init` closure inside the call, after the fork and before the
//! identity switch ([`daemonize_with`], [`daemonize_with_unchecked`]):
//!
//! - [`daemonize`] is the safe default: it verifies the process is
//!   single-threaded for you, so no `unsafe` is needed. It exists wherever the
//!   kernel's own thread count can be read — see
//!   [Platform support](#platform-support). On any other target it is a
//!   `#[deprecated]` stub that never daemonizes — a hard compile error under
//!   `-D warnings` / `#![deny(deprecated)]`; use [`daemonize_unchecked`] there.
//! - [`daemonize_unchecked`] is `unsafe` and available on all Unix platforms:
//!   you must guarantee the process is single-threaded at the call site (see
//!   [Threads and async runtimes](#threads-and-async-runtimes)).
//!
//! Most callers want [`daemonize`]:
//!
//! ```no_run
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! # let config = blivet::DaemonConfig::new();
//! let mut ctx = blivet::daemonize(&config)?;
//! # ctx.notify_parent()?;
//! # Ok(())
//! # }
//! ```
//!
#![doc = include_str!(concat!(env!("OUT_DIR"), "/entry_point_cfg.md"))]
//!
//! # Platform support
//!
#![doc = include_str!(concat!(env!("OUT_DIR"), "/platform_support.md"))]
//!
//! # Threads and async runtimes
//!
//! Daemonizing forks, and forking a multithreaded process is unsound:
//! mutexes held by other threads stay locked forever in the child. Switching
//! user is also thread-unsafe, because it calls `setenv`
//! (`USER`/`HOME`/`LOGNAME`). Both happen inside the daemonize call, so the
//! call is the single-threaded window:
//!
//! ```text
//! daemonize_with(|| init)  <- fork, init, switch
//! │ threads, async, accept loops OK
//! notify_parent()          <- writes readiness
//! ```
//!
//! [`daemonize`] and [`daemonize_with`] check for you: at the call they panic
//! if threads are running, and after `init`, when an identity switch to a user
//! follows, they fail with [`ErrorKind::InitLeftThreads`], which reaches
//! the launcher. An `init` may start threads only if it joins them before it
//! returns.
//! [`daemonize_unchecked`] and [`daemonize_with_unchecked`] are the `unsafe`
//! opt-outs. [`notify_parent`](DaemonContext::notify_parent) itself is
//! thread-safe.
//!
//! # Output and the working directory
//!
//! Two `daemonize(1)`-standard defaults bite the unwary: stdout/stderr go to
//! `/dev/null` (a `println!` vanishes), and the working directory becomes `/`
//! (relative paths resolve against `/` and usually fail). Use absolute paths;
//! see [`stdout`](DaemonConfig::stdout) / [`stderr`](DaemonConfig::stderr) /
//! [`chdir`](DaemonConfig::chdir) to change them.
//!
//! # Inherited file descriptors
//!
//! The Rust library preserves inherited descriptors numbered 3 and above by
//! default. The `daemonize` CLI closes them before exec. In Rust, request a
//! sweep with [`DaemonConfig::close_fds`] and use an unchecked entry point
//! only if you can uphold its descriptor ownership contract.
//!
//! # Signals
//!
//! Daemonization resets every signal disposition to its default and clears
//! the signal mask — with one exception: **SIGPIPE is preserved**. The Rust
//! runtime ignores SIGPIPE so writes to a closed pipe or socket return
//! [`ErrorKind::BrokenPipe`](std::io::ErrorKind::BrokenPipe) instead of
//! killing the process, and that guarantee survives [`daemonize`]. (The
//! `daemonize` CLI restores the default disposition just before `exec`, so
//! spawned programs still start with conventional signal state.)
//! Whatever disposition you keep, blivet's own messages to the launcher
//! cannot raise SIGPIPE: they go over a socket sent with `MSG_NOSIGNAL`.
//!
//! # Pidfile cleanup on signals
//!
//! `Drop` **does not run** when a signal kills the process (how daemons are
//! normally stopped), so the auto-cleanup from
//! [`cleanup_on_drop`](DaemonConfig::cleanup_on_drop) leaves a stale pidfile.
//! Call [`cleanup_on_term_signals`](DaemonContext::cleanup_on_term_signals)
//! once, or run your own shutdown loop and let the context drop — see
//! `examples/echo_server.rs`.
//!
//! # Exit codes
//!
//! [`DaemonizeError::exit_code`] maps each error to a `sysexits.h` code — see
//! [`ErrorKind`] for the table — but `fn main() -> Result<(), E>` ignores it
//! and exits **1**. To surface the codes, call `exit_code()` yourself. To
//! report a failure from your own init code (e.g. a socket bind) with a chosen
//! code, use [`WithExitCode`] or [`DaemonizeError::application`] in `init`, or call
//! [`report_error_msg`](DaemonContext::report_error_msg) after the call.
//!
//! # Privileged init
//!
//! Many daemons need root during startup, to bind a privileged port or open
//! root-owned files, but should run unprivileged afterward. Configure the
//! [`user`](DaemonConfig::user) and [`group`](DaemonConfig::group) and do that
//! work in [`daemonize_with`]'s `init`. It runs in the daemon after the
//! pidfile lock, so a second instance fails before its `init` runs. Then
//! blivet chowns the pidfile, lockfile, and logs to the target user (opt out
//! with [`chown_paths`](DaemonConfig::chown_paths)) and switches to it before
//! returning. See ADR 0004 for why `init` runs inside the call.
//!
//! ```no_run
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use blivet::{daemonize_with, DaemonConfig, WithExitCode};
//!
//! let mut config = DaemonConfig::new();
//! config.pidfile("/var/run/foo.pid").user("nobody").group("nogroup");
//!
//! let (mut ctx, listener) = daemonize_with(&config, || {
//!     // Still root, holding the lock.
//!     std::net::TcpListener::bind("0.0.0.0:80").with_exit_code(71)
//! })?;
//!
//! // Running as "nobody" with the socket still open.
//! ctx.notify_parent()?;
//! # drop(listener);
//! # Ok(())
//! # }
//! ```

#![deny(unsafe_code)]
// The rustdoc is the API reference: docs/SPEC.md points at it.
#![deny(missing_docs)]
// `exit` skips every pending `Drop`, the abort guard's among them (R150),
// and `mem::forget` leaks a guard without running its `Drop`. The library
// calls neither; tests may, from subprocesses of their own.
#![cfg_attr(not(test), deny(clippy::exit, clippy::mem_forget))]

// Daemonizing is fork, setsid, signals, and file descriptors — there is no
// non-Unix fallback to take, and without this the failure is a wall of type
// errors from inside `nix` that never says why.
#[cfg(not(unix))]
compile_error!(concat!(
    "blivet daemonizes a Unix process, and ",
    env!("BLIVET_TARGET"),
    " is not Unix."
));

// Every item below is Unix-only, so a non-Unix build of the library stops at
// the `compile_error!` above instead of adding the wall of type errors from
// inside `nix` that it exists to replace. `just check-non-unix` holds that
// property, and holds it for the library alone — the `cfg(test)` modules below
// are not gated, so a non-Unix `--all-targets` build still has more to say.
#[cfg(unix)]
mod config;
#[cfg(unix)]
mod context;
#[cfg(unix)]
mod error;
#[cfg(unix)]
pub(crate) mod forker;
#[cfg(unix)]
mod identity;
#[cfg(unix)]
mod signals;
#[cfg(unix)]
pub(crate) mod sys;

#[cfg(unix)]
mod file_identity;
#[cfg(unix)]
mod notify;
#[cfg(unix)]
mod sequence;
#[cfg(unix)]
mod steps;
#[cfg(unix)]
mod thread_count;

#[cfg(test)]
mod test_support;

#[cfg(test)]
mod capability_probes;

#[cfg(test)]
mod kernel_facts;

#[cfg(test)]
mod undo_walk;

/// Compile-checks every `rust` code block in the README as a doctest, so a
/// stale snippet fails `cargo test` instead of misleading readers. Blocks
/// that daemonize are marked `no_run`; fragments that cannot stand alone are
/// marked `ignore`. Does not affect the docs.rs front page.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
mod readme_doctests {}

#[cfg(unix)]
pub use config::DaemonConfig;
#[cfg(unix)]
pub use context::DaemonContext;
#[cfg(unix)]
pub use error::{ChangedState, DaemonizeError, ErrorKind, RestoreFailure, WithExitCode};

#[cfg(unix)]
use forker::RealForker;

/// Daemonize the current process without verifying the thread count.
///
/// Prefer the safe [`daemonize`], which verifies the single-threaded
/// requirement for you on the mainstream Unixes. Reach for this `unsafe`
/// variant only on targets where [`daemonize`] is unavailable, or when you
/// must manage the single-threaded contract yourself.
///
/// # Safety
///
/// No other threads may be running when this function is called.
/// Forking a multithreaded process leaves mutexes held by other
/// threads permanently locked in the child, causing deadlocks or
/// undefined behavior. Call before spawning threads, async runtimes,
/// or libraries with background threads. See [Threads and async
/// runtimes](crate#threads-and-async-runtimes) for the full lifecycle.
/// If `close_fds(true)` is configured, descriptors closed by the sweep must
/// have no live Rust owner or borrower. The daemon must never use them after
/// the sweep. This includes `init` captures, destructors, and the caller on
/// foreground failure.
///
/// # Errors
///
/// Returns `DaemonizeError` on validation failure or any syscall error
/// during the daemonization sequence. Pre-fork errors are returned
/// directly; post-fork errors are reported via the notification channel.
/// In foreground mode every error is returned directly — the library
/// never exits the caller's process — after the sequence puts back what it
/// changed; see [`rollback_failures`](DaemonizeError::rollback_failures).
/// Either mode removes the pidfile a failed start wrote, and the lockfile
/// and any still-empty log it created. A system call that fails with no
/// more specific variant, such as creating the notification channel with
/// no descriptor free, returns `SystemError`.
#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "the unchecked entry point forwards caller obligations to the unsafe sequence"
)]
pub unsafe fn daemonize_unchecked(config: &DaemonConfig) -> Result<DaemonContext, DaemonizeError> {
    config.validate()?;
    // SAFETY: the caller provides single-threadedness and descriptor ownership.
    unsafe { sequence::daemonize_inner(config, &mut RealForker) }
}

/// [`daemonize_unchecked`], running privileged `init` inside the sequence.
///
/// `init` runs in the daemon process after the lock and any requested
/// descriptor sweep, while the process still has the privileges it
/// started with. Its value comes back beside the [`DaemonContext`]. See
/// [`daemonize_with`], the checked form.
///
/// # Safety
///
/// As [`daemonize_unchecked`], and `init` must not leave a thread running.
///
/// # Errors
///
/// As [`daemonize_unchecked`]. An error from `init` is the sequence's error:
/// returned in foreground mode, sent to the launcher with its exit code in
/// daemon mode. Either way the start is rolled back as for any failed step,
/// the pidfile it wrote removed included.
#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "the unchecked entry point forwards caller obligations to the unsafe sequence"
)]
pub unsafe fn daemonize_with_unchecked<T>(
    config: &DaemonConfig,
    init: impl FnOnce() -> Result<T, DaemonizeError>,
) -> Result<(DaemonContext, T), DaemonizeError> {
    config.validate()?;
    // SAFETY: the caller provides single-threadedness and descriptor ownership.
    unsafe { sequence::daemonize_inner_with(config, &mut RealForker, init) }
}

/// Daemonize the current process, verifying it is single-threaded first.
///
/// Counts the threads in the current process and panics unless exactly one is
/// running, then calls [`daemonize_unchecked`]. This upholds the
/// single-threaded contract for you, so no `unsafe` block is needed, and is the
/// recommended entry point.
/// Inherited descriptors numbered 3 and above stay open.
///
/// # Platform support
///
/// Available wherever the kernel's own thread count can be read — the crate
/// front page lists those platforms and where each reads its count from. On any
/// other target this is a `#[deprecated]` stub that never daemonizes — calling
/// it warns with guidance (and is a hard compile error under `-D warnings` /
/// `#![deny(deprecated)]`), and panics if invoked anyway; call
/// [`daemonize_unchecked`] yourself there inside an `unsafe` block.
///
/// # Errors
///
/// As [`daemonize_unchecked`]: `DaemonizeError` on validation failure or any
/// syscall error during the daemonization sequence. A request for
/// `close_fds(true)` returns a validation error before changing process state.
///
/// # Panics
///
/// Panics if the thread count is anything other than exactly 1, or if the
/// thread count cannot be determined.
#[cfg(unix)]
#[cfg(blivet_thread_count)]
pub fn daemonize(config: &DaemonConfig) -> Result<DaemonContext, DaemonizeError> {
    reject_fd_sweep(config, "daemonize_unchecked")?;
    thread_count::assert_single_threaded("daemonize");
    #[expect(
        unsafe_code,
        reason = "the checked entry point calls the unsafe sequence after its runtime checks"
    )]
    // SAFETY: verified single-threaded with the sweep disabled. There is no
    // init to start a thread before the identity switch.
    unsafe {
        daemonize_unchecked(config)
    }
}

/// Daemonize, running privileged `init` in the daemon before it returns.
///
/// Use it for work that needs the privileges the process started with, or
/// that must happen only once per running daemon: binding a port below 1024,
/// opening root-only files, setting rlimits. `init` runs in the daemon process after
/// the pidfile lock is taken, so a second instance fails with
/// [`LockConflict`](ErrorKind::LockConflict) before its `init` runs. It
/// can return open descriptors, and inherited descriptors numbered 3 and
/// above stay open.
/// It must not close descriptors it did not open: the sequence holds some to
/// finish the start, or to undo it if the start fails.
/// Whatever it returns comes back beside the [`DaemonContext`].
///
/// A `chroot` in `init` is not supported (ADR 0005). The chown and the
/// supplementary groups still come out right, but the `chdir` into the jail
/// is yours, and pidfile cleanup removes by path, which then names a file
/// inside the jail.
///
/// ```no_run
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use blivet::{daemonize_with, DaemonConfig, WithExitCode};
///
/// let mut config = DaemonConfig::new();
/// config.pidfile("/var/run/myapp.pid");
///
/// // An init error reaches the launcher with its exit code: 71 here.
/// let (mut ctx, listener) = daemonize_with(&config, || {
///     std::net::TcpListener::bind("0.0.0.0:80").with_exit_code(71)
/// })?;
/// ctx.notify_parent()?;
/// # drop(listener);
/// # Ok(())
/// # }
/// ```
///
/// # Platform support
///
/// As [`daemonize`].
///
/// # Errors
///
/// As [`daemonize_with_unchecked`], and
/// [`InitLeftThreads`](ErrorKind::InitLeftThreads) (exit 70) when a user
/// switch is configured and `init` returns with threads still running.
/// A request for `close_fds(true)` returns a validation error before `init`
/// runs or any process state changes.
///
/// # Panics
///
/// As [`daemonize`], for threads running when it is called.
#[cfg(unix)]
#[cfg(blivet_thread_count)]
pub fn daemonize_with<T>(
    config: &DaemonConfig,
    init: impl FnOnce() -> Result<T, DaemonizeError>,
) -> Result<(DaemonContext, T), DaemonizeError> {
    reject_fd_sweep(config, "daemonize_with_unchecked")?;
    thread_count::assert_single_threaded("daemonize_with");
    #[expect(
        unsafe_code,
        reason = "the checked entry point calls the unsafe sequence after its runtime checks"
    )]
    // SAFETY: verified single-threaded with the sweep disabled. `checked_init`
    // checks again before an identity switch to a user calls `setenv`.
    unsafe {
        daemonize_with_unchecked(config, thread_count::checked_init(config, init))
    }
}

#[cfg(all(unix, blivet_thread_count))]
fn reject_fd_sweep(config: &DaemonConfig, unchecked: &str) -> Result<(), ErrorKind> {
    if config.close_fds {
        return Err(ErrorKind::ValidationError(format!(
            "close_fds(true) requires unsafe {unchecked}; use close_fds(false) to preserve inherited descriptors"
        )));
    }
    Ok(())
}

/// Stub for targets where the thread count cannot be queried. See the
/// [`daemonize`] stub.
///
/// # Panics
///
/// Always panics: the operation is unsupported on this target.
#[cfg(unix)]
#[cfg(not(blivet_thread_count))]
#[cfg_attr(test, mutants::skip)]
#[deprecated(
    note = "daemonize_with cannot verify the thread count on this target. \
            Call `unsafe { daemonize_with_unchecked(&config, init) }` and ensure the \
            process is single-threaded yourself."
)]
pub fn daemonize_with<T>(
    _config: &DaemonConfig,
    _init: impl FnOnce() -> Result<T, DaemonizeError>,
) -> Result<(DaemonContext, T), DaemonizeError> {
    panic!(
        "daemonize_with is unsupported on this target (cannot query the thread \
         count); call `unsafe {{ daemonize_with_unchecked(&config, init) }}` and \
         ensure the process is single-threaded yourself"
    )
}

/// Stub for targets where the thread count cannot be queried, so there is no
/// safe wrapper to offer.
///
/// Rather than omit the symbol entirely (which yields a bare "cannot find
/// function `daemonize`" error that hides *why*), this stub is provided
/// and marked `#[deprecated]`: using it warns with guidance by default, and is
/// a hard compile error under `-D warnings` / `#![deny(deprecated)]`.
///
/// It never performs an unchecked daemonization. Call
/// `unsafe { `[`daemonize_unchecked`]`(&config) }` directly on this platform,
/// ensuring the process is single-threaded first.
///
/// # Panics
///
/// Always panics: the operation is unsupported on this target.
#[cfg(unix)]
#[cfg(not(blivet_thread_count))]
#[cfg_attr(test, mutants::skip)]
#[deprecated(note = "daemonize cannot verify the thread count on this target. \
            Call `unsafe { daemonize_unchecked(&config) }` and ensure the process \
            is single-threaded yourself.")]
pub fn daemonize(_config: &DaemonConfig) -> Result<DaemonContext, DaemonizeError> {
    panic!(
        "daemonize is unsupported on this target (cannot query the thread \
         count); call `unsafe {{ daemonize_unchecked(&config) }}` and ensure the \
         process is single-threaded yourself"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // Covers: R46, R47, R48
    #[test]
    fn send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<DaemonConfig>();
        assert_send_sync::<DaemonContext>();
        assert_send_sync::<DaemonizeError>();
    }
}
