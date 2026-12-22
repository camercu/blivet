#![forbid(unsafe_code)]

//! Integration tests for Linux-specific and root-only features.
//!
//! These tests are `#[ignore]` by default and run via `--include-ignored`
//! inside the Docker container (which runs as root on Linux).

// Printing that may panic is fine here: test output.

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
use std::process::Command;

fn daemonize_cmd() -> Command {
    Command::new(daemonize_bin())
}

/// The UID the container's passwd database gives `user`. Panics if the lookup
/// fails: a test comparing against it has nothing to assert without it.
fn uid_of(user: &str) -> u32 {
    let out = Command::new("id")
        .args(["-u", user])
        .output()
        .expect("run id -u");
    assert!(
        out.status.success(),
        "id -u {user} failed: the image is missing the test user"
    );
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .expect("id -u must print a numeric UID")
}

/// The primary GID the container's passwd database gives `user`, failing
/// loudly like [`uid_of`].
fn primary_gid_of(user: &str) -> u32 {
    let out = Command::new("id")
        .args(["-g", user])
        .output()
        .expect("run id -g");
    assert!(
        out.status.success(),
        "id -g {user} failed: the image is missing the test user"
    );
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .expect("id -g must print a numeric GID")
}

/// Every GID `user` belongs to, primary first, failing loudly like
/// [`uid_of`].
fn groups_of(user: &str) -> Vec<u32> {
    let out = Command::new("id")
        .args(["-G", user])
        .output()
        .expect("run id -G");
    assert!(
        out.status.success(),
        "id -G {user} failed: the image is missing the test user"
    );
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .map(|g| g.parse().expect("id -G must list numeric GIDs"))
        .collect()
}

/// The GID the container's group database gives `group`, failing loudly like
/// [`uid_of`].
fn gid_of_group(group: &str) -> u32 {
    let out = Command::new("getent")
        .args(["group", group])
        .output()
        .expect("run getent group");
    assert!(
        out.status.success(),
        "getent group {group} failed: the image is missing the test group"
    );
    let line = String::from_utf8_lossy(&out.stdout);
    line.trim()
        .split(':')
        .nth(2)
        .expect("group record must contain a GID")
        .parse()
        .expect("group GID must be numeric")
}

/// Check that we are running as root on Linux. Returns false otherwise.
fn is_root_on_linux() -> bool {
    cfg!(target_os = "linux") && nix::unistd::geteuid().as_raw() == 0
}

// ============================================================
// Identity switch tests (R27, R28, R29, R35)
// ============================================================

// Covers: R171
#[test]
#[ignore = "requires root and setpriv in the privileged Linux tier"]
fn mismatched_launch_ids_are_rejected_before_parsing_help() {
    if !is_root_on_linux() {
        return;
    }
    let output = Command::new("setpriv")
        .args(["--ruid", "testuser"])
        .arg(daemonize_bin())
        .arg("--help")
        .output()
        .expect("request help with distinct real and effective user IDs");
    assert_eq!(output.status.code(), Some(77), "{output:?}");
    assert!(
        output.stdout.is_empty(),
        "help was printed before the ID check"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("real and effective"));
}

// Covers: R171
#[test]
#[ignore = "requires root and setpriv in the privileged Linux tier"]
fn mismatched_launch_ids_refuse_the_command_before_opening_files() {
    if !is_root_on_linux() {
        return;
    }

    // Change one ID in the child without installing a setuid or setgid binary.
    for ids in [
        &["--ruid", "testuser"][..],
        &["--rgid", "testgroup", "--keep-groups"],
        &["--euid", "testuser"],
        &["--egid", "testgroup", "--keep-groups"],
    ] {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("output");
        std::fs::write(&log, b"original").unwrap();
        let output = Command::new("setpriv")
            .args(ids)
            .arg(daemonize_bin())
            .args(["-f", "-o"])
            .arg(&log)
            .args(["--", "/bin/true"])
            .output()
            .expect("run the CLI with distinct real and effective IDs");
        assert_eq!(
            output.status.code(),
            Some(77),
            "{ids:?} should be refused: {output:?}"
        );
        assert!(String::from_utf8_lossy(&output.stderr).contains("real and effective"));
        assert_eq!(std::fs::read(&log).unwrap(), b"original", "{ids:?}");
    }
}

