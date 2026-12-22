#![forbid(unsafe_code)]

#[expect(
    clippy::allow_attributes,
    reason = "each integration crate consumes a different subset of these helpers"
)]
#[allow(
    dead_code,
    reason = "the same helper module is compiled independently by integration crates with different needs"
)]
mod helpers;

use helpers::*;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::process::Command;

fn daemonize_cmd() -> Command {
    Command::new(daemonize_bin())
}

#[test]
fn trailing_arguments_preserve_non_utf8_bytes() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let argument = b"value-\xff";
    let output = daemonize_cmd()
        .args(["--foreground", "--", "sh", "-c", "printf %s \"$1\"", "sh"])
        .arg(OsStr::from_bytes(argument))
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    assert_eq!(output.stdout, argument);
}

#[cfg(target_os = "linux")]
#[test]
fn non_utf8_program_names_work_as_paths_and_path_lookups() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let dir = tempfile::tempdir().unwrap();
    let name = OsStr::from_bytes(b"program-\xff");
    let path = dir.path().join(name);
    std::fs::copy("/bin/sh", &path).unwrap();

    for program in [path.as_os_str(), name] {
        let output = daemonize_cmd()
            .env("PATH", dir.path())
            .args(["--foreground", "--"])
            .arg(program)
            .args(["-c", "printf raw-program-ran"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        assert_eq!(output.stdout, b"raw-program-ran");
    }
}

// Covers: R69
#[test]
fn cli_closes_inherited_descriptors_before_exec() {
    let run = |command: &mut Command| {
        command
            .args(["sh", "-c", "if (: <&9) 2>/dev/null; then exit 17; fi"])
            .status()
            .unwrap()
    };
    let mut control = Command::new("sh");
    control.args(["-c", "exec 9</dev/null && exec \"$@\"", "sh"]);
    assert_eq!(
        run(&mut control).code(),
        Some(17),
        "fd 9 did not survive exec"
    );

    let mut daemon = Command::new("sh");
    daemon
        .args(["-c", "exec 9</dev/null && exec \"$@\"", "sh"])
        .arg(daemonize_bin())
        .args(["--foreground", "--"]);
    let status = run(&mut daemon);

    assert!(
        status.success(),
        "fd 9 reached the launched program: {status}"
    );
}

// Covers: R4, R5, R6, R17, R22, R50
#[test]
fn happy_path_daemon_is_orphaned_and_in_new_session() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");
    let chdir = dir.path().to_str().unwrap();

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "-c",
            chdir,
            "--",
            "sleep",
            DAEMON_LIFETIME,
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "daemonize failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let daemon = wait_for_daemon(&pidfile).expect("pidfile should appear");
    let pid = daemon.pid();

    let info = query_process(pid).expect("daemon process should exist");

    // R6: PPID should be 1 (orphaned / adopted by init/launchd)
    assert_eq!(info.ppid, 1, "daemon should be orphaned (PPID=1)");

    // R5: PID != SID (not session leader due to double-fork)
    assert_ne!(info.pid, info.sid, "daemon should not be session leader");

    // R22: CWD matches configured chdir
    if !info.cwd.is_empty() {
        let expected_cwd = std::fs::canonicalize(chdir).unwrap();
        assert_eq!(
            info.cwd,
            expected_cwd.to_str().unwrap(),
            "CWD should match configured chdir"
        );
    }

    // R17: pidfile contains PID
    let pidfile_content = std::fs::read_to_string(&pidfile).unwrap();
    assert_eq!(pidfile_content.trim(), pid.to_string());
}

// Covers: R23
#[test]
fn default_cwd_is_root() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "--",
            "sleep",
            DAEMON_LIFETIME,
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "daemonize should succeed, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let daemon = wait_for_daemon(&pidfile).expect("pidfile should appear");
    let pid = daemon.pid();
    let info = query_process(pid).expect("daemon process should exist");

    if !info.cwd.is_empty() {
        assert_eq!(info.cwd, "/", "default CWD should be /");
    }
}

// Covers: R9
#[test]
fn stdout_redirect_writes_output() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");
    let stdout_file = dir.path().join("stdout.log");

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "-o",
            stdout_file.to_str().unwrap(),
            "--",
            "sh",
            "-c",
            "echo hello_stdout",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "daemonize failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    wait_for_pidfile(&pidfile).expect("pidfile should appear");

    let content = wait_for_file_content(&stdout_file, "hello_stdout");
    assert!(
        content.contains("hello_stdout"),
        "stdout file should contain output, got: {content}"
    );
}

// Covers: R9
#[test]
fn stderr_redirect_writes_output() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");
    let stderr_file = dir.path().join("stderr.log");

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "-e",
            stderr_file.to_str().unwrap(),
            "--",
            "sh",
            "-c",
            "echo hello_stderr >&2",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "daemonize should succeed, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    wait_for_pidfile(&pidfile).expect("pidfile should appear");

    let content = wait_for_file_content(&stderr_file, "hello_stderr");
    assert!(
        content.contains("hello_stderr"),
        "stderr file should contain output, got: {content}"
    );
}

