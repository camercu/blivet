#![forbid(unsafe_code)]

//! The Android smoke consumer must run the artifact selected by its build.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

fn executable(path: &Path, body: &str) {
    std::fs::write(path, body).expect("write Android smoke fixture");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .expect("make the smoke fixture executable");
}

#[test]
fn smoke_runs_the_explicit_library_artifact_outside_deps() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let work = tempfile::tempdir().unwrap();
    let cli_dir = work.path().join("target/x86_64-linux-android/debug");
    let tools = work.path().join("tools");
    let device = work.path().join("device");
    let scripts = work.path().join("scripts");
    for dir in [&cli_dir, &tools, &device, &scripts] {
        std::fs::create_dir_all(dir).unwrap();
    }
    executable(&cli_dir.join("daemonize"), "#!/bin/sh\nexit 0\n");
    let artifact = work.path().join("selected library test");
    executable(
        &artifact,
        "#!/bin/sh\necho 'selected artifact ran'\necho 'test result: ok. 1 passed; 0 failed; 0 ignored'\n",
    );
    std::fs::copy(
        root.join("scripts/assert-tests-ran.sh"),
        scripts.join("assert-tests-ran.sh"),
    )
    .unwrap();
    // adb is the external device boundary. Uploads and the test command use
    // real files; unrelated device setup commands have no effect on this host.
    executable(
        &tools.join("adb"),
        r#"#!/bin/sh
set -eu
case "$1" in
    push) cp "$2" "$ANDROID_FIXTURE_DEVICE/${3##*/}" ;;
    shell)
        if [ "$2" = cat ]; then
            echo 123
        elif [ "$#" -eq 2 ]; then
            case "$2" in
                *./blivet-tests) "$ANDROID_FIXTURE_DEVICE/blivet-tests" ;;
            esac
        fi
        ;;
esac
"#,
    );

    let output = Command::new("bash")
        .arg(root.join("scripts/android-smoke.sh"))
        .arg("x86_64-linux-android")
        .arg(&artifact)
        .env(
            "PATH",
            format!("{}:{}", tools.display(), std::env::var("PATH").unwrap()),
        )
        .env("ANDROID_FIXTURE_DEVICE", &device)
        .current_dir(work.path())
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "smoke rejected the selected artifact: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("selected artifact ran"));
}