// Covers: R27
#[test]
#[ignore]
#[expect(
    clippy::disallowed_macros,
    reason = "the test reports its explicit outcome to the harness"
)]
fn user_switch_sets_uid_and_gid() {
    if !is_root_on_linux() {
        eprintln!("skipping: requires root on Linux");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");
    let env_file = dir.path().join("id_output.txt");

    // Make output dir writable by anyone so the switched user can write
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o777),
    )
    .unwrap();

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "-u",
            "testuser",
            "-o",
            env_file.to_str().unwrap(),
            "--",
            "sh",
            "-c",
            format!("id -u; id -g; exec sleep {DAEMON_LIFETIME}").as_str(),
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "daemonize with -u should succeed as root: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let daemon = wait_for_daemon(&pidfile).expect("pidfile should appear");
    let pid = daemon.pid();

    // The daemon has already dropped privileges and exec'd by the time the
    // parent exits (above), so its UID/GID are queryable immediately.
    let info = query_process(pid).expect("daemon process should exist");

    // Resolve expected UID/GID for testuser
    let expected_uid = uid_of("testuser");

    let expected_gid = primary_gid_of("testuser");

    assert_eq!(info.uid, expected_uid, "daemon UID should match testuser");
    assert_eq!(info.gid, expected_gid, "daemon GID should match testuser");

    // What the daemon itself reports: `id -u` then `id -g`, one line each.
    // Poll for both lines; `id -u` alone can land first.
    let expected_report = format!("{expected_uid}\n{expected_gid}\n");
    let id_output = wait_for_file_content(&env_file, &expected_report);
    assert_eq!(
        id_output, expected_report,
        "id -u and id -g inside the daemon should report testuser"
    );
}

// Covers: R28, R29
#[test]
#[ignore]
#[expect(
    clippy::disallowed_macros,
    reason = "the test reports its explicit outcome to the harness"
)]
fn user_switch_sets_env_vars() {
    if !is_root_on_linux() {
        eprintln!("skipping: requires root on Linux");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");
    let env_file = dir.path().join("env_output.txt");

    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o777),
    )
    .unwrap();

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "-u",
            "testuser",
            "-o",
            env_file.to_str().unwrap(),
            "--",
            "sh",
            "-c",
            format!("echo USER=$USER; echo HOME=$HOME; echo LOGNAME=$LOGNAME; exec sleep {DAEMON_LIFETIME}").as_str(),
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "daemonize failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let _daemon = wait_for_daemon(&pidfile).expect("pidfile should appear");
    // Poll for the daemon's output instead of a fixed sleep. Each echo is
    // its own write, so wait for the last line, not the first.
    let content = wait_for_file_content(&env_file, "LOGNAME=");

    // R28: USER and LOGNAME should be set to target user
    assert!(
        content.contains("USER=testuser"),
        "USER should be testuser, got: {content}"
    );
    assert!(
        content.contains("LOGNAME=testuser"),
        "LOGNAME should be testuser, got: {content}"
    );
    // R29: HOME should be testuser's home dir
    assert!(
        content.contains("HOME=/home/testuser"),
        "HOME should be /home/testuser, got: {content}"
    );
}

// ============================================================
// Output file ownership after the identity switch (R10, R64)
// ============================================================

// Covers: R10, R64, R71
#[test]
#[ignore]
#[expect(
    clippy::disallowed_macros,
    reason = "the test reports its explicit outcome to the harness"
)]
fn output_file_owned_by_target_user() {
    if !is_root_on_linux() {
        eprintln!("skipping: requires root on Linux");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");
    let stdout_file = dir.path().join("stdout.log");
    let stderr_file = dir.path().join("stderr.log");

    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o777),
    )
    .unwrap();

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "-u",
            "testuser",
            "-o",
            stdout_file.to_str().unwrap(),
            "-e",
            stderr_file.to_str().unwrap(),
            "--",
            "sh",
            "-c",
            format!("echo hello; echo err >&2; exec sleep {DAEMON_LIFETIME}").as_str(),
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "daemonize failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let _daemon = wait_for_daemon(&pidfile).expect("pidfile should appear");
    // Poll for the daemon's output instead of a fixed sleep; this also confirms
    // both redirect files are present before the ownership checks.
    wait_for_file_content(&stdout_file, "hello");
    wait_for_file_content(&stderr_file, "err");

    // Resolve testuser's UID
    let expected_uid = uid_of("testuser");

    // Check file ownership
    use std::os::unix::fs::MetadataExt;
    let stdout_meta = std::fs::metadata(&stdout_file).unwrap();
    let stderr_meta = std::fs::metadata(&stderr_file).unwrap();

    assert_eq!(
        stdout_meta.uid(),
        expected_uid,
        "stdout file should be owned by testuser"
    );
    assert_eq!(
        stderr_meta.uid(),
        expected_uid,
        "stderr file should be owned by testuser"
    );
}

