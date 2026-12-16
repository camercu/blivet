#!/usr/bin/env bash
# scripts/mutants-docker.sh — mutation-test in the privileged container,
# as root with the ignored tests, so root-only code meets the tests that
# can kill its mutants.
# usage: scripts/mutants-docker.sh <docker_rust> [base]
#
# With base, only the lines changed since it, as `just mutants-diff` selects
# them; without, the whole crate. `mutants.out` comes back to the host
# either way.
set -euo pipefail
docker_rust=$1
base=${2:-}
here=$(dirname "$0")
diff=$(mktemp)
name="blivet-mutants-$$"
trap 'rm -f "$diff"; docker rm -f "$name" >/dev/null 2>&1 || true' EXIT
image=$("$here/docker-image.sh" \
    --build-arg RUST_VERSION="$docker_rust" --target mutants)
mode=""
if [ -n "$base" ]; then
    "$here/rust-diff.sh" "$base" > "$diff"
    mode="--in-diff"
fi
rc=0
docker run -i --name "$name" --init --privileged "$image" \
    sh scripts/privileged-mutants.sh ${mode:+"$mode"} < "$diff" || rc=$?
rm -rf mutants.out
docker cp "$name:/src/mutants.out" mutants.out || true
exit "$rc"