// Covers: R12, R13
#[test]
fn append_mode_preserves_existing_content() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");
    let stdout_file = dir.path().join("stdout.log");

    // Write initial content
    std::fs::write(&stdout_file, "existing\n").unwrap();

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "-o",
            stdout_file.to_str().unwrap(),
            "-a",
            "--",
            "sh",
            "-c",
            "echo appended",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "daemonize should succeed, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    wait_for_pidfile(&pidfile).expect("pidfile should appear");

    let content = wait_for_file_content(&stdout_file, "appended");
    assert!(
        content.contains("existing"),
        "should preserve existing content"
    );
    assert!(content.contains("appended"), "should append new content");
}

// Covers: R15, R16, R110
#[test]
fn lockfile_exclusion_second_instance_fails() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");
    let lockfile = dir.path().join("test.lock");

    // Start first instance
    let output1 = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "-l",
            lockfile.to_str().unwrap(),
            "--",
            "sleep",
            DAEMON_LIFETIME,
        ])
        .output()
        .unwrap();
    assert!(output1.status.success());

    let _daemon = wait_for_daemon(&pidfile).expect("pidfile should appear");

    // Second instance with same lockfile should fail
    // Expected to fail, so it runs `true`: a wrong start then exits by itself
    // rather than leaving a daemon nothing will stop.
    let output2 = daemonize_cmd()
        .args(["-l", lockfile.to_str().unwrap(), "--", "true"])
        .output()
        .unwrap();

    // R16: exit code 69 (EX_UNAVAILABLE)
    assert_eq!(
        output2.status.code(),
        Some(69),
        "second instance should exit 69, stderr: {}",
        String::from_utf8_lossy(&output2.stderr)
    );
}

// Covers: R30, R38, R85, R113
#[test]
fn validation_error_nonabsolute_pidfile() {
    let output = daemonize_cmd()
        .args(["-p", "relative.pid", "--", "true"])
        .output()
        .unwrap();

    // R30, R51: exit code 64 (EX_USAGE)
    assert_eq!(output.status.code(), Some(64));
}

// Covers: R144, R145
#[test]
fn output_path_that_is_a_directory_is_rejected_before_anything_happens() {
    // The consumer-visible form of the bug this pair of requirements closes:
    // `-o` pointed at a directory used to pass validation, fork, write the
    // pidfile at step 8, then fail with EISDIR at step 12 — leaving a pidfile
    // naming a process that never started.
    let dir = tempfile::tempdir().unwrap();
    let outdir = dir.path().join("outdir");
    std::fs::create_dir(&outdir).unwrap();
    let pidfile = dir.path().join("daemon.pid");

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "-o",
            outdir.to_str().unwrap(),
            "--",
            "true",
        ])
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(64),
        "a directory as stdout is a usage error, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !pidfile.exists(),
        "nothing should have been written: the run never got past validation"
    );
}

// Covers: R51, R113, R116
#[test]
fn program_not_found_exits_66() {
    let output = daemonize_cmd()
        .args(["--", "/nonexistent/program/binary"])
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(66),
        "should exit 66 for missing program, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

// Covers: R130
#[test]
fn bare_name_not_found_exits_66() {
    // A bare name skips pre-fork validation (execvp searches PATH), so the
    // missing program is only discovered at exec time. ENOENT from execvp
    // must still map to ProgramNotFound (66), not the generic ExecFailed
    // (71), so "program doesn't exist" is one exit code in both forms.
    let output = daemonize_cmd()
        .args(["--", "no-such-command-blivet-test-12345"])
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(66),
        "missing bare-name program should exit 66, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("no-such-command-blivet-test-12345"),
        "error should name the program"
    );
}

// Covers: R130
#[test]
fn bare_non_executable_exits_66() {
    // A non-executable program exits 66 via the pre-fork X_OK check in path
    // form; a bare name skips that check and only fails execvp with EACCES.
    // That EACCES maps to ProgramNotFound (66) too, so "not executable" is one
    // exit code in both forms — the same path/bare parity as "not found".
    let dir = tempfile::tempdir().unwrap();
    let prog = dir.path().join("unexecutable-blivet-test");
    std::fs::write(&prog, "#!/bin/sh\n").unwrap(); // not executable

    let output = daemonize_cmd()
        .env("PATH", dir.path())
        .args(["--", "unexecutable-blivet-test"])
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(66),
        "non-executable bare-name program should exit 66, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

// Covers: R52
#[test]
fn verbose_mode_prints_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");

    let output = daemonize_cmd()
        .args([
            "-v",
            "-p",
            pidfile.to_str().unwrap(),
            "--",
            "sleep",
            DAEMON_LIFETIME,
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "daemonize should succeed, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let _daemon = wait_for_daemon(&pidfile).expect("pidfile should appear");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("daemonize:"),
        "verbose mode should print diagnostics, got: {stderr}"
    );
}

// Covers: R53
#[test]
fn no_verbose_no_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "--",
            "sleep",
            DAEMON_LIFETIME,
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "daemonize should succeed, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let _daemon = wait_for_daemon(&pidfile).expect("pidfile should appear");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.is_empty(),
        "without -v should have no stderr, got: {stderr}"
    );
}

// Covers: R24, R25
#[test]
fn env_vars_passed_to_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");
    let env_file = dir.path().join("env.txt");

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "-o",
            env_file.to_str().unwrap(),
            "-E",
            "MY_TEST_VAR=hello_world",
            "--",
            "sh",
            "-c",
            "echo $MY_TEST_VAR",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "daemonize should succeed, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    wait_for_pidfile(&pidfile).expect("pidfile should appear");

    let content = wait_for_file_content(&env_file, "hello_world");
    assert!(
        content.contains("hello_world"),
        "env var should be passed to daemon, got: {content}"
    );
}

