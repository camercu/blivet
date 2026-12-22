//! Shared helpers for tests with process-wide side effects.
//!
//! A test that changes process-wide state — stdio or other descriptors, the
//! umask, cwd, environment, signal handling, credentials — would do so under
//! every test running in parallel in the shared harness. Such a test opens with
//! `if !isolated() { return; }`: [`isolated`] re-invokes the test binary for
//! just that one test and returns `true` only in that child. A test that
//! judges how the child ended opens with [`isolated_output`] instead. The
//! production functions that change that state call [`assert_isolated`] under
//! test, so a test that forgets the guard fails instead of racing its
//! neighbours.

use std::ffi::OsStr;
use std::process::{Command, Output};

use crate::file_identity::raw_file_id as slot_file_id;

/// Environment variable set in the child [`isolated`] starts, to the pid of
/// the process that started it (see [`marked_by`]).
const SUBPROCESS_ENV: &str = "__BLIVET_SUBPROCESS_TEST";

/// The value [`isolated_output_with`] hands its child.
const ARG_ENV: &str = "__BLIVET_ISOLATED_ARG";

/// Whether a process whose parent is `parent` and whose [`SUBPROCESS_ENV`]
/// value is `marker` is a child [`isolated`] started.
///
/// Only a marker its own parent set counts. A value leaked into a whole-suite
/// run names some other process, so it can neither run an isolated body in
/// the shared harness nor disarm [`assert_isolated`] there. The child runs
/// the one test its parent named with `--exact`, so the whole process, every
/// thread of it, belongs to that test.
fn marked_by(parent: u32, marker: Option<&OsStr>) -> bool {
    marker == Some(OsStr::new(&parent.to_string()))
}

/// Runs the calling test again in its own process. Returns `true` in that
/// child, where the test body runs, and `false` in the parent once the child
/// passed. Open each isolated test with `if !isolated() { return; }`.
pub(crate) fn isolated() -> bool {
    let Some(output) = isolated_output() else {
        return true;
    };
    assert!(output.status.success(), "{}", subprocess_report(&output));
    false
}

/// Runs the calling test again in its own process, for a test that judges how
/// the child ended: its exit code, a signal, or what it printed. Returns
/// `None` in that child, where the test body runs, and the child's [`Output`]
/// in the parent. Open the test with
/// `let Some(output) = isolated_output() else { /* body */ };`.
pub(crate) fn isolated_output() -> Option<Output> {
    if in_isolated_child() {
        return None;
    }
    Some(rerun(&current_test_name(), None))
}

/// [`isolated_output`] for a test whose parent makes a fixture, such as a
/// path it checks afterwards. `setup` runs in the parent alone and returns the
/// fixture and a value for the child. `child` runs in the child alone, with
/// that value, and the child then exits 0. The parent gets back its fixture,
/// the value, and how the child ended.
pub(crate) fn isolated_output_with<F, A: AsRef<OsStr>>(
    setup: impl FnOnce() -> (F, A),
    child: impl FnOnce(std::ffi::OsString),
) -> (F, A, Output) {
    if in_isolated_child() {
        child(std::env::var_os(ARG_ENV).expect("the parent hands every child its value"));
        std::process::exit(0);
    }
    let (fixture, arg) = setup();
    let output = rerun(&current_test_name(), Some(arg.as_ref()));
    (fixture, arg, output)
}

/// Whether this runs in a child [`isolated_output`] started.
fn in_isolated_child() -> bool {
    marked_by(
        std::os::unix::process::parent_id(),
        std::env::var_os(SUBPROCESS_ENV).as_deref(),
    )
}

/// The calling test's full name, from the libtest thread that runs it.
///
/// libtest names each test's thread after the test, so no test spells its own
/// name. A thread with no name means the caller is not a test, and this
/// panics. So does `main`: libtest falls back to the main thread when it
/// cannot spawn one, and that name names no test.
fn current_test_name() -> String {
    let thread = std::thread::current();
    let name = thread.name().filter(|name| *name != "main").expect(
        "isolated() runs only on a libtest thread named after its test; \
         this thread is unnamed or `main`",
    );
    name.to_owned()
}

