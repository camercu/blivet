#!/usr/bin/env bash
# scripts/docker-image.sh — build an image from the build context and
# print its ID.
# usage: scripts/docker-image.sh [docker build args...]
#
# The image has no tag, so callers run it by ID: podman resolves a short tag
# to `localhost/` first, and an old image there would run instead. `--load`
# puts the image where `run` finds it under a buildx docker-container
# builder, which otherwise keeps it to itself.
set -euo pipefail
iid=$(mktemp)
trap 'rm -f "$iid"' EXIT
"$(dirname "$0")/build-context.sh" \
    | docker build --load --iidfile "$iid" "$@" - >&2
cat "$iid"