// Covers: R14
#[test]
fn same_path_stdout_stderr() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");
    let combined = dir.path().join("combined.log");

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "-o",
            combined.to_str().unwrap(),
            "-e",
            combined.to_str().unwrap(),
            "--",
            "sh",
            "-c",
            "echo stdout_line; echo stderr_line >&2",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "daemonize should succeed, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    wait_for_pidfile(&pidfile).expect("pidfile should appear");

    let content = wait_for_file_content(&combined, "stderr_line");
    assert!(content.contains("stdout_line"), "should have stdout");
    assert!(content.contains("stderr_line"), "should have stderr");
}

// --- Stdout implies stderr ---

#[test]
fn stdout_only_mirrors_to_stderr() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");
    let combined = dir.path().join("combined.log");

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "-o",
            combined.to_str().unwrap(),
            "--",
            "sh",
            "-c",
            "echo stdout_line; echo stderr_line >&2",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "daemonize should succeed, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    wait_for_pidfile(&pidfile).expect("pidfile should appear");

    let content = wait_for_file_content(&combined, "stderr_line");
    assert!(content.contains("stdout_line"), "should have stdout");
    assert!(
        content.contains("stderr_line"),
        "should have stderr (mirrored from --stdout)"
    );
}

#[test]
fn stdout_extension_swaps_to_stderr() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");
    let stdout_file = dir.path().join("app.stdout");
    let stderr_file = dir.path().join("app.stderr");

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "-o",
            stdout_file.to_str().unwrap(),
            "--",
            "sh",
            "-c",
            "echo out_line; echo err_line >&2",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "daemonize failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    wait_for_pidfile(&pidfile).expect("pidfile should appear");

    let out_content = wait_for_file_content(&stdout_file, "out_line");
    assert!(
        out_content.contains("out_line"),
        "stdout file should have stdout"
    );
    assert!(
        !out_content.contains("err_line"),
        "stdout file should not have stderr"
    );

    let err_content = wait_for_file_content(&stderr_file, "err_line");
    assert!(
        err_content.contains("err_line"),
        "stderr file should have stderr"
    );
    assert!(
        !err_content.contains("out_line"),
        "stderr file should not have stdout"
    );
}

#[test]
fn stdout_out_extension_swaps_to_err() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");
    let stdout_file = dir.path().join("app.out");
    let stderr_file = dir.path().join("app.err");

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "-o",
            stdout_file.to_str().unwrap(),
            "--",
            "sh",
            "-c",
            "echo out_line; echo err_line >&2",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "daemonize failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    wait_for_pidfile(&pidfile).expect("pidfile should appear");

    let out_content = wait_for_file_content(&stdout_file, "out_line");
    assert!(
        out_content.contains("out_line"),
        "stdout file should have stdout"
    );
    assert!(
        !out_content.contains("err_line"),
        "stdout file should not have stderr"
    );

    let err_content = wait_for_file_content(&stderr_file, "err_line");
    assert!(
        err_content.contains("err_line"),
        "stderr file should have stderr"
    );
    assert!(
        !err_content.contains("out_line"),
        "stderr file should not have stdout"
    );
}

// --- Relative path resolution (R55) ---

// Covers: R55, R115
#[test]
fn relative_path_with_slash_canonicalized() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");
    let stdout_file = dir.path().join("stdout.log");

    // Create a script in the tempdir
    let script = dir.path().join("test_script.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\necho resolved_ok
",
    )
    .unwrap();
    std::fs::set_permissions(&script, PermissionsExt::from_mode(0o755)).unwrap();

    // Use a relative path with / (e.g. ./test_script.sh from the tempdir)
    let output = daemonize_cmd()
        .current_dir(dir.path())
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "-o",
            stdout_file.to_str().unwrap(),
            "--",
            "./test_script.sh",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "daemonize with relative path should succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    wait_for_pidfile(&pidfile).expect("pidfile should appear");

    let content = wait_for_file_content(&stdout_file, "resolved_ok");
    assert!(
        content.contains("resolved_ok"),
        "script should execute despite chdir, got: {content}"
    );
}

// --- Truncate mode (R11) ---

// Covers: R11
#[test]
fn truncate_mode_overwrites_existing() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");
    let stdout_file = dir.path().join("stdout.log");

    // Write existing content
    std::fs::write(&stdout_file, "old_content_should_be_gone\n").unwrap();

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "-o",
            stdout_file.to_str().unwrap(),
            "--",
            "sh",
            "-c",
            "echo new_content",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "daemonize should succeed, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    wait_for_pidfile(&pidfile).expect("pidfile should appear");

    let content = wait_for_file_content(&stdout_file, "new_content");
    assert!(
        !content.contains("old_content_should_be_gone"),
        "truncate should remove old content"
    );
    assert!(content.contains("new_content"), "should have new content");
}

// --- Parent notification timing (R39, R42) ---

