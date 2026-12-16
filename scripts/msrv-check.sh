#!/usr/bin/env bash
# scripts/msrv-check.sh — fail if a resolved dependency declares a
# rust-version above the toolchains CI must satisfy.
# usage: scripts/msrv-check.sh <openbsd_rust> <docker_rust>
#
# Two floors, because the failure modes differ:
#
#   runtime deps (normal + build) — must fit this crate's MSRV, or consumers
#       on that MSRV cannot build blivet at all.
#   dev-dependencies — need only fit the oldest rustc that builds or runs our
#       test suite, which is the lower of openbsd_rust and docker_rust (the
#       justfile variables). Over-declaring is common (heapless declares 1.87
#       yet compiles on 1.85), so holding dev-deps to the crate MSRV would
#       reject working graphs.
#
# Cargo is not a backstop for either: the toolchain the msrv job pins (1.85)
# predates the resolver diagnostic and silently compiled serial_test 4.x
# (rust-version 1.93.1), a dev-dependency at the time — only OpenBSD's 1.90
# cargo, which does enforce, caught it. Reading metadata directly holds on
# every toolchain.
set -euo pipefail
openbsd_rust=$1
docker_rust=$2
msrv=$(cargo metadata --format-version 1 --no-deps \
    | jq -r '.packages[] | select(.name == "blivet") | .rust_version')
[ -n "$msrv" ] && [ "$msrv" != "null" ] || { echo "no rust-version in Cargo.toml"; exit 1; }
# `rust-version` may be spelled with or without a patch component, and
# `sort -V` orders 1.85 before 1.85.0 — so a dep that exactly MEETS the
# floor would be reported as exceeding it. Pad both to three parts first.
pad() { awk -F. '{ printf "%d.%d.%d\n", $1, ($2 == "" ? 0 : $2), ($3 == "" ? 0 : $3) }' <<<"$1"; }
# The dev floor is whichever of the two test toolchains is older.
if [ "$(printf '%s\n%s\n' "$(pad "$openbsd_rust")" "$(pad "$docker_rust")" \
    | sort -V | head -1)" = "$(pad "$docker_rust")" ]; then
    dev_floor=$docker_rust
else
    dev_floor=$openbsd_rust
fi
runtime=$(cargo tree -e normal,build --prefix none ${CARGO_LOCKED:+"$CARGO_LOCKED"} \
    | awk 'NF >= 2 { sub(/^v/, "", $2); print $1 "@" $2 }' | sort -u)
offenders=$(cargo metadata --format-version 1 ${CARGO_LOCKED:+"$CARGO_LOCKED"} \
    --filter-platform "$(rustc -vV | sed -n 's/^host: //p')" \
    | jq -r '.packages[] | select(.rust_version != null) | "\(.name)@\(.version) \(.rust_version)"' \
    | while read -r pkg req; do
        if grep -qxF "$pkg" <<<"$runtime"; then
            floor=$msrv kind=runtime
        else
            floor=$dev_floor kind=dev
        fi
        padded_req=$(pad "$req")
        [ "$(printf '%s\n%s\n' "$(pad "$floor")" "$padded_req" | sort -V | head -1)" = "$padded_req" ] \
            || echo "  $pkg ($kind) requires rustc $req > $floor"
    done)
if [ -n "$offenders" ]; then
    echo "dependencies exceed the supported rustc floor:"
    echo "$offenders"
    echo "pin the dependency back, or raise the floor deliberately"
    exit 1
fi
echo "dependencies fit MSRV $msrv (runtime) and $dev_floor (dev)"
