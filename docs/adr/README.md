# Architecture decision records

Each file records one decision: the context that forced it, the decision
itself, and the consequences that follow. Records are immutable once accepted —
a decision that changes gets a new record that supersedes the old one, so the
history of why the code looks like this survives the code changing.

Format: `NNNN-kebab-case-title.md`, numbered in acceptance order.

| ADR | Title | Status |
| --- | --- | --- |
| [0001](0001-capability-based-platform-gating.md) | Gate platform differences on capabilities, not OS names | Accepted |
| [0002](0002-android-support-and-test-tiers.md) | Android is a supported platform, proven by tiered CI | Accepted (tier 3's standing superseded by 0003) |
| [0003](0003-the-emulator-tier-is-advisory.md) | The Android emulator tier is advisory, not a release gate | Accepted |
| [0004](0004-privileged-init-runs-inside-daemonize.md) | Privileged init runs inside the daemonize call | Accepted (descriptor sweep policy superseded by 0008) |
| [0005](0005-chroot-stays-out-of-scope.md) | Chroot stays out of scope; library-owned chroot is deferred | Accepted (chroot deferred) |
| [0006](0006-the-notification-channel-cannot-raise-sigpipe.md) | The notification channel cannot raise SIGPIPE | Accepted |
| [0007](0007-system-calls-stay-real-in-tests.md) | System calls stay real in tests | Accepted |
| [0008](0008-preserve-inherited-descriptors-in-rust.md) | Preserve inherited descriptors in Rust | Accepted |
| [0009](0009-portable-exec-notification.md) | Portable exec notification | Accepted |