// Covers: R39, R42
#[test]
fn parent_waits_for_exec_before_exiting() {
    // The daemon is held short of exec by pointing its stdout at a FIFO: step
    // 12 opens it for writing, which blocks until something opens it for
    // reading. The pidfile, written at step 8, says when the daemon has got
    // that far. So once the pidfile exists, and before anything reads the
    // FIFO, the daemon has not exec'd, and a parent that waits for the exec
    // must still be running. Nothing here depends on timing: correct code
    // cannot fail it on any machine.
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("stdout.fifo");
    let pidfile = dir.path().join("daemon.pid");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();

    let mut parent = KillOnDrop(
        daemonize_cmd()
            .args(["-p", pidfile.to_str().unwrap()])
            .args(["-o", fifo.to_str().unwrap(), "--", "true"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    let reached = wait_for_pidfile(&pidfile);
    let while_held = parent.0.try_wait().unwrap();

    // Release the daemon: with a reader present its open returns, it execs
    // `true`, and the exec closes the notification channel the launcher waits on.
    // Non-blocking, and held until the parent has gone, so a failing run
    // neither hangs here nor strands the daemon on the FIFO. Every assertion
    // waits until after this, the one on the pidfile included.
    #[expect(
        clippy::disallowed_methods,
        reason = "the test's FIFO reader, not the sequence's"
    )]
    let reader = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&fifo)
        .unwrap();
    let status = wait_for_child(&mut parent.0);
    drop(reader);

    reached.expect("the daemon should reach step 8");
    assert!(
        while_held.is_none(),
        "the parent exited while the daemon was still held before exec: {while_held:?}"
    );
    let status = status.expect("the parent did not exit once the daemon was released");
    assert!(
        status.success(),
        "the parent should exit 0 once exec succeeds: {status}"
    );
}

#[test]
fn pidfile_and_lockfile_fifos_are_refused() {
    use std::os::unix::fs::FileTypeExt;

    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("startup.fifo");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
    let fifo_path = fifo.to_str().unwrap();
    let lock_link = dir.path().join("lock-link");
    std::os::unix::fs::symlink(&fifo, &lock_link).unwrap();

    for flags in [
        &["--pidfile", fifo_path][..],
        &["--pidfile", fifo_path, "--no-lock"],
        &["--lock", fifo_path],
        &["--lock", lock_link.to_str().unwrap()],
    ] {
        let mut child = KillOnDrop(
            daemonize_cmd()
                .arg("--foreground")
                .args(flags)
                .args(["--", "true"])
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let status =
            wait_for_child(&mut child.0).unwrap_or_else(|| panic!("startup blocked on {flags:?}"));
        let mut stderr = String::new();
        std::io::Read::read_to_string(child.0.stderr.as_mut().unwrap(), &mut stderr).unwrap();
        assert_eq!(status.code(), Some(73), "{flags:?}: {stderr}");
        assert!(stderr.contains("regular file"), "{flags:?}: {stderr}");
        assert!(fifo.symlink_metadata().unwrap().file_type().is_fifo());
    }
}

#[test]
fn pidfile_and_lockfile_fifos_are_refused_with_a_reader() {
    use std::os::unix::fs::FileTypeExt;

    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("startup.fifo");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
    #[expect(
        clippy::disallowed_methods,
        reason = "open a reader without waiting for a writer"
    )]
    let _reader = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&fifo)
        .unwrap();

    for flags in [&["--pidfile", "--no-lock"][..], &["--lock"]] {
        let output = daemonize_cmd()
            .args(["--foreground", flags[0], fifo.to_str().unwrap()])
            .args(&flags[1..])
            .args(["--", "true"])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(73), "{flags:?}: {stderr}");
        assert!(stderr.contains("regular file"), "{flags:?}: {stderr}");
        assert!(fifo.symlink_metadata().unwrap().file_type().is_fifo());
    }
}

// --- Exec failure reporting (R43, R44) ---

// Covers: R55
#[test]
fn non_executable_program_is_rejected_before_fork() {
    let dir = tempfile::tempdir().unwrap();

    // Use an absolute path to a file that exists but isn't executable
    let not_executable = dir.path().join("not_exec");
    std::fs::write(&not_executable, "not a binary").unwrap();
    // Don't set execute permission

    let output = daemonize_cmd()
        .args(["--", not_executable.to_str().unwrap()])
        .output()
        .unwrap();

    // Should exit with ProgramNotFound (66) since we check executability pre-fork
    assert_eq!(
        output.status.code(),
        Some(66),
        "non-executable should exit 66, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

// Covers: R43, R44, R108, R109
#[test]
fn reported_error_after_fork_removes_pidfile() {
    // A post-fork failure reaches report_error, which _exits and bypasses Drop.
    // The pidfile (written during daemonize, before the failure) must still be
    // cleaned up — otherwise a daemon that fails to start strands a stale file.
    //
    // Trigger: a script with a missing interpreter passes the pre-fork
    // executability check but fails execvp with ENOENT (no shell fallback),
    // yielding ProgramNotFound (66, R130) via report_error after the pidfile
    // is written.
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("script");
    std::fs::write(&script, "#!/nonexistent/interpreter\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let pidfile = dir.path().join("test.pid");

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "--",
            script.to_str().unwrap(),
        ])
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(66),
        "missing interpreter should exit 66 (exec ENOENT → ProgramNotFound), stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    // R43: the exit status alone is not the report — the message must reach
    // the parent's stderr too, naming what failed.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(script.to_str().unwrap()),
        "the parent's stderr should name the program that failed to exec: {stderr:?}"
    );
    assert!(
        !pidfile.exists(),
        "report_error must remove the pidfile; found it stranded at {}",
        pidfile.display()
    );
}