// ============================================================
// /proc-based process info (Linux-specific CWD check)
// ============================================================

#[test]
#[ignore]
#[cfg(target_os = "linux")]
fn proc_based_cwd_query() {
    // Verify that /proc/<pid>/cwd works for our own process
    let pid = std::process::id();
    let link = std::fs::read_link(format!("/proc/{pid}/cwd"));
    assert!(link.is_ok(), "/proc/{pid}/cwd should be a readable symlink");

    let cwd = std::env::current_dir().unwrap();
    assert_eq!(
        link.unwrap(),
        cwd,
        "/proc/self/cwd should match current_dir()"
    );
}

// Covers: R22
#[test]
#[ignore]
#[cfg(target_os = "linux")]
fn daemon_cwd_via_proc() {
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

    // Verify CWD via /proc
    let proc_cwd = std::fs::read_link(format!("/proc/{pid}/cwd"));
    assert!(proc_cwd.is_ok(), "/proc/{pid}/cwd should be readable");

    let expected = std::fs::canonicalize(chdir).unwrap();
    assert_eq!(
        proc_cwd.unwrap(),
        expected,
        "daemon CWD via /proc should match configured chdir"
    );
}

// ============================================================
// Identity switch with supplementary groups (R27)
// ============================================================

// Covers: R27, R59
#[test]
#[ignore]
#[expect(
    clippy::disallowed_macros,
    reason = "the test reports its explicit outcome to the harness"
)]
fn user_switch_sets_supplementary_groups() {
    if !is_root_on_linux() {
        eprintln!("skipping: requires root on Linux");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");
    let groups_file = dir.path().join("groups.txt");

    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o777),
    )
    .unwrap();

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "-u",
            "testuser",
            "-o",
            groups_file.to_str().unwrap(),
            "--",
            "sh",
            "-c",
            format!("id -G; exec sleep {DAEMON_LIFETIME}").as_str(),
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "daemonize failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let _daemon = wait_for_daemon(&pidfile).expect("pidfile should appear");

    // Expected groups for testuser. Computed first so we can poll the daemon's
    // output for them instead of sleeping a fixed interval.
    let mut exp_groups = groups_of("testuser");

    let content = wait_for_file_content(&groups_file, &exp_groups[0].to_string());

    // The daemon's groups should match the expected groups for testuser
    let mut daemon_groups: Vec<u32> = content
        .split_whitespace()
        .map(|g| g.parse().unwrap())
        .collect();
    daemon_groups.sort();
    exp_groups.sort();
    assert_eq!(
        daemon_groups, exp_groups,
        "daemon supplementary groups should match testuser's groups"
    );
}

// ============================================================
// Non-root identity switch validation (R35) — runs as root, validates
// that the error path works for non-existent users
// ============================================================