/// Re-invokes this test binary to run test `test_name` alone in its own
/// process, marked as its child, and returns how the child ended.
///
/// The child's output is captured, not inherited. A child writing straight to
/// the parent's stdout interleaves with it, and with the other children running
/// alongside, which can split a line so that whatever reads the run's summary
/// lines no longer matches one; the child also prints a summary line of its
/// own, which `scripts/assert-tests-ran.sh` then counts. A caller reports the
/// captured streams only when the child failed, which keeps the diagnosis
/// without the corruption — see [`subprocess_report`].
///
/// `--include-ignored` is required: without it a test marked `#[ignore]` is
/// skipped, the child exits 0, and the caller passes *vacuously* without ever
/// running the body.
///
/// The child is judged on having run the test, not only on how it exited:
/// libtest exits 0 when its filter matches nothing or skips an ignored test,
/// so the caller would otherwise turn into a silent no-op that still reports
/// ok. `scripts/assert-tests-ran.sh` catches the same vacuity one level up,
/// inside the test binary. A caller that expects the child to fail, or to die
/// on a signal, still gets its own verdict from the returned [`Output`]; this
/// only rules out the child having run nothing.
#[cfg_attr(
    any(target_os = "android", target_os = "illumos"),
    expect(
        clippy::missing_const_for_thread_local,
        reason = "RERAN is already const; the TLS lint misfires on these targets"
    )
)]
fn rerun(test_name: &str, arg: Option<&OsStr>) -> Output {
    // libtest runs each test on a thread of its own, so this is per test.
    thread_local! {
        static RERAN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    assert!(
        !RERAN.replace(true),
        "{test_name} reached a second isolation point; its child stops at the \
         first, so the body behind this one would never run"
    );
    let exe = std::env::current_exe().unwrap();
    let mut command = Command::new(exe);
    command
        .arg("--exact")
        .arg(test_name)
        .arg("--include-ignored")
        // The child's prints and panic messages go to the captured streams as
        // they happen, so a report shows them whatever libtest would buffer.
        .arg("--nocapture")
        .env(SUBPROCESS_ENV, std::process::id().to_string());
    if let Some(arg) = arg {
        command.env(ARG_ENV, arg);
    }
    // A pipe, not the `/dev/null` that `output()` would give: a step that
    // puts `/dev/null` on fd 0 must change what the child's fd 0 is.
    let output = command
        .stdin(std::process::Stdio::piped())
        .output()
        .unwrap();
    assert!(
        child_ran(test_name, &String::from_utf8_lossy(&output.stdout)),
        "subprocess test {test_name} matched no test or was skipped as ignored, \
         so its body never ran. {}",
        subprocess_report(&output)
    );
    output
}

/// Whether a child's stdout shows libtest started `test_name`, rather than
/// matching nothing or skipping it as ignored. libtest announces the count
/// before it runs anything, so this holds for a child killed mid-body too.
fn child_ran(test_name: &str, stdout: &str) -> bool {
    stdout.contains("running 1 test\n")
        && !stdout.contains(&format!("test {test_name} ... ignored"))
}

/// Renders the calling test's finished child for a failure message: how it
/// ended, and both of its captured streams.
pub(crate) fn subprocess_report(output: &Output) -> String {
    format!(
        "subprocess test {} ended: {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        current_test_name(),
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    )
}

/// Directory for test paths that reach the filesystem, honouring `TMPDIR`.
///
/// `/tmp` is not universal — Android and Termux ship without it — so no test
/// names that path directly. The bionic tier is where that fails: it runs the
/// library tests on a system with no `/tmp` at all.
/// `std::env::temp_dir()` reads `TMPDIR` and falls back to `/tmp` only where
/// the platform says so, which means a platform without `/tmp` must set
/// `TMPDIR` (the Android CI jobs point it at `/data/local/tmp`).
///
/// Tests whose paths never reach the filesystem do not need this; they name a
/// plainly fictional absolute path such as `/a/x.pid` instead.
pub(crate) fn tmp_dir() -> std::path::PathBuf {
    std::env::temp_dir()
}

/// Fills the descriptor table under a lowered `RLIMIT_NOFILE`, then frees
/// `free` of the descriptors that fill it. Returns the rest; dropping them
/// frees them too.
///
/// The lowered limit stays for the process, so this asserts it runs in its own.
pub(crate) fn fill_fd_table(free: usize) -> Vec<std::os::fd::OwnedFd> {
    assert_isolated("fill_fd_table");
    use nix::sys::resource::{Resource, getrlimit, setrlimit};
    use std::os::fd::AsFd;

    let (_, hard) = getrlimit(Resource::RLIMIT_NOFILE).unwrap();
    setrlimit(Resource::RLIMIT_NOFILE, hard.min(64), hard).unwrap();
    let mut held = Vec::new();
    let full = loop {
        match std::io::stdin().as_fd().try_clone_to_owned() {
            Ok(fd) => held.push(fd),
            Err(e) => break e,
        }
    };
    assert_eq!(
        full.raw_os_error(),
        Some(libc::EMFILE),
        "the fd table did not fill: {full}"
    );
    held.truncate(held.len() - free);
    held
}

/// Each descriptor open above stdio, with the file it is open on, up to a
/// bound no test reaches.
pub(crate) fn open_fds_above_stdio() -> Vec<(std::os::fd::RawFd, crate::file_identity::FileId)> {
    (3..1024)
        .filter_map(|fd| slot_file_id(fd).map(|id| (fd, id)))
        .collect()
}

/// Points every descriptor above stdio open on the file at `path` at
/// `/dev/null` instead, so a token holding one restores from the wrong file.
/// Closing it would trip the owner's I/O-safety check.
#[expect(
    unsafe_code,
    reason = "the test helper calls raw Unix descriptor or signal APIs"
)]
pub(crate) fn swap_out_fds_open_on(path: &std::path::Path) {
    assert_isolated("swap_out_fds_open_on");
    let target = crate::file_identity::FileId::of(&nix::sys::stat::stat(path).unwrap());
    #[expect(
        clippy::disallowed_methods,
        reason = "a test's own file, held across no dup2"
    )]
    let null = std::fs::File::open("/dev/null").unwrap();
    for (fd, _) in open_fds_above_stdio()
        .into_iter()
        .filter(|&(_, id)| id == target)
    {
        #[expect(clippy::disallowed_methods, reason = "swaps the file under a held fd")]
        // SAFETY: `dup2` touches no memory; the owner keeps an open fd.
        let swapped = unsafe { libc::dup2(std::os::fd::AsRawFd::as_raw_fd(&null), fd) };
        assert_eq!(swapped, fd, "could not swap out fd {fd}");
    }
}

