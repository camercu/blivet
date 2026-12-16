#!/usr/bin/env bash
# scripts/package-test.sh — test the crate as a consumer receives it.
#
# `src/` ships and the rest of the repository does not, so a `#[cfg(test)]`
# guard in `src/` that reaches outside `Cargo.toml`'s include list passes in
# a checkout and fails for a consumer. That shipped once: a guard read the
# justfile, which is not packaged. This unpacks the crate as published and
# runs its tests there, where a read of a file the crate does not ship fails
# the way a consumer's would.
set -euo pipefail
root=$PWD
version=$(cargo metadata --format-version 1 --no-deps \
    | jq -r '.packages[] | select(.name == "blivet") | .version')
# --allow-dirty: this tests the packaged file set, which is what a developer
# is about to commit. Whether the tree is committed is a publishing
# question, and CI answers it from a clean checkout. Without the flag the
# recipe refuses mid-change, and `ci-full` with it — the gate a developer
# reaches for before a push.
cargo package --locked --allow-dirty
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
tar xf "target/package/blivet-$version.crate" -C "$work"
cd "$work/blivet-$version"
# Through the guard like every other tier: a packaged copy whose tests all
# vanished would otherwise report success having proven nothing.
sh "$root/scripts/assert-tests-ran.sh" cargo test --locked --lib
