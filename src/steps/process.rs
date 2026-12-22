//! Steps that set process-wide state: umask (step 4), working directory
//! (step 5), signal mask (step 10), and environment (step 11). Each returns
//! the [`Undo`] that puts its change back.

use std::ffi::OsString;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::path::Path;

use nix::fcntl::OFlag;
use nix::sys::signal::SigSet;
use nix::sys::stat::Mode;

use super::{Ledger, Rollback, Saved, Undo};
use crate::error::{ChangedState, ErrorKind, RestoreFailure};

/// Step 4: Set process umask.
///
/// `mode` is an octal permission value (validated `<= 0o7777` by
/// [`DaemonConfig::validate`](crate::DaemonConfig::validate)); the cast to
/// `mode_t` is therefore lossless.
#[cfg_attr(
    any(target_os = "macos", target_os = "freebsd"),
    expect(
        clippy::cast_possible_truncation,
        reason = "the validated umask fits the platform mode_t"
    )
)]
pub(crate) fn set_umask(mode: u32, ledger: &mut Ledger) -> Result<(), ErrorKind> {
    #[cfg(test)]
    crate::test_support::assert_isolated("set_umask");
    let was = nix::sys::stat::umask(Mode::from_bits_truncate(mode as libc::mode_t));
    ledger.record_saving(|| Saved::Umask(Umask(was)))
}

/// The umask step 4 replaced.
pub(crate) struct Umask(Mode);

impl Umask {
    pub(crate) fn restore(self) {
        nix::sys::stat::umask(self.0);
    }
}

/// Step 5: Change working directory.
pub(crate) fn change_dir(path: &Path, ledger: &mut Ledger) -> Result<(), ErrorKind> {
    #[cfg(test)]
    crate::test_support::assert_isolated("change_dir");
    let undo = Undo::saving(ledger.rollback(), || Saved::Cwd(Cwd::save()));
    nix::unistd::chdir(path)
        .map_err(|e| ErrorKind::ChdirFailed(format!("{}: {e}", path.display())))?;
    ledger.record(undo)
}

/// A descriptor of the working directory step 5 left, to `fchdir` back to.
///
/// Opened for search only where the platform can, so a directory the caller
/// may enter but not read is saved too. Best-effort all the same: an undo aid
/// must not fail the start (R164), so when the open fails the restore reports
/// why it could not go back.
pub(crate) struct Cwd(std::io::Result<OwnedFd>);

impl Cwd {
    fn save() -> Self {
        Self(super::open_above_stdio(".", SEARCH_ONLY, Mode::empty()))
    }

    pub(crate) fn restore(self) -> Result<(), RestoreFailure> {
        let failed = |e| RestoreFailure::new(ChangedState::WorkingDirectory, e);
        let cwd = self.0.map_err(failed)?;
        nix::unistd::fchdir(cwd.as_fd()).map_err(|e| failed(e.into()))
    }

    pub(crate) fn held_fd(&self) -> Option<i32> {
        self.0.as_ref().ok().map(AsRawFd::as_raw_fd)
    }
}

/// Flags that open a directory for `fchdir` with search permission alone,
/// where the platform can (`build.rs`); elsewhere a read open.
#[cfg(blivet_search_only_open_path)]
pub(crate) const SEARCH_ONLY: OFlag = OFlag::O_PATH.union(OFlag::O_DIRECTORY);
#[cfg(all(blivet_search_only_open, not(blivet_search_only_open_path)))]
pub(crate) const SEARCH_ONLY: OFlag = OFlag::O_SEARCH.union(OFlag::O_DIRECTORY);
#[cfg(not(blivet_search_only_open))]
pub(crate) const SEARCH_ONLY: OFlag = OFlag::O_RDONLY.union(OFlag::O_DIRECTORY);

/// Step 10: Clear the signal mask.
///
/// Returns [`SystemError`](ErrorKind::SystemError) if `sigprocmask` fails
/// (e.g. blocked by a seccomp filter) so the caller can report it.
pub(crate) fn clear_signal_mask(ledger: &mut Ledger) -> Result<(), ErrorKind> {
    use nix::sys::signal::SigmaskHow;
    #[cfg(test)]
    if crate::steps::failpoints::SIGPROCMASK_FAILS.injected() {
        return Err(ErrorKind::SystemError(
            "sigprocmask: injected failure".into(),
        ));
    }
    let mut was = SigSet::empty();
    nix::sys::signal::sigprocmask(
        SigmaskHow::SIG_SETMASK,
        Some(&SigSet::empty()),
        Some(&mut was),
    )
    .map_err(|e| ErrorKind::SystemError(format!("sigprocmask: {e}")))?;
    ledger.record_saving(|| Saved::SignalMask(SignalMask(was)))
}

/// The signal mask step 10 replaced.
pub(crate) struct SignalMask(SigSet);

impl SignalMask {
    pub(crate) fn restore(self) -> Result<(), RestoreFailure> {
        self.0
            .thread_set_mask()
            .map_err(|e| RestoreFailure::new(ChangedState::SignalMask, e))
    }
}

