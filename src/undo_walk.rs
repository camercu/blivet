//! The undo walk: fails a start after each undo token in turn, just before
//! `init`, and once more just before the identity switch, and checks after
//! each failure that the process is as it was before the start (R164). A
//! daemon's process exits on failure, so its walk checks only the files.
//!
//! The walk holds no list of steps. A step that changes the snapshot's state
//! without returning a token leaves that change behind at every failure after
//! it, and the comparison fails.

use crate::forker::null_forker::NullForker;
use crate::steps::failpoints;
use crate::test_support::{ProcessSnapshot, dir_files, isolated, open_fds_above_stdio};
use crate::{DaemonConfig, ErrorKind};

extern "C" fn caller_handler(_: libc::c_int) {}

/// Gives the caller state each step would visibly change: a handler, a blocked
/// signal, a umask the config does not ask for.
#[expect(
    unsafe_code,
    reason = "the rollback test installs signal dispositions through raw Unix APIs"
)]
fn caller_state() {
    use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction};
    let handler = SigAction::new(
        SigHandler::Handler(caller_handler),
        SaFlags::SA_RESTART,
        SigSet::empty(),
    );
    // SAFETY: the handler does nothing, so it is async-signal-safe.
    unsafe { sigaction(Signal::SIGUSR1, &handler) }.unwrap();
    let mut blocked = SigSet::empty();
    blocked.add(Signal::SIGUSR2);
    blocked.thread_block().unwrap();
    nix::sys::stat::umask(nix::sys::stat::Mode::from_bits_truncate(
        crate::test_support::CALLER_UMASK,
    ));
    #[cfg(any(target_os = "linux", target_os = "android"))]
    realtime_caller_state();
}

/// The same for the real-time signals above 31, which a snapshot that read
/// only the classic ones would miss.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[expect(
    unsafe_code,
    reason = "the rollback test installs signal dispositions through raw Unix APIs"
)]
fn realtime_caller_state() {
    let handled = libc::SIGRTMIN();
    let blocked = libc::SIGRTMIN() + 1;
    let handler = caller_handler as extern "C" fn(libc::c_int);
    // SAFETY: all-zero bytes are a valid `sigaction` and `sigset_t`.
    let (mut sa, mut set): (libc::sigaction, libc::sigset_t) = unsafe { std::mem::zeroed() };
    sa.sa_sigaction = handler as libc::sighandler_t;
    // SAFETY: `sa.sa_mask` is a valid set to empty.
    unsafe { libc::sigemptyset(&mut sa.sa_mask) };
    // SAFETY: the handler does nothing, so it is async-signal-safe.
    let ret = unsafe { libc::sigaction(handled, &sa, std::ptr::null_mut()) };
    assert_eq!(ret, 0, "sigaction");
    // SAFETY: `set` is a valid set to fill.
    unsafe { libc::sigemptyset(&mut set) };
    // SAFETY: `set` is initialised and `blocked` is a real-time signal.
    unsafe { libc::sigaddset(&mut set, blocked) };
    // SAFETY: `set` is initialised; a null old set reads nothing back.
    let ret = unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) };
    assert_eq!(ret, 0, "pthread_sigmask");
    let (dispositions, mask) = crate::test_support::signal_state();
    assert!(
        mask.contains(&blocked)
            && dispositions
                .iter()
                .any(|d| d.0 == handled && d.1 == handler as usize),
        "the snapshot misses the real-time signals"
    );
}

/// Walks `config`'s foreground start; `dir` holds the files it writes.
fn walk(config: &DaemonConfig, dir: &std::path::Path) {
    failpoints::BEFORE_SWITCH_FAILS.set();
    let before = ProcessSnapshot::take(dir);
    let fds_before = open_fds_above_stdio();
    for n in 1.. {
        failpoints::fail_at_checkpoint(n);
        let mut init_ran = false;
        #[expect(
            unsafe_code,
            reason = "the rollback test calls the unsafe sequence with a nonforking test forker"
        )]
        // SAFETY: NullForker does not fork.
        let result = unsafe {
            crate::sequence::daemonize_inner_with(
                config,
                &mut NullForker::new(vec![], Ok(())),
                || {
                    init_ran = true;
                    Ok(())
                },
            )
        };
        let Err(e) = result else {
            panic!("the start succeeded with failpoints set")
        };
        let last = match e.kind() {
            ErrorKind::SystemError(m) if m == failpoints::CHECKPOINT_FAILURE => false,
            ErrorKind::SystemError(m) if m == failpoints::SWITCH_FAILURE => true,
            other => panic!("failure {n} is not a failpoint's: {other:?}"),
        };
        let after = ProcessSnapshot::take(dir);
        // From init on, the env stays as step 11 set it (R164).
        let (expected, after) = if init_ran {
            (before.clone().without_env(), after.without_env())
        } else {
            (before.clone(), after)
        };
        assert_eq!(after, expected, "state differs after failure {n}");
        // ...and the rollback says so.
        let left: Vec<_> = e.rollback_failures().iter().map(|f| f.state()).collect();
        let expected_left: &[crate::ChangedState] = if init_ran {
            &[crate::ChangedState::Environment]
        } else {
            &[]
        };
        assert_eq!(
            left,
            expected_left,
            "failure {n} left changes: {:?}",
            e.rollback_failures()
        );
        // The sweep may close what the caller had open, but a token must not
        // leave a descriptor of its own behind, on a number the sweep freed
        // or any other: each is compared with the file it is open on.
        let leaked: Vec<_> = open_fds_above_stdio()
            .into_iter()
            .filter(|fd| !fds_before.contains(fd))
            .collect();
        assert!(leaked.is_empty(), "failure {n} leaked fds {leaked:?}");
        if last {
            assert!(n > 1, "the walk failed no token");
            return;
        }
    }
}