/// Runs `f` with the descriptors in `closed` closed, then puts each back.
///
/// For tests of what lands in a freed stdio slot. Closing stdio changes the
/// process, so this asserts it runs in its own.
#[expect(
    unsafe_code,
    reason = "the test helper calls raw Unix descriptor or signal APIs"
)]
pub(crate) fn with_fds_closed<R>(closed: &[i32], f: impl FnOnce() -> R) -> R {
    assert_isolated("with_fds_closed");
    let saved: Vec<std::os::fd::OwnedFd> = closed
        .iter()
        .map(|&fd| {
            // SAFETY: `fd` is a stdio slot this test process holds open.
            let fd = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) };
            fd.try_clone_to_owned().expect("dup")
        })
        .collect();
    for &fd in closed {
        crate::sys::raw_close(fd);
    }
    let result = f();
    for (&fd, copy) in closed.iter().zip(&saved) {
        #[expect(clippy::disallowed_methods, reason = "puts back the slots it closed")]
        // SAFETY: `dup2` onto a closed slot touches no memory, and no handle
        // owns the slot.
        let put_back = unsafe { libc::dup2(std::os::fd::AsRawFd::as_raw_fd(copy), fd) };
        assert_eq!(put_back, fd, "could not put back fd {fd}");
    }
    result
}

