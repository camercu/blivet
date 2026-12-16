#!/usr/bin/env bash
# scripts/check-cross.sh — type-check and lint the non-host Unix targets.
#
# Catches platform type differences (rlim_t is i64 on FreeBSD, u64
# elsewhere), libc constants a platform lacks (bionic has no AT_EACCESS), and
# lints on code `cfg`-gated to one OS (the cast lints in each
# `thread_count::count`), which host clippy never sees. Clippy needs only the
# target's std (rustup-installable); OpenBSD is tier-3 without one, so CI's
# OpenBSD smoke remains the backstop there.
#
# --all-targets because the test helpers and the shipped example also reach
# for platform items; -D warnings because a deprecated stub is a warning, and
# the stubs are what a best-effort target resolves to.
#
# "Any other Unix" is not checkable as a class — `x86_64-pc-solaris` does not
# compile, because `nix` gates `Flock` and `sys::resource` away there.
# illumos stands in for the tier: it is a Unix the table does not list, so it
# exercises every fallback branch, and it has a rustup std to check against.
set -euo pipefail
read -ra cargo <<<"${RTK_CARGO:-cargo}"
targets=(x86_64-unknown-linux-gnu x86_64-unknown-freebsd x86_64-unknown-netbsd
    aarch64-linux-android x86_64-linux-android x86_64-unknown-illumos)
rustup target add "${targets[@]}"
for target in "${targets[@]}"; do
    "${cargo[@]}" clippy ${CARGO_LOCKED:+"$CARGO_LOCKED"} --all-targets --target "$target" -- -D warnings
done