/// Walks `config`'s daemon start, comparing what it leaves in `dir`: every
/// file token must be recorded in both modes, or a daemon's failure leaves
/// the file behind while every foreground test passes.
fn walk_daemon(config: &DaemonConfig, dir: &std::path::Path) {
    use crate::notify::{self, Outcome};
    failpoints::BEFORE_SWITCH_FAILS.set();
    let before = dir_files(dir);
    for n in 1.. {
        failpoints::fail_at_checkpoint(n);
        let mut forker = NullForker::both_child_with_reader();
        let exited = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            #[expect(
                unsafe_code,
                reason = "the rollback test calls the unsafe sequence with a nonforking test forker"
            )]
            // SAFETY: NullForker does not fork.
            unsafe {
                crate::sequence::daemonize_inner_with(config, &mut forker, || Ok(()))
            }
        }));
        assert!(exited.is_err(), "the start succeeded with failpoints set");
        let rd = forker
            .take_pipe_reader()
            .expect("NullForker stores a reader");
        let Outcome::Failure { message, .. } = notify::decode(&crate::test_support::read_pipe(rd))
        else {
            panic!("failure {n} reached the launcher as a success")
        };
        let last = if message.contains(failpoints::SWITCH_FAILURE) {
            true
        } else if message.contains(failpoints::CHECKPOINT_FAILURE) {
            false
        } else {
            panic!("failure {n} is not a failpoint's: {message}")
        };
        let err_log = config.stderr.as_ref().unwrap();
        if err_log.exists() {
            assert!(
                std::fs::read_to_string(err_log)
                    .unwrap()
                    .contains(message.lines().next().unwrap()),
                "stderr log did not preserve failure {n}"
            );
            std::fs::remove_file(err_log).unwrap();
        } else {
            assert!(!last, "stderr was redirected before the final failure");
        }
        assert_eq!(dir_files(dir), before, "files differ after failure {n}");
        assert!(
            !message.contains("rollback left"),
            "failure {n} left changes: {message}"
        );
        if last {
            assert!(n > 1, "the walk failed no token");
            return;
        }
    }
}

/// The config every step with a token acts on: umask, cwd, the stdio slots,
/// signals, env, and with `user` the groups. The fd sweep runs too, so a
/// token whose descriptor it does not spare loses what it saved.
fn full_config(dir: &std::path::Path) -> DaemonConfig {
    let mut config = DaemonConfig::new();
    config
        .foreground(true)
        .close_fds(true)
        .umask(0o077)
        .chdir(dir)
        .pidfile(dir.join("app.pid"))
        .lockfile(dir.join("app.lock"))
        .stdout(dir.join("out.log"))
        .stderr(dir.join("err.log"))
        .env("BLIVET_WALK_SET", "daemon")
        .env("PATH", "/daemon/bin");
    config
}

// Covers: R164
#[test]
fn a_foreground_start_failing_anywhere_leaves_the_process_as_it_was() {
    if !isolated() {
        return;
    }
    caller_state();
    let dir = tempfile::tempdir().unwrap();
    let config = full_config(dir.path());
    walk(&config, dir.path());
}

// Covers: R164
#[test]
fn a_daemon_start_failing_anywhere_leaves_no_file_changed() {
    if !isolated() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut config = full_config(dir.path());
    config.foreground(false).close_fds(false);
    walk_daemon(&config, dir.path());
}

// Covers: R164
#[test]
#[ignore = "needs root: the privileged tier runs it"]
fn root_daemon_failing_anywhere_before_the_switch_gives_each_owner_back() {
    if !isolated() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // Found, not created, so it stays: step 16 chowns it, and a failure
    // after must give it back its owner.
    std::fs::write(dir.path().join("app.lock"), "").unwrap();
    let mut config = full_config(dir.path());
    config.foreground(false).close_fds(false).user("nobody");
    walk_daemon(&config, dir.path());
}

// Covers: R164
#[test]
#[ignore = "needs root: the privileged tier runs it"]
fn root_failing_anywhere_before_the_switch_leaves_the_process_as_it_was() {
    if !isolated() {
        return;
    }
    caller_state();
    crate::sys::raw_setgroups(&[0, 4242, 4343]).unwrap();
    let dir = tempfile::tempdir().unwrap();
    // Found, not created, so it stays: step 16 chowns it, and a failure
    // after must give it back its owner.
    std::fs::write(dir.path().join("app.lock"), "").unwrap();
    let mut config = full_config(dir.path());
    config.user("nobody");
    walk(&config, dir.path());
}