/// Step 11: Set environment variables in insertion order.
///
/// Uses `std::env::set_var`, which is not thread-safe. Sound here because this
/// runs only inside the daemonization sequence: post-fork the child is
/// single-threaded by `fork` semantics, and in foreground mode the entry point
/// ([`daemonize`](crate::daemonize) /
/// [`daemonize_unchecked`](crate::daemonize_unchecked)) requires
/// single-threadedness. No other thread can touch `environ`.
///
/// Infallible for a validated config: `set_var` panics only on an empty key,
/// `=` or NUL in the key, or NUL in the value — all rejected by
/// [`DaemonConfig::validate`](crate::DaemonConfig::validate) (R36, R138).
///
/// The token restores only before `init`: it calls `setenv` too.
#[expect(
    unsafe_code,
    reason = "process-wide mutations require the documented single-threaded boundary"
)]
#[expect(
    clippy::disallowed_methods,
    reason = "setenv thread safety: single thread, per the contract"
)]
pub(crate) fn set_env_vars(env: &[(String, String)], ledger: &mut Ledger) -> Result<(), ErrorKind> {
    #[cfg(test)]
    crate::test_support::assert_isolated("set_env_vars");
    // Nothing set, nothing to put back or to report left.
    if env.is_empty() {
        return ledger.checkpoint();
    }
    let rollback = ledger.rollback();
    let mut was = Vec::new();
    for (key, value) in env {
        if let Rollback::PutBack = rollback {
            was.push((key.clone(), std::env::var_os(key)));
        }
        // SAFETY: single-threaded per this fn's contract (post-fork child or
        // foreground entry gate), so the `setenv` cannot race.
        unsafe { std::env::set_var(key, value) };
    }
    ledger.record_saving(|| Saved::EnvVars(EnvVars(was)))
}

/// Each variable step 11 set, with the value it had before, in the order set.
pub(crate) struct EnvVars(Vec<(String, Option<OsString>)>);

impl EnvVars {
    /// Latest first, so a key set twice ends at the value it had before
    /// either. Single-threaded, as `set_env_vars`.
    #[expect(
        unsafe_code,
        reason = "process-wide mutations require the documented single-threaded boundary"
    )]
    #[expect(
        clippy::disallowed_methods,
        reason = "setenv thread safety: before init, single thread"
    )]
    pub(crate) fn restore(self) {
        for (key, value) in self.0.into_iter().rev() {
            match value {
                // SAFETY: the sequence restores this token only before init,
                // on a single thread, so the `setenv` cannot race another
                // thread's `environ` read.
                Some(value) => unsafe { std::env::set_var(&key, value) },
                // SAFETY: as above, for `unsetenv`.
                None => unsafe { std::env::remove_var(&key) },
            }
        }
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn set_umask_applies_and_can_be_read_back() {
        if !crate::test_support::isolated() {
            return;
        }
        // Start from a different umask, so a set_umask that did nothing fails.
        nix::sys::stat::umask(Mode::from_bits_truncate(0o077));
        set_umask(0o022, &mut Ledger::new(Rollback::Skip)).unwrap();
        let readback = nix::sys::stat::umask(Mode::from_bits_truncate(0o077));
        assert_eq!(readback, Mode::from_bits_truncate(0o022));
    }

    #[test]
    fn change_dir_to_tempdir() {
        if !crate::test_support::isolated() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let result = change_dir(tmp.path(), &mut Ledger::new(Rollback::Skip));
        assert!(result.is_ok());
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(cwd, std::fs::canonicalize(tmp.path()).unwrap());
    }

    #[test]
    fn change_dir_nonexistent_fails() {
        if !crate::test_support::isolated() {
            return;
        }
        let result = change_dir(
            Path::new("/nonexistent_daemonize_test_path"),
            &mut Ledger::new(Rollback::Skip),
        );
        assert!(matches!(result, Err(ErrorKind::ChdirFailed(_))));
    }

    // sigprocmask changes only the calling thread's mask, so this runs in the
    // shared test process.
    #[test]
    fn clear_signal_mask_empties() {
        use nix::sys::signal::{SigSet, SigmaskHow, Signal};
        // Block SIGUSR1
        let mut set = SigSet::empty();
        set.add(Signal::SIGUSR1);
        nix::sys::signal::sigprocmask(SigmaskHow::SIG_BLOCK, Some(&set), None).unwrap();

        clear_signal_mask(&mut Ledger::new(Rollback::Skip)).unwrap();

        let mut current = SigSet::empty();
        nix::sys::signal::sigprocmask(SigmaskHow::SIG_SETMASK, None, Some(&mut current)).unwrap();
        assert!(!current.contains(Signal::SIGUSR1));
    }

    #[test]
    fn set_env_vars_applies() {
        if !crate::test_support::isolated() {
            return;
        }
        let vars = vec![
            ("DAEMONIZE_TEST_A".into(), "1".into()),
            ("DAEMONIZE_TEST_B".into(), "2".into()),
        ];
        set_env_vars(&vars, &mut Ledger::new(Rollback::Skip)).unwrap();
        assert_eq!(std::env::var("DAEMONIZE_TEST_A").unwrap(), "1");
        assert_eq!(std::env::var("DAEMONIZE_TEST_B").unwrap(), "2");
    }

    #[test]
    fn set_env_vars_last_write_wins() {
        if !crate::test_support::isolated() {
            return;
        }
        let vars = vec![
            ("DAEMONIZE_TEST_DUP".into(), "first".into()),
            ("DAEMONIZE_TEST_DUP".into(), "second".into()),
        ];
        set_env_vars(&vars, &mut Ledger::new(Rollback::Skip)).unwrap();
        assert_eq!(std::env::var("DAEMONIZE_TEST_DUP").unwrap(), "second");
    }
}