// Covers: R128
#[test]
fn exec_target_gets_default_sigpipe() {
    use std::os::unix::process::ExitStatusExt;

    // The daemonization sequence preserves the launcher's SIGPIPE disposition
    // (R127) — for this Rust binary that is SIG_IGN, which would survive
    // exec(2). The CLI must restore SIG_DFL before exec so the target program
    // starts with the conventional disposition. A shell that SIGPIPEs itself
    // dies only if the disposition is default; ignored, it exits 0.
    let status = daemonize_cmd()
        .args(["-f", "--", "sh", "-c", "kill -PIPE $$"])
        .status()
        .unwrap();

    assert_eq!(
        status.signal(),
        Some(libc::SIGPIPE),
        "exec'd program should start with default SIGPIPE and die from it"
    );
}

// --- Error exit codes per table row (R51) ---

// Covers: R32, R51
#[test]
fn chdir_nonexistent_exits_64() {
    let output = daemonize_cmd()
        .args(["-c", "/nonexistent_daemonize_dir_12345", "--", "true"])
        .output()
        .unwrap();

    // R32: validation rejects it before the fork, so it is a usage error (64),
    // never the post-fork ChdirFailed (71) it would become if the check moved.
    assert_eq!(
        output.status.code(),
        Some(64),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

// Covers: R35, R51
#[test]
fn user_switch_is_permitted_to_root_alone() {
    assert_switch_status(&["-u", "nobody"]);
}

/// The exit status a user or group switch should produce for whoever runs the
/// suite: R35 permits a switch to root alone. The same test asserts in the
/// unprivileged tiers and in the root one, so neither counts a pass it did not
/// test.
fn expected_switch_status() -> i32 {
    if nix::unistd::geteuid().is_root() {
        0
    } else {
        77
    }
}

fn assert_switch_status(args: &[&str]) {
    let output = daemonize_cmd()
        .args(args)
        .args(["--", "true"])
        .output()
        .expect("run daemonize for the identity switch");
    assert_eq!(
        output.status.code(),
        Some(expected_switch_status()),
        "{args:?} as euid {}: stderr: {}",
        nix::unistd::geteuid(),
        String::from_utf8_lossy(&output.stderr)
    );
}

// Covers: R51
#[test]
fn lockfile_nonwritable_parent_exits_64() {
    let output = daemonize_cmd()
        .args(["-l", "/nonexistent_parent_dir/test.lock", "--", "true"])
        .output()
        .unwrap();

    // Validation rejects it before the fork: a usage error (64), never the
    // post-fork CantCreat (73) it would become if the check moved.
    assert_eq!(
        output.status.code(),
        Some(64),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

// --- No pidfile when not configured (R18) ---

// Covers: R18
#[test]
fn no_pidfile_when_not_configured() {
    let dir = tempfile::tempdir().unwrap();
    let lockfile = dir.path().join("test.lock");
    let stdout_file = dir.path().join("stdout.log");

    let output = daemonize_cmd()
        .args([
            "-l",
            lockfile.to_str().unwrap(),
            "-o",
            stdout_file.to_str().unwrap(),
            "--",
            "sh",
            "-c",
            "echo running",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "daemonize should succeed, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let content = wait_for_file_content(&stdout_file, "running");
    assert!(content.contains("running"));

    // No pidfile should exist in the tempdir
    let files: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();

    assert!(
        !files.iter().any(|f| f.ends_with(".pid")),
        "no pidfile should be created when not configured, found: {files:?}"
    );
}

// --- Umask flag (R7) ---

// Covers: R21
#[test]
fn umask_flag_sets_daemon_umask() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");
    let stdout_file = dir.path().join("stdout.log");

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "-m",
            "077",
            "-o",
            stdout_file.to_str().unwrap(),
            "--",
            "sh",
            "-c",
            // Create a file; its permissions reveal the effective umask
            &format!("touch {}/probe.txt; stat -f %Lp {}/probe.txt 2>/dev/null || stat -c %a {}/probe.txt",
                dir.path().display(), dir.path().display(), dir.path().display()),
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "daemonize with -m should succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    wait_for_pidfile(&pidfile).expect("pidfile should appear");

    let content = wait_for_file_content(&stdout_file, "600");
    assert!(
        content.contains("600"),
        "file created with umask 077 should have mode 600, got: {content}"
    );
}

// --- Env without equals (R36 edge case) ---

// Covers: R36
#[test]
fn env_without_equals_sets_empty_value() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");
    let env_file = dir.path().join("env.txt");

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "-o",
            env_file.to_str().unwrap(),
            "-E",
            "EMPTY_VAR",
            "--",
            "sh",
            "-c",
            "echo \"VAL=[$EMPTY_VAR]\"",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "daemonize should succeed, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    wait_for_pidfile(&pidfile).expect("pidfile should appear");

    let content = wait_for_file_content(&env_file, "VAL=[]");
    assert!(
        content.contains("VAL=[]"),
        "env var without = should be empty string, got: {content}"
    );
}

// --- Multiple env vars ---

// Covers: R24, R26
#[test]
fn multiple_env_vars() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");
    let env_file = dir.path().join("env.txt");

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "-o",
            env_file.to_str().unwrap(),
            "-E",
            "VAR_A=alpha",
            "-E",
            "VAR_B=beta",
            "--",
            "sh",
            "-c",
            "echo $VAR_A; echo $VAR_B",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "daemonize should succeed, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    wait_for_pidfile(&pidfile).expect("pidfile should appear");

    let content = wait_for_file_content(&env_file, "beta");
    assert!(
        content.contains("alpha"),
        "should have VAR_A, got: {content}"
    );
    assert!(
        content.contains("beta"),
        "should have VAR_B, got: {content}"
    );
}

// --- Bare program name uses PATH search ---

// Covers: R56
#[test]
fn bare_program_name_uses_path_search() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "--",
            "sleep",
            DAEMON_LIFETIME,
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "bare program name should resolve via PATH: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let _daemon = wait_for_daemon(&pidfile).expect("pidfile should appear");
}

// --- Shared lockfile and pidfile path ---

// Covers: R34, R97
#[test]
fn shared_lockfile_pidfile_path() {
    let dir = tempfile::tempdir().unwrap();
    let shared = dir.path().join("shared.pid");

    let output = daemonize_cmd()
        .args([
            "-p",
            shared.to_str().unwrap(),
            "-l",
            shared.to_str().unwrap(),
            "--",
            "sleep",
            DAEMON_LIFETIME,
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "shared pidfile/lockfile should work: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let daemon = wait_for_daemon(&shared).expect("pidfile should appear");
    let pid = daemon.pid();
    let content = std::fs::read_to_string(&shared).unwrap();
    assert_eq!(
        content.trim(),
        pid.to_string(),
        "pidfile should contain PID"
    );
}

// --- Pidfile implies lockfile ---

// Covers: R15
#[test]
fn pidfile_without_lockfile_enforces_single_instance() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");

    // Start first instance with only --pidfile (no --lock)
    let output1 = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "--",
            "sleep",
            DAEMON_LIFETIME,
        ])
        .output()
        .unwrap();
    assert!(
        output1.status.success(),
        "first instance should succeed: {}",
        String::from_utf8_lossy(&output1.stderr)
    );

    let _daemon = wait_for_daemon(&pidfile).expect("pidfile should appear");

    // Second instance with same pidfile should fail (lockfile defaulted to pidfile)
    // Expected to fail, so it runs `true`: a wrong start then exits by itself
    // rather than leaving a daemon nothing will stop.
    let output2 = daemonize_cmd()
        .args(["-p", pidfile.to_str().unwrap(), "--", "true"])
        .output()
        .unwrap();
    assert_eq!(
        output2.status.code(),
        Some(69),
        "second instance should exit 69 (lock conflict), stderr: {}",
        String::from_utf8_lossy(&output2.stderr)
    );
}

// Covers: R132
#[test]
fn no_lock_flag_disables_single_instance() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");

    let output1 = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "--no-lock",
            "--",
            "sleep",
            DAEMON_LIFETIME,
        ])
        .output()
        .unwrap();
    assert!(
        output1.status.success(),
        "first instance should succeed: {}",
        String::from_utf8_lossy(&output1.stderr)
    );
    let daemon1 = wait_for_daemon(&pidfile).expect("pidfile should appear");

    // With --no-lock the pidfile is not flock'd, so a second instance starts.
    let output2 = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "--no-lock",
            "--",
            "sleep",
            DAEMON_LIFETIME,
        ])
        .output()
        .unwrap();
    assert!(
        output2.status.success(),
        "second --no-lock instance should succeed: {}",
        String::from_utf8_lossy(&output2.stderr)
    );
    let daemon2 = wait_for_daemon(&pidfile).expect("pidfile should appear");
    let (pid1, pid2) = (daemon1.pid(), daemon2.pid());
    if pid2 == pid1 {
        // Both name one process; stopping it twice could signal whatever
        // reuses its PID.
        std::mem::forget(daemon2);
    }
    assert_ne!(
        pid1, pid2,
        "second instance should be a distinct daemon, not a stale pidfile read"
    );
}

