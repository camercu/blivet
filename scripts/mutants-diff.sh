#!/usr/bin/env bash
# scripts/mutants-diff.sh — mutation-test only the Rust lines changed since
# a base, so the cost follows the size of the change.
# usage: scripts/mutants-diff.sh <base>
#
# Work not yet committed counts, new files included, so this runs before a
# commit as well as in CI. Root-only code needs `just mutants-docker`: its
# tests skip here, so its mutants show as missed.
set -euo pipefail
base=$1
here=$(dirname "$0")
diff=$(mktemp)
trap 'rm -f "$diff"' EXIT
"$here/rust-diff.sh" "$base" > "$diff"
sh "$here/cargo-mutants.sh" --in-diff "$diff"