/// A pipe for a test to read to EOF: `(read, write)`, close-on-exec like the
/// notification channel, so a subprocess a parallel `cargo test` thread spawns
/// does not inherit the write end and hold the read open. On macOS the flag
/// is set in a second step (no `SOCK_CLOEXEC`), so a spawn in between can
/// still inherit it; the read then waits for that subprocess to exit. A test
/// that needs the read end gone takes [`writer_with_no_reader`] instead.
pub(crate) fn make_pipe() -> (std::os::fd::OwnedFd, std::os::fd::OwnedFd) {
    use crate::forker::{Forker, RealForker};
    RealForker
        .create_notification_pipe()
        .expect("failed to create test pipe")
}

/// The write end of a pipe whose read end is closed, so a write to it fails
/// with `EPIPE`.
///
/// Only an isolated child can promise that. In the shared harness a parallel
/// test may fork a subprocess while the read end is open, and the subprocess
/// holds a reader until its `exec`, or for good when it forked before the
/// read end got close-on-exec (macOS has no `SOCK_CLOEXEC`). The write then
/// succeeds.
pub(crate) fn writer_with_no_reader() -> std::os::fd::OwnedFd {
    assert_isolated("writer_with_no_reader");
    let (rd, wr) = make_pipe();
    drop(rd);
    wr
}

/// Drains a pipe's read end to EOF.
pub(crate) fn read_pipe(rd: std::os::fd::OwnedFd) -> Vec<u8> {
    use std::io::Read;
    let mut buf = Vec::new();
    std::fs::File::from(rd).read_to_end(&mut buf).unwrap();
    buf
}

/// Panics unless this runs in a child of [`isolated_output`].
///
/// For code that changes process-wide state: stdio slots, other descriptors,
/// umask, cwd, environment, signal handling, credentials. The shared test
/// process runs other tests on other threads meanwhile. For fd 0, 1 and 2 the
/// failure was concrete: other threads open descriptors while it runs, and
/// replacing a live stdio slot is not atomic everywhere: NetBSD's `dup2` closes
/// the target, drops the table lock, and closes it again if another thread was
/// handed that number meanwhile. A concurrent `Command` spawn got fd 2 for its
/// status pipe, lost it to the `dup2`, then closed "its" pipe: the harness's
/// stderr. The next saved copy of fd 1 landed on 2, a redirect overwrote it,
/// and the run printed nothing more, not even its summary. A subprocess runs
/// one test, so nothing else opens descriptors under it.
pub(crate) fn assert_isolated(what: &str) {
    assert!(
        in_isolated_child(),
        "{what} changes process-wide state under the shared test process; \
         open the test with `if !isolated() {{ return; }}`"
    );
}

/// Linux's `SA_RESTORER`. On x86_64, glibc and bionic add it to every
/// action they install, so a restored action differs from the original
/// in this bit alone. It names libc's return trampoline, not behaviour.
const SA_RESTORER: i32 = 0x0400_0000;

/// One signal's action: handler, flags less `SA_RESTORER`, and the signals
/// its handler blocks, the signal itself included unless `SA_NODEFER`.
pub(crate) type SignalAction = (i32, usize, i32, Vec<i32>);