// Covers: R132
#[test]
fn no_lock_conflicts_with_explicit_lockfile() {
    let dir = tempfile::tempdir().unwrap();
    let lockfile = dir.path().join("test.lock");
    let output = daemonize_cmd()
        .args(["-l", lockfile.to_str().unwrap(), "--no-lock", "--", "true"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(2),
        "clap should reject --no-lock with -l, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

// --- Hyphen arguments pass through to program ---

// Covers: R111
//
// A multi-call binary (busybox, say) picks its applet from argv[0], so a
// symlink must reach it under the symlink's name, not the target's.
#[test]
fn argv0_is_the_program_as_given() {
    let dir = tempfile::tempdir().unwrap();
    let applet = dir.path().join("applet");
    std::os::unix::fs::symlink("/bin/sh", &applet).unwrap();
    let out = dir.path().join("argv0");

    let output = daemonize_cmd()
        .args(["-f", "--"])
        .arg(&applet)
        .args(["-c", &format!("printf %s \"$0\" > {}", out.display())])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&out).unwrap(),
        applet.to_str().unwrap()
    );
}

// Covers: R111
//
// The daemon runs from `/`, so a relative argv[0] would name nothing there:
// a program that re-execs itself through argv[0] would fail. It is made
// absolute against the launch directory, still without resolving the link.
#[test]
fn a_relative_argv0_is_made_absolute_without_resolving_links() {
    let dir = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink("/bin/sh", dir.path().join("applet")).unwrap();
    let out = dir.path().join("argv0");

    let output = daemonize_cmd()
        .current_dir(dir.path())
        .args(["-f", "--", "./applet"])
        .args(["-c", &format!("printf %s \"$0\" > {}", out.display())])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let launch_dir = dir.path().canonicalize().unwrap();
    assert_eq!(
        std::fs::read_to_string(&out).unwrap(),
        launch_dir.join("applet").to_str().unwrap()
    );
}

// Covers: R111
//
// A bare name is looked up in PATH, so it means the same from `/`: it stays.
#[test]
fn a_bare_argv0_stays_as_given() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("argv0");

    let output = daemonize_cmd()
        .args(["-f", "--", "sh", "-c"])
        .arg(format!("printf %s \"$0\" > {}", out.display()))
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "sh");
}