// Covers: R51
#[test]
#[ignore]
#[expect(
    clippy::disallowed_macros,
    reason = "the test reports its explicit outcome to the harness"
)]
fn user_switch_nonexistent_user_fails() {
    if !is_root_on_linux() {
        eprintln!("skipping: requires root on Linux");
        return;
    }

    let output = daemonize_cmd()
        .args(["-u", "nonexistent_user_xyz_12345", "--", "true"])
        .output()
        .unwrap();

    // Should fail with UserNotFound exit code (67)
    assert_eq!(
        output.status.code(),
        Some(67),
        "nonexistent user should exit 67, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

// ============================================================
// Group switching tests (R61, R70)
// ============================================================

// Covers: R61
#[test]
#[ignore]
#[expect(
    clippy::disallowed_macros,
    reason = "the test reports its explicit outcome to the harness"
)]
fn group_only_switch_sets_gid() {
    if !is_root_on_linux() {
        eprintln!("skipping: requires root on Linux");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");

    let output = daemonize_cmd()
        .args([
            "-g",
            "testgroup",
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
        "group-only switch should succeed, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let daemon = wait_for_daemon(&pidfile).expect("pidfile should appear");
    let pid = daemon.pid();

    let info = query_process(pid).expect("daemon process should exist");

    // R61: group-only sets the GID and leaves the UID root.
    assert_eq!(info.uid, 0, "UID should remain root for group-only switch");
    assert_eq!(
        info.gid,
        gid_of_group("testgroup"),
        "GID should be testgroup's"
    );
}

// Covers: R60, R70
#[test]
#[ignore]
#[expect(
    clippy::disallowed_macros,
    reason = "the test reports its explicit outcome to the harness"
)]
fn user_and_group_switch_sets_independent_gid() {
    if !is_root_on_linux() {
        eprintln!("skipping: requires root on Linux");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");

    // Switch user to testuser but group to testgroup (independent group)
    let output = daemonize_cmd()
        .args([
            "-u",
            "testuser",
            "-g",
            "testgroup",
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
        "user+group switch should succeed, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let daemon = wait_for_daemon(&pidfile).expect("pidfile should appear");
    let pid = daemon.pid();

    let info = query_process(pid).expect("daemon process should exist");

    // R60/R70: UID is testuser's, GID is testgroup's rather than testuser's
    // primary group.
    assert_eq!(info.uid, uid_of("testuser"), "UID should be testuser's");
    assert_eq!(
        info.gid,
        gid_of_group("testgroup"),
        "GID should be testgroup's GID, not testuser's primary group"
    );
}

// Covers: R60, R101
//
// The user+group case must seed the supplementary group set from the *user's*
// primary GID via `initgroups(user, primary_gid)`, independently of the explicit
// `-g` group that becomes the effective GID.
// `user_and_group_switch_sets_independent_gid` only checks the effective GID, so
// a bug seeding `initgroups` with the explicit group's GID instead of the user's
// primary GID would pass unnoticed. This asserts the daemon's group set still
// contains testuser's primary GID even when the effective GID is testgroup.
#[test]
#[ignore]
#[expect(
    clippy::disallowed_macros,
    reason = "the test reports its explicit outcome to the harness"
)]
fn user_and_group_switch_seeds_supplementary_from_user() {
    if !is_root_on_linux() {
        eprintln!("skipping: requires root on Linux");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");
    let groups_file = dir.path().join("groups.txt");

    // The switched-to user must be able to write the groups file.
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o777),
    )
    .unwrap();

    // testuser's primary GID must survive as a supplementary group even though
    // the effective GID is overridden to testgroup.
    let primary_gid = primary_gid_of("testuser").to_string();

    // testgroup's GID becomes the effective GID; poll on it since it is always
    // present in `id -G` once the daemon has switched.
    let testgroup_gid = gid_of_group("testgroup").to_string();

    // Guard: the test is only discriminating if the two GIDs differ. If the
    // container ever gives testuser a primary group equal to testgroup, this
    // assertion would be vacuous — fail loudly instead.
    assert_ne!(
        primary_gid, testgroup_gid,
        "test setup invalid: testuser's primary GID must differ from testgroup's"
    );

    let output = daemonize_cmd()
        .args([
            "-p",
            pidfile.to_str().unwrap(),
            "-u",
            "testuser",
            "-g",
            "testgroup",
            "-o",
            groups_file.to_str().unwrap(),
            "--",
            "sh",
            "-c",
            format!("id -G; exec sleep {DAEMON_LIFETIME}").as_str(),
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "user+group switch should succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let _daemon = wait_for_daemon(&pidfile).expect("pidfile should appear");
    let content = wait_for_file_content(&groups_file, &testgroup_gid);
    let groups: Vec<&str> = content.split_whitespace().collect();

    assert!(
        groups.contains(&primary_gid.as_str()),
        "daemon supplementary groups must include testuser's primary GID \
         {primary_gid} (initgroups must seed from the user's primary GID, not \
         the explicit -g group {testgroup_gid}); got: {content}"
    );
}

// Covers: R51
#[test]
#[ignore]
#[expect(
    clippy::disallowed_macros,
    reason = "the test reports its explicit outcome to the harness"
)]
fn nonexistent_group_fails_with_exit_67() {
    if !is_root_on_linux() {
        eprintln!("skipping: requires root on Linux");
        return;
    }

    let output = daemonize_cmd()
        .args(["-g", "nonexistent_group_xyz_12345", "--", "true"])
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(67),
        "nonexistent group should exit 67, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

// Covers: R63
#[test]
#[ignore]
#[expect(
    clippy::disallowed_macros,
    reason = "the test reports its explicit outcome to the harness"
)]
fn numeric_uid_switch() {
    if !is_root_on_linux() {
        eprintln!("skipping: requires root on Linux");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("test.pid");

    let testuser_uid = uid_of("testuser").to_string();

    let output = daemonize_cmd()
        .args([
            "-u",
            &testuser_uid,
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
        "numeric UID switch should succeed, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let daemon = wait_for_daemon(&pidfile).expect("pidfile should appear");
    let pid = daemon.pid();

    let info = query_process(pid).expect("daemon process should exist");
    assert_eq!(
        info.uid,
        testuser_uid.parse::<u32>().unwrap(),
        "UID should match numeric UID"
    );
}
