#![forbid(unsafe_code)]

//! E2E test for the `daemonize` single-threaded guard (R45).
//!
//! `daemonize` reads the process thread count and panics if more than
//! one thread is running — *before* it forks. So spawning a second thread and
//! calling it is safe: it panics on the check and never daemonizes the test
//! process. Built where `daemonize` is the real function rather than a
//! deprecated stub, which is exactly where the thread count can be read — so
//! it gates on that capability and not on a list of OS names, which is what
//! left Android out of a test of a function Android has.

#![cfg(blivet_thread_count)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;

use blivet::DaemonConfig;

// Covers: R69
#[test]
fn checked_entry_points_refuse_a_requested_descriptor_sweep() {
    let mut config = DaemonConfig::new();
    config.foreground(true).close_fds(true);

    let error = blivet::daemonize(&config).unwrap_err();
    assert!(matches!(
        error.kind(),
        blivet::ErrorKind::ValidationError(_)
    ));
    assert!(error.to_string().contains("daemonize_unchecked"));

    let error = blivet::daemonize_with::<()>(&config, || panic!("init ran")).unwrap_err();
    assert!(matches!(
        error.kind(),
        blivet::ErrorKind::ValidationError(_)
    ));
    assert!(error.to_string().contains("daemonize_with_unchecked"));
}

// Covers: R45
#[test]
fn daemonize_panics_when_not_single_threaded() {
    // Spawn a second thread and keep it parked (alive) so the process has >1
    // thread for the duration of the call.
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::channel();
    let worker = {
        let stop = Arc::clone(&stop);
        thread::spawn(move || {
            ready_tx.send(()).unwrap();
            while !stop.load(Ordering::Acquire) {
                thread::park();
            }
        })
    };
    ready_rx.recv().unwrap(); // worker is running -> thread count is now >= 2

    // Must panic on the thread-count check, before any fork.
    let config = DaemonConfig::new();
    let result = std::panic::catch_unwind(|| blivet::daemonize(&config));

    // Release the keepalive thread regardless of the outcome.
    stop.store(true, Ordering::Release);
    worker.thread().unpark();
    worker.join().unwrap();

    let payload = result.expect_err("daemonize must panic with >1 thread");
    let msg = payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or("<non-string panic payload>");
    assert!(
        msg.contains("threads running (expected 1)"),
        "panic should name the thread-count problem, got: {msg:?}"
    );
}

// Covers: R45
#[test]
fn daemonize_with_panics_when_not_single_threaded_before_init_runs() {
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::channel();
    let worker = {
        let stop = Arc::clone(&stop);
        thread::spawn(move || {
            ready_tx.send(()).unwrap();
            while !stop.load(Ordering::Acquire) {
                thread::park();
            }
        })
    };
    ready_rx.recv().unwrap();

    let config = DaemonConfig::new();
    let mut ran = false;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        blivet::daemonize_with(&config, || {
            ran = true;
            Ok(())
        })
    }));

    stop.store(true, Ordering::Release);
    worker.thread().unpark();
    worker.join().unwrap();

    let payload = result.expect_err("daemonize_with must panic with >1 thread");
    let msg = payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or("<non-string panic payload>");
    assert!(
        msg.contains("daemonize_with: ") && msg.contains("threads running (expected 1)"),
        "panic should name daemonize_with and the thread count, got: {msg:?}"
    );
    assert!(!ran, "init ran before the thread check");
}