/// Every signal's action, and the signals the thread blocks, real-time ones
/// included.
#[expect(
    unsafe_code,
    reason = "the test helper calls raw Unix descriptor or signal APIs"
)]
pub(crate) fn signal_state() -> (Vec<SignalAction>, Vec<i32>) {
    // The members of `set` among 1..=64; `sigismember` rejects the rest.
    let members = |set: &libc::sigset_t| -> Vec<i32> {
        // SAFETY: `set` is an initialised signal set.
        (1..=64)
            .filter(|&sig| unsafe { libc::sigismember(set, sig) } == 1)
            .collect()
    };
    let mut dispositions = Vec::new();
    for sig in 1..=64 {
        if let Ok(now) = crate::signals::disposition(sig) {
            let flags = now.sa_flags & !SA_RESTORER;
            // The mask the handler runs under: NetBSD stores the signal in
            // `sa_mask` when one is installed, other kernels add it at
            // delivery, so a restore cannot put back the bit alone.
            let mut blocks = members(&now.sa_mask);
            if now.sa_flags & libc::SA_NODEFER == 0 && !blocks.contains(&sig) {
                blocks.push(sig);
                blocks.sort_unstable();
            }
            dispositions.push((sig, now.sa_sigaction, flags, blocks));
        }
    }
    let mut mask = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
    // SAFETY: a null new set only reads the thread's mask into `mask`.
    let ret =
        unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), mask.as_mut_ptr()) };
    assert_eq!(ret, 0, "pthread_sigmask");
    // SAFETY: `pthread_sigmask` succeeded, so it filled `mask`.
    let blocked = members(unsafe { mask.assume_init_ref() });
    (dispositions, blocked)
}

/// The umask a test that checks umask restore sets first: not 0o022, the
/// usual default, so a restore to a default instead of the saved value fails.
pub(crate) const CALLER_UMASK: libc::mode_t = 0o027;

/// The umask now. Reading it sets it, for a moment, process-wide.
pub(crate) fn current_umask() -> nix::sys::stat::Mode {
    use nix::sys::stat::{Mode, umask};
    assert_isolated("current_umask");
    let mask = umask(Mode::empty());
    umask(mask);
    mask
}

/// The process state a failed foreground start must leave as it found it
/// (R164), as the undo walk compares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcessSnapshot {
    umask: nix::sys::stat::Mode,
    cwd: std::path::PathBuf,
    /// What fds 0 to 2 point at, by device and inode; `None` when closed.
    stdio: [Option<crate::file_identity::FileId>; 3],
    signals: (Vec<SignalAction>, Vec<i32>),
    /// Sorted; `None` once compared without it.
    env: Option<Vec<(std::ffi::OsString, std::ffi::OsString)>>,
    groups: Vec<libc::gid_t>,
    gid: u32,
    egid: u32,
    /// What the start's directory holds: each entry's name, owner, group
    /// and length, sorted.
    files: Vec<(std::ffi::OsString, u32, u32, u64)>,
}

impl ProcessSnapshot {
    /// Reads the state now. `dir` holds the files the start writes.
    pub(crate) fn take(dir: &std::path::Path) -> Self {
        assert_isolated("ProcessSnapshot::take");
        let mask = current_umask();
        let stdio = [0, 1, 2].map(slot_file_id);
        let mut env: Vec<_> = std::env::vars_os().collect();
        env.sort();
        let mut groups = supplementary_gids();
        groups.sort_unstable();
        Self {
            umask: mask,
            cwd: std::env::current_dir().unwrap(),
            stdio,
            signals: signal_state(),
            env: Some(env),
            groups,
            gid: nix::unistd::getgid().as_raw(),
            egid: nix::unistd::getegid().as_raw(),
            files: dir_files(dir),
        }
    }

    /// This snapshot without the environment, which a failure after `init`
    /// leaves as step 11 set it (R164).
    pub(crate) fn without_env(mut self) -> Self {
        self.env = None;
        self
    }
}

/// Each entry in `dir`, with its owner, group and length, sorted by name.
pub(crate) fn dir_files(dir: &std::path::Path) -> Vec<(std::ffi::OsString, u32, u32, u64)> {
    use std::os::unix::fs::MetadataExt;
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let meta = entry.metadata().unwrap();
            (entry.file_name(), meta.uid(), meta.gid(), meta.len())
        })
        .collect();
    files.sort();
    files
}

/// This process's supplementary group IDs.
pub(crate) fn supplementary_gids() -> Vec<libc::gid_t> {
    crate::sys::raw_getgroups().expect("getgroups failed")
}