// Covers: R111, R112
#[test]
fn hyphen_arguments_pass_through() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");
    let stdout_file = dir.path().join("stdout.log");

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "-o",
            stdout_file.to_str().unwrap(),
            "--",
            "echo",
            "-n",
            "--flag",
            "-x",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "hyphen args should pass through: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    wait_for_pidfile(&pidfile).expect("pidfile should appear");

    let content = wait_for_file_content(&stdout_file, "--flag");
    assert!(
        content.contains("--flag"),
        "program should receive --flag, got: {content}"
    );
    assert!(
        content.contains("-x"),
        "program should receive -x, got: {content}"
    );
}

// --- Error messages appear on stderr ---

// Covers: R44
#[test]
fn error_message_on_stderr() {
    let output = daemonize_cmd()
        .args(["-p", "relative.pid", "--", "true"])
        .output()
        .unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.is_empty(),
        "error should produce a message on stderr"
    );
    assert!(
        stderr.contains("absolute"),
        "error message should mention 'absolute', got: {stderr}"
    );
}

// --- Foreground mode ---

// Covers: R66, R68
#[test]
fn foreground_mode_runs_program() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");
    let stdout_file = dir.path().join("out.log");

    let output = daemonize_cmd()
        .args([
            "-f",
            "-p",
            pidfile.to_str().unwrap(),
            "-o",
            stdout_file.to_str().unwrap(),
            "--",
            "echo",
            "foreground_test",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "foreground daemonize should succeed, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // R68: the non-fork steps still run — here the pidfile and the stdout
    // redirect, both observable after the program has exited.
    assert!(pidfile.exists(), "pidfile should exist in foreground mode");
    let log = std::fs::read_to_string(&stdout_file).unwrap();
    assert_eq!(
        log, "foreground_test\n",
        "the program's stdout should land in the -o file"
    );
}

// Covers: R66
#[test]
fn foreground_mode_program_is_the_process_the_invoker_started() {
    // What a supervisor relies on `-f` for: no fork, so the program keeps the
    // PID the supervisor spawned and stays its child. The program reports its
    // own PID and parent PID; a daemonizing run would print neither, since its
    // stdout is /dev/null, and would be orphaned if it could.
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");

    let child = daemonize_cmd()
        .args(["-f", "-p", pidfile.to_str().unwrap(), "--"])
        .args(["/bin/sh", "-c", "echo $$ $PPID"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let spawned = child.id();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "foreground should succeed, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let report = String::from_utf8_lossy(&output.stdout);
    let ids: Vec<u32> = report
        .split_whitespace()
        .map(|f| f.parse().unwrap())
        .collect();
    assert_eq!(
        ids,
        [spawned, std::process::id()],
        "expected the program to run as the spawned PID with the test as its \
         parent; the report was {report:?}"
    );
}

// Covers: R134
#[test]
fn foreground_lock_conflict_reports_error() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");

    let output1 = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "--",
            "sleep",
            DAEMON_LIFETIME,
        ])
        .output()
        .unwrap();
    assert!(
        output1.status.success(),
        "first instance should succeed: {}",
        String::from_utf8_lossy(&output1.stderr)
    );
    let _daemon = wait_for_daemon(&pidfile).expect("pidfile should appear");

    // A foreground second instance must report the conflict, not die silently.
    // It runs `true`, so if it wrongly starts it exits and the assertion below
    // says so, rather than the run hanging on a program that never ends.
    let output2 = daemonize_cmd()
        .args(["-f", "-p", pidfile.to_str().unwrap(), "--", "true"])
        .output()
        .unwrap();

    assert_eq!(
        output2.status.code(),
        Some(69),
        "foreground second instance should exit 69, stderr: {}",
        String::from_utf8_lossy(&output2.stderr)
    );
    let stderr = String::from_utf8_lossy(&output2.stderr);
    assert!(
        stderr.contains("lock"),
        "stderr should name the lock conflict, got: {stderr:?}"
    );
}

// --- Group flag ---

// Covers: R35, R51
#[test]
fn user_and_group_switch_is_permitted_to_root_alone() {
    // A numeric group is taken as given (R142), so the root tier does not
    // depend on which group names its image ships.
    assert_switch_status(&["-u", "nobody", "-g", "65534"]);
}

// Covers: R35, R51
#[test]
fn group_only_switch_is_permitted_to_root_alone() {
    assert_switch_status(&["-g", "65534"]);
}

// --- Step 12: a stream must not be a file the daemon owns (R146) ---
//
// Validation compares paths before the files exist, and no comparison of
// spellings can see every way two names reach one file. Step 12 compares the
// files themselves once it has them open. Hard links make a same-file pair on
// every filesystem; the dangling symlink is the shape the path check cannot
// resolve because its target does not exist yet.

