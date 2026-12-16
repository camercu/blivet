#!/usr/bin/env bash
# scripts/rust-diff.sh — the Rust lines changed since a base, as a diff on
# stdout, for cargo-mutants' `--in-diff`. Uncommitted and untracked files
# count.
# usage: scripts/rust-diff.sh <base>
set -euo pipefail
base=$1
# Rust sources only: cargo-mutants mutates nothing else, and its diff parser
# takes a removed line that starts with "-- " for a file header and panics.
# Markdown has such lines; Rust source has none outside a string literal.
git diff "$(git merge-base "$base" HEAD)" -- '*.rs'
# `git diff` leaves out files git does not track yet; add each as new.
git ls-files -z --others --exclude-standard -- '*.rs' | while IFS= read -r -d '' f; do
    git diff --no-index -- /dev/null "$f" || true
done
