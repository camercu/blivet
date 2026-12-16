#!/usr/bin/env bash
# scripts/build-context.sh — the build context both container tiers get,
# as a tar stream on stdout.
#
# The files git tracks, plus untracked files `.gitignore` does not exclude:
# what the working tree holds for the build, and nothing it marks as local
# state. `.gitignore` is the one list of what stays out; there is no
# `.dockerignore` to fall out of step with it. A tracked file deleted in the
# working tree is skipped, as it would be from a commit of the tree as it
# stands.
set -euo pipefail
git ls-files -z --cached --others --exclude-standard \
    | while IFS= read -r -d '' f; do [ -e "$f" ] && printf '%s\0' "$f"; done \
    | tar --null -T - -cf -
