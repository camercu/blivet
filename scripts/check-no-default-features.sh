#!/usr/bin/env bash
# scripts/check-no-default-features.sh — type-check the library the way a
# consumer who wants no CLI gets it.
#
# `cli` is on by default, so every other recipe compiles clap and none of
# them would notice the library itself growing a dependency on it. Without
# this the feature is a claim in the manifest that nothing ever compiles.
#
# --all-targets: the integration tests reach the CLI through Cargo's
# CARGO_BIN_EXE_daemonize, and a binary skipped for unmet required-features
# is the case that would break them.
#
# Compiling without the feature does not show clap is gone: an
# unconditional clap compiles fine. So this also asks cargo for the
# resolved graph — what a consumer builds, not how the manifest is worded —
# and fails if clap is in it. Plain cargo there, since its output is parsed.
set -euo pipefail
read -ra cargo <<<"${RTK_CARGO:-cargo}"
RUSTFLAGS="-D warnings" "${cargo[@]}" check --no-default-features --all-targets ${CARGO_LOCKED:+"$CARGO_LOCKED"}
graph=$(cargo tree ${CARGO_LOCKED:+"$CARGO_LOCKED"} -p blivet --no-default-features -e normal --prefix none)
if grep -q '^clap ' <<<"$graph"; then
    echo "the library without its cli feature still builds clap" >&2
    exit 1
fi