/// A gid the current user cannot chown files to: not the effective gid and
/// not a supplementary group. An unprivileged chown to it fails `EPERM`, so a
/// test sees that the chown was attempted, and it fails before any `setgid`
/// changes the test process's groups.
pub(crate) fn foreign_gid() -> u32 {
    let gids = supplementary_gids();
    let egid = nix::unistd::getegid().as_raw();
    (1..).find(|g| !gids.contains(g) && *g != egid).unwrap()
}

/// The conventional unprivileged UID; `seteuid` does not need it in passwd.
pub(crate) const NOBODY: u32 = 65534;

/// Drops the effective UID to `nobody` when the test runs as root.
///
/// The tests that call this assert an unprivileged failure, a chown or a
/// `setgid` refused with `EPERM`. Root would succeed instead, so rather than
/// count a pass the root tier never tested, the body sheds root in its own
/// process. Process-global, so it asserts it runs in one.
pub(crate) fn shed_root() {
    assert_isolated("shed_root");
    if nix::unistd::geteuid().is_root() {
        nix::unistd::seteuid(nix::unistd::Uid::from_raw(NOBODY))
            .expect("root can drop its effective UID");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_child_counts_only_its_own_parents_marker() {
        assert!(marked_by(42, Some("42".as_ref())));
        assert!(!marked_by(43, Some("42".as_ref())));
        assert!(!marked_by(42, Some("steps::process::tests::x".as_ref())));
        assert!(!marked_by(42, None));
    }

    /// A thread named `main` names no test, so rerunning it would match nothing.
    #[test]
    #[should_panic(expected = "this thread is unnamed or `main`")]
    fn isolated_refuses_the_main_thread() {
        let main = std::thread::Builder::new().name("main".to_owned());
        let joined = main.spawn(isolated).unwrap().join();
        std::panic::resume_unwind(joined.unwrap_err());
    }

    /// Run only through [`a_child_runs_an_ignored_test`].
    #[test]
    #[ignore = "a probe for the rerun below, which passes --include-ignored"]
    fn an_ignored_probe() {}

    /// A child runs its test even when the test is `#[ignore]`d: the root
    /// tiers' isolated tests all are.
    #[test]
    fn a_child_runs_an_ignored_test() {
        let output = rerun("test_support::tests::an_ignored_probe", None);
        assert!(output.status.success(), "{}", subprocess_report(&output));
    }

    /// A child that matched no test fails its parent, rather than passing
    /// with a body that never ran.
    #[test]
    #[should_panic(expected = "matched no test or was skipped as ignored")]
    fn a_child_that_ran_no_test_fails_the_parent() {
        rerun("test_support::tests::no_such_test", None);
    }

    #[test]
    fn a_child_skipped_as_ignored_did_not_run() {
        let me = "sequence::tests::x";
        assert!(child_ran(
            me,
            "\nrunning 1 test\ntest sequence::tests::x ... ok\n"
        ));
        assert!(!child_ran(
            me,
            "\nrunning 1 test\ntest sequence::tests::x ... ignored, needs root\n"
        ));
        assert!(!child_ran(me, "\nrunning 0 tests\n"));
    }

    /// The parent fails when its child does: otherwise every isolated test
    /// passes whatever its body asserts. The child exits rather than panics,
    /// so its own libtest verdict plays no part.
    #[expect(
        clippy::disallowed_macros,
        reason = "the child's output is the subject"
    )]
    #[test]
    fn a_failing_isolated_body_fails_the_parent() {
        match std::panic::catch_unwind(isolated) {
            Ok(true) => {
                println!("child stdout line");
                eprintln!("child stderr line");
                std::process::exit(3)
            }
            Ok(false) => panic!("the parent passed a child that failed"),
            Err(panic) => {
                let msg = panic.downcast::<String>().unwrap();
                for want in ["exit status: 3", "child stdout line", "child stderr line"] {
                    assert!(msg.contains(want), "{want:?} missing: {msg}");
                }
            }
        }
    }

    /// A marker leaked into a whole run leaves the guard armed: it names no
    /// pid, or the pid of some process other than this run's parent.
    #[test]
    fn a_leaked_marker_leaves_the_isolation_guard_armed() {
        let unguarded = "steps::stdio::tests::redirect_output_refuses_the_shared_test_process";
        let grandparent = std::os::unix::process::parent_id().to_string();
        for leaked in ["some::test", "0", &grandparent] {
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", unguarded])
                .env(SUBPROCESS_ENV, leaked)
                .output()
                .unwrap();
            assert!(
                child_ran(unguarded, &String::from_utf8_lossy(&output.stdout))
                    && output.status.success(),
                "leaked {leaked:?}: {}",
                subprocess_report(&output)
            );
        }
    }

    /// The child owns the whole process, so the guard holds on any of its
    /// threads, not only the one libtest named after the test.
    #[test]
    fn the_isolation_guard_holds_on_a_helper_thread_of_the_child() {
        if !isolated() {
            return;
        }
        let helper = std::thread::spawn(|| assert_isolated("a helper thread"));
        helper.join().unwrap();
    }

    /// Starting a child leaves the parent, still in the shared process,
    /// guarded.
    #[test]
    fn a_parent_stays_guarded_after_its_child_ran() {
        let Some(_) = isolated_output() else {
            return;
        };
        let guard = std::panic::catch_unwind(|| assert_isolated("the parent"));
        assert!(guard.is_err(), "the guard let the parent through");
    }

    /// The parent gets the child's exit to judge as the test needs.
    #[test]
    fn the_parent_reads_how_its_isolated_child_exited() {
        let Some(output) = isolated_output() else {
            std::process::exit(5);
        };
        assert_eq!(output.status.code(), Some(5));
    }

    /// A child reruns its whole test and stops at the first isolation point,
    /// so a body behind a second one would never run.
    #[test]
    #[should_panic(expected = "reached a second isolation point")]
    fn a_test_reaches_one_isolation_point() {
        let _ = isolated_output();
        let _ = isolated_output();
    }

    /// A step that puts `/dev/null` on fd 0 must show up as a change, so the
    /// child's stdin starts as something else.
    #[test]
    fn the_isolated_child_reads_no_dev_null_on_stdin() {
        use std::os::fd::AsFd;
        use std::os::unix::fs::MetadataExt;
        if !isolated() {
            return;
        }
        let fd0 = std::io::stdin().as_fd().try_clone_to_owned().unwrap();
        let stdin = std::fs::File::from(fd0).metadata().unwrap();
        let null = std::fs::metadata("/dev/null").unwrap();
        assert_ne!((stdin.dev(), stdin.ino()), (null.dev(), null.ino()));
    }

    /// The child reads the parent's value, not the one it computes itself.
    #[test]
    fn the_parent_hands_its_isolated_child_an_argument() {
        let setup = || {
            // A fixture the child also made would outlive it: a child that
            // exits or dies on a signal runs no destructor.
            assert!(!in_isolated_child(), "the parent's setup ran in the child");
            ((), format!("from {}", std::process::id()))
        };
        let ((), _, output) = isolated_output_with(setup, |arg| {
            let parent = std::os::unix::process::parent_id();
            assert_eq!(arg, OsStr::new(&format!("from {parent}")));
        });
        assert!(output.status.success(), "{}", subprocess_report(&output));
    }

    #[expect(clippy::disallowed_methods, reason = "the harness keeps stdio open")]
    #[test]
    fn an_isolated_test_runs_its_body_in_a_child_process() {
        let ran = |pid: u32| tmp_dir().join(format!("blivet-isolated-ran-{pid}"));
        if !in_isolated_child() {
            // A marker left by a crashed run under a reused pid would pass.
            let _ = std::fs::remove_file(ran(std::process::id()));
        }
        if !isolated() {
            let marker = ran(std::process::id());
            let body_ran = marker.exists();
            let _ = std::fs::remove_file(&marker);
            assert!(body_ran, "the isolated body never ran");
            return;
        }
        assert!(in_isolated_child(), "the body ran outside a child");
        let parent = std::os::unix::process::parent_id();
        // create_new refuses a path that already exists, symlinks included.
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(ran(parent))
            .unwrap();
    }

    /// Each guarded entry point refuses the shared test process before it
    /// changes anything. `redirect_output` and `StdioSlot::dup2` have their
    /// own tests in `steps::stdio`.
    ///
    /// The probes run in an isolated child that then drops its marker, so it
    /// counts as shared: an entry point that lost its guard changes this child,
    /// not the harness every other test runs in.
    #[test]
    #[expect(
        unsafe_code,
        reason = "the isolated test changes its subprocess marker through unsafe set_var"
    )]
    #[expect(
        clippy::disallowed_methods,
        reason = "setenv: the child runs this test alone"
    )]
    fn every_guarded_entry_point_refuses_the_shared_test_process() {
        if !isolated() {
            return;
        }
        // SAFETY: this child runs one test, and no other thread reads the env.
        unsafe { std::env::set_var(SUBPROCESS_ENV, "0") };
        use crate::steps::{self, Rollback, failpoints};
        fn identity() -> crate::identity::ResolvedIdentity {
            crate::identity::ResolvedIdentity::resolve(None, None).unwrap()
        }
        let entry_points: [(&str, fn()); 19] = [
            ("fill_fd_table", || drop(fill_fd_table(0))),
            ("with_fds_closed", || with_fds_closed(&[], || ())),
            ("writer_with_no_reader", || drop(writer_with_no_reader())),
            ("shed_root", shed_root),
            ("set_umask", || {
                drop(steps::set_umask(
                    0o022,
                    &mut steps::Ledger::new(Rollback::PutBack),
                ))
            }),
            ("change_dir", || {
                drop(steps::change_dir(
                    std::path::Path::new("."),
                    &mut steps::Ledger::new(Rollback::PutBack),
                ))
            }),
            ("set_env_vars", || {
                drop(steps::set_env_vars(
                    &[],
                    &mut steps::Ledger::new(Rollback::PutBack),
                ))
            }),
            ("close_inherited_fds", || {
                // SAFETY: this child owns no descriptors outside stdio.
                drop(unsafe { steps::close_inherited_fds(&[]) })
            }),
            ("redirect_to_devnull", || {
                drop(steps::redirect_to_devnull(
                    false,
                    &mut steps::Ledger::new(Rollback::PutBack),
                ));
            }),
            ("reset_signal_dispositions", || {
                drop(crate::signals::reset_signal_dispositions(
                    &mut steps::Ledger::new(Rollback::PutBack),
                ));
            }),
            ("restore_default_sigpipe", || {
                let _ = crate::signals::restore_default_sigpipe();
            }),
            ("install_pidfile_cleanup_signals", || {
                drop(crate::signals::install_pidfile_cleanup_signals(
                    c"/nonexistent",
                    crate::file_identity::FileId { dev: 0, ino: 0 },
                    &[],
                ));
            }),
            ("joining the user's groups", || {
                drop(identity().join_groups(&mut steps::Ledger::new(Rollback::PutBack)));
            }),
            ("the identity switch", || {
                // SAFETY: the guard panics before the switch touches anything.
                drop(unsafe { identity().switch_to() });
            }),
            ("a failpoint", || failpoints::SETUID_FAILS.set()),
            ("the undo walk", || failpoints::fail_at_checkpoint(0)),
            ("the injected fd limit", || failpoints::set_max_fd(0)),
            ("current_umask", || {
                let _ = current_umask();
            }),
            ("ProcessSnapshot::take", || {
                let _ = ProcessSnapshot::take(std::path::Path::new("/nonexistent"));
            }),
        ];
        for (what, call) in entry_points {
            let panic = std::panic::catch_unwind(call).expect_err(what);
            let message = panic.downcast_ref::<String>().map_or("", String::as_str);
            assert!(
                message.starts_with(&format!(
                    "{what} changes process-wide state under the shared test process"
                )),
                "{what}: {message}"
            );
        }
    }
}