fn assert_rejected_as_same_file(output: &std::process::Output) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(64), "stderr: {stderr}");
    assert!(
        stderr.contains("same file"),
        "stderr should say why: {stderr}"
    );
}

// Covers: R146
#[test]
fn stdout_through_a_dangling_symlink_to_the_pidfile_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("daemon.pid");
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&pidfile, &link).unwrap();

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "-o",
            link.to_str().unwrap(),
        ])
        .args(["--", "echo", "hello"])
        .output()
        .unwrap();

    assert_rejected_as_same_file(&output);
    let left = std::fs::read_to_string(&pidfile).unwrap_or_default();
    assert!(
        !left.contains("hello"),
        "the program's output reached the pidfile: {left:?}"
    );
}

// Covers: R146
#[test]
fn stdout_hard_linked_to_the_pidfile_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("daemon.pid");
    let out = dir.path().join("out.log");
    std::fs::write(&pidfile, "stale\n").unwrap();
    std::fs::hard_link(&pidfile, &out).unwrap();

    let output = daemonize_cmd()
        .args(["-p", pidfile.to_str().unwrap(), "-o", out.to_str().unwrap()])
        .args(["--", "echo", "hello"])
        .output()
        .unwrap();

    assert_rejected_as_same_file(&output);
    // The lock is derived from the pidfile, but the user named a pidfile.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("pidfile and stdout"),
        "stderr should name the pidfile: {stderr}"
    );
}

// Covers: R146
#[test]
fn stdout_hard_linked_to_the_lockfile_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let lockfile = dir.path().join("daemon.lock");
    let out = dir.path().join("out.log");
    std::fs::write(&lockfile, "").unwrap();
    std::fs::hard_link(&lockfile, &out).unwrap();

    let output = daemonize_cmd()
        .args([
            "-l",
            lockfile.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
        ])
        .args(["--", "echo", "hello"])
        .output()
        .unwrap();

    assert_rejected_as_same_file(&output);
}

// Covers: R146
#[test]
fn stdout_and_stderr_on_one_file_share_a_descriptor() {
    // Two names for one file must not get two descriptors with independent
    // offsets, where each stream overwrites the other's bytes.
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.log");
    let err = dir.path().join("err.log");
    std::fs::write(&out, "").unwrap();
    std::fs::hard_link(&out, &err).unwrap();

    let output = daemonize_cmd()
        .args([
            "-f",
            "-o",
            out.to_str().unwrap(),
            "-e",
            err.to_str().unwrap(),
        ])
        .args([
            "--",
            "/bin/sh",
            "-c",
            "echo OUT-ONE; echo ERR-TWO >&2; echo OUT-THREE",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&out).unwrap(),
        "OUT-ONE\nERR-TWO\nOUT-THREE\n",
        "the two streams overwrote each other"
    );
}

/// Runs a foreground start, with `-v` when `verbose`, that cannot save its
/// working directory (the caller can no longer search it) and then fails on
/// a lock conflict. Returns the exit code, whether stderr reports the
/// working directory as left changed, and stderr. `None` as root, which searches any
/// directory, so the working directory is saved.
fn fail_with_an_unsaved_working_directory(verbose: bool) -> Option<(Option<i32>, bool, String)> {
    if nix::unistd::geteuid().is_root() {
        return None;
    }
    let dir = tempfile::tempdir().expect("create lockfile directory");
    let lockfile = dir.path().join("test.lock");
    #[expect(clippy::disallowed_methods, reason = "the test's own lock holder")]
    let held = std::fs::File::create(&lockfile).expect("create lockfile");
    let _held = nix::fcntl::Flock::lock(held, nix::fcntl::FlockArg::LockExclusiveNonblock)
        .map_err(|(_, e)| e)
        .expect("hold the conflicting lock");
    let start = tempfile::tempdir().expect("create starting directory");

    // The shell enters the directory, then takes away its search permission,
    // so the CLI cannot save it.
    let output = Command::new("sh")
        .current_dir(start.path())
        .args(["-c", "chmod 0 . && exec \"$0\" \"$@\""])
        .arg(daemonize_bin())
        .args(verbose.then_some("-v"))
        .args(["-f", "-l"])
        .arg(&lockfile)
        .args(["--", "true"])
        .output()
        .expect("run daemonize from the unsearchable directory");

    std::fs::set_permissions(start.path(), std::fs::Permissions::from_mode(0o755))
        .expect("restore directory permissions for cleanup");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let reported = stderr
        .lines()
        .any(|l| l.starts_with("rollback left working directory: "));
    Some((output.status.code(), reported, stderr))
}

// Covers: R164
/// In foreground mode the CLI prints, after the error, each change the
/// rollback could not put back.
#[test]
fn verbose_foreground_failure_prints_what_the_rollback_left_changed() {
    if let Some((code, reported, stderr)) = fail_with_an_unsaved_working_directory(true) {
        assert_eq!((code, reported), (Some(69), true), "stderr: {stderr}");
    }
}

// The process exits on a failed start, so what it left changed in itself
// dies with it; without -v only changes on disk are worth a line.
#[test]
fn foreground_failure_keeps_quiet_about_process_state_it_exits_with() {
    if let Some((code, reported, stderr)) = fail_with_an_unsaved_working_directory(false) {
        assert_eq!((code, reported), (Some(69), false), "stderr: {stderr}");
    }
}
