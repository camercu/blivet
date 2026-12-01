# Git exports these to hooks, and no recipe tool should inherit them:
# cargo-deny updates its advisory db with `git -C <db> fetch` and
# `reset --hard FETCH_HEAD`, and -C does not override GIT_DIR. Inside a
# hook (a submodule's pre-push, say) that reset this repo to its origin,
# dropping unpushed commits.
unexport GIT_DIR
unexport GIT_WORK_TREE
unexport GIT_INDEX_FILE

# Environment variable: set CARGO_LOCKED=--locked in CI for reproducibility
locked := env("CARGO_LOCKED", "")

# cargo driver. Defaults to plain `cargo`; set RTK_CARGO="rtk cargo" (see the
# `ci-rtk` target) to route the compile-heavy recipes through rtk for
# token-compressed output. Only used where rtk both compresses the subcommand
# and the output is for reading — recipes whose output is consumed (public-api)
# stay on plain cargo.
cargo := env("RTK_CARGO", "cargo")

# Set up development environment (pre-commit hooks)
setup:
    ./scripts/setup-dev.sh

# Build all targets including tests
build:
    {{cargo}} build {{locked}} --tests

# Check formatting
fmt-check:
    cargo fmt --check

# Run clippy lints
# --all-targets because without it clippy compiles the library and the binary
# only: no test binary, no `#[cfg(test)]` module, and the test sources are
# where a guard's own logic lives. A gate that cannot see the guards is not a
# gate.
lint:
    {{cargo}} clippy {{locked}} --all-targets -- -D warnings

# Lint everything that is not Rust: spelling, TOML layout, Markdown structure
# and line length, and the GitHub workflows (actionlint runs shellcheck over
# each `run:` block). Its own recipe, not part of `check`: CI's `ci` job runs
# `check` on hosts that do not carry these tools, and the `lint-text` job runs
# this in the nix shell, at the versions shell.nix pins.
lint-text: lint-typos lint-taplo lint-markdown lint-actions lint-shell

lint-typos:
    typos

# Files come from git: taplo's own globbing ignores .git/info/exclude.
lint-taplo:
    git ls-files -z --cached --others --exclude-standard -- '*.toml' \
        | xargs -0 taplo format --check

# Files come from git, not markdownlint's own globbing, which ignores
# .git/info/exclude and so linted local working dirs such as .scratch/.
lint-markdown:
    git ls-files -z --cached --others --exclude-standard -- '*.md' \
        | xargs -0 markdownlint-cli2

lint-actions:
    actionlint

# The shebang-less scripts run as `sh x.sh` carry `# shellcheck shell=sh`.
lint-shell:
    shellcheck scripts/*.sh

# Run cargo-deny checks (advisories, licenses, bans)
lint-deny:
    cargo deny check

# Fail on a dependency nothing uses.
machete:
    cargo machete

# Build documentation (warnings are errors), private items too, so a broken
# link in internal docs fails as one in the public docs does.
doc:
    RUSTDOCFLAGS="-D warnings" cargo doc {{locked}} --no-deps
    RUSTDOCFLAGS="-D warnings" cargo doc {{locked}} --no-deps --document-private-items

# Type-check and lint the non-host Unix targets, catching platform type
# differences (rlim_t is i64 on FreeBSD, u64 elsewhere), libc constants a
# platform lacks (bionic has no AT_EACCESS), and lints on code `cfg`-gated to
# one OS (the cast lints in each `thread_count::count`), which host clippy never
# sees. Clippy needs only the target's std (rustup-installable); OpenBSD is
# tier-3 without one, so CI's OpenBSD smoke remains the backstop there.
#
# --all-targets because the test helpers and the shipped example also reach for
# platform items; -D warnings because a deprecated stub is a warning, and the
# stubs are what a best-effort target resolves to.
#
# "Any other Unix" is not checkable as a class — `x86_64-pc-solaris` does not
# compile, because `nix` gates `Flock` and `sys::resource` away there. illumos
# stands in for the tier: it is a Unix the table does not list, so it exercises
# every fallback branch, and it has a rustup std to check against.
check-cross:
    rustup target add x86_64-unknown-linux-gnu x86_64-unknown-freebsd x86_64-unknown-netbsd aarch64-linux-android x86_64-linux-android x86_64-unknown-illumos
    {{cargo}} clippy {{locked}} --all-targets --target x86_64-unknown-linux-gnu -- -D warnings
    {{cargo}} clippy {{locked}} --all-targets --target x86_64-unknown-freebsd -- -D warnings
    {{cargo}} clippy {{locked}} --all-targets --target x86_64-unknown-netbsd -- -D warnings
    {{cargo}} clippy {{locked}} --all-targets --target aarch64-linux-android -- -D warnings
    {{cargo}} clippy {{locked}} --all-targets --target x86_64-linux-android -- -D warnings
    {{cargo}} clippy {{locked}} --all-targets --target x86_64-unknown-illumos -- -D warnings

# Lowest rustc that must be able to *resolve* the dev-dependency graph: the
# rust OpenBSD ships via `pkg_add rust` (Tier 3, no rustup), which the openbsd
# smoke job runs `cargo test --lib` under. Bump when OpenBSD packages a newer
# rust.
openbsd_rust := "1.90"

# Lowest rustc that must be able to *compile* the dev-dependency graph: the
# base image of the privileged container tier, which runs
# `cargo build --locked --tests` and so builds every dev-dependency. It is a
# release-gating tier, so a dev-dep landing between this and `openbsd_rust`
# would pass the cheap guard below and break the expensive one. Headroom is
# zero today: heapless declares exactly this. `docker-test` passes it to the
# Dockerfile's `FROM`, so the image cannot build on another version.
docker_rust := "1.87"

# Fail if a resolved dependency declares a rust-version too high for the
# toolchains CI must satisfy. Two floors, because the failure modes differ:
#
#   runtime deps (normal + build) — must fit this crate's MSRV, or consumers
#       on that MSRV cannot build blivet at all.
#   dev-dependencies — need only fit the oldest rustc that builds or runs our
#       test suite, which is the lower of {{openbsd_rust}} and {{docker_rust}}.
#       Over-declaring is common (heapless declares 1.87 yet compiles on 1.85),
#       so holding dev-deps to the crate MSRV would reject working graphs.
#
# Cargo is not a backstop for either: the toolchain the msrv job pins (1.85)
# predates the resolver diagnostic and silently compiled serial_test 4.x
# (rust-version 1.93.1), a dev-dependency at the time — only OpenBSD's 1.90
# cargo, which does enforce, caught it. Reading metadata directly holds on
# every toolchain.
msrv-check:
    #!/usr/bin/env bash
    set -euo pipefail
    msrv=$(cargo metadata --format-version 1 --no-deps \
        | jq -r '.packages[] | select(.name == "blivet") | .rust_version')
    [ -n "$msrv" ] && [ "$msrv" != "null" ] || { echo "no rust-version in Cargo.toml"; exit 1; }
    # `rust-version` may be spelled with or without a patch component, and
    # `sort -V` orders 1.85 before 1.85.0 — so a dep that exactly MEETS the
    # floor would be reported as exceeding it. Pad both to three parts first.
    pad() { awk -F. '{ printf "%d.%d.%d\n", $1, ($2 == "" ? 0 : $2), ($3 == "" ? 0 : $3) }' <<<"$1"; }
    # The dev floor is whichever of the two test toolchains is older.
    if [ "$(printf '%s\n%s\n' "$(pad {{openbsd_rust}})" "$(pad {{docker_rust}})" \
        | sort -V | head -1)" = "$(pad {{docker_rust}})" ]; then
        dev_floor={{docker_rust}}
    else
        dev_floor={{openbsd_rust}}
    fi
    runtime=$(cargo tree -e normal,build --prefix none {{locked}} \
        | awk 'NF >= 2 { sub(/^v/, "", $2); print $1 "@" $2 }' | sort -u)
    offenders=$(cargo metadata --format-version 1 {{locked}} \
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

# A non-Unix target must fail with exactly one diagnostic: the `compile_error!`
# in `src/lib.rs` naming the target. Everything else in the crate is gated on
# `cfg(unix)` to keep it that way, and this notices when a new item arrives
# without that gate.
#
# What it catches is name resolution — an ungated `use` or `mod` reaching a
# Unix-only path, which is the wall of `nix` errors this replaced. It cannot
# catch an ungated function *body*: rustc stops after resolution when that
# phase already failed, so a body's type errors are never reached to be
# counted. Parses compiler output, so it stays on plain cargo.
check-non-unix:
    #!/usr/bin/env bash
    set -euo pipefail
    rustup target add wasm32-unknown-unknown
    # --color=never, not merely unset: CI exports CARGO_TERM_COLOR=always, and
    # a coloured diagnostic puts an ANSI reset between "error" and its colon,
    # which no pattern matching plain text will find.
    out=$(cargo check {{locked}} --target wasm32-unknown-unknown \
        --message-format=short --color=never 2>&1 || true)
    # `--message-format=short` writes diagnostics as `file:line:col: error: ...`,
    # so match the marker anywhere; awk always exits 0, unlike a grep that finds
    # nothing. The trailing "could not compile" summary is not a diagnostic.
    errors=$(printf '%s\n' "$out" | awk '/error(\[[A-Z0-9]+\])?: / && !/could not compile/ { n++ } END { print n + 0 }')
    if [ "$errors" -ne 1 ]; then
        echo "expected exactly 1 error on a non-Unix target, got $errors:"
        printf '%s\n' "$out"
        echo "gate the new item on cfg(unix) so the compile_error stands alone"
        exit 1
    fi
    echo "non-Unix target fails with exactly one diagnostic"

# Type-check the library the way a consumer who wants no CLI gets it.
#
# `cli` is on by default, so every other recipe here compiles clap and none of
# them would notice the library itself growing a dependency on it. Without this
# the feature is a claim in the manifest that nothing ever compiles.
#
# --all-targets: the integration tests reach the CLI through Cargo's
# CARGO_BIN_EXE_daemonize, and a binary skipped for unmet required-features is
# the case that would break them.
#
# Compiling without the feature does not show clap is gone: an unconditional
# clap compiles fine. So the recipe also asks cargo for the resolved graph —
# what a consumer builds, not how the manifest is worded — and fails if clap is
# in it. Plain cargo there, since its output is parsed.
check-no-default-features:
    #!/usr/bin/env bash
    set -euo pipefail
    RUSTFLAGS="-D warnings" {{cargo}} check --no-default-features --all-targets {{locked}}
    graph=$(cargo tree {{locked}} -p blivet --no-default-features -e normal --prefix none)
    if grep -q '^clap ' <<<"$graph"; then
        echo "the library without its cli feature still builds clap" >&2
        exit 1
    fi

# Run all static checks
check: fmt-check lint lint-deny machete doc msrv-check check-cross check-non-unix check-no-default-features

# Run tests (excludes ignored root/Linux tests)
#
# Under nextest, on the gate profile: it kills a hung test after a bound where
# the plain harness would wait forever, and giving each test its own process
# contains anything that changes process-wide state and slips past
# test_support::assert_isolated. The package and bionic tiers run the plain
# harness, so a test that breaks it still fails somewhere.
#
# nextest does not run doctests, so they run after it on the plain harness.
# They are compiled fresh by rustdoc every time and touch no process state, so
# the failure above cannot reach them.
#
# --profile gate: a hung test is killed, with a margin wide enough that a
# loaded machine does not kill a healthy one. See .config/nextest.toml.
test:
    RUSTFLAGS="-D warnings" {{cargo}} nextest run --profile gate {{locked}}
    RUSTFLAGS="-D warnings" {{cargo}} test {{locked}} --doc

# Mutation-test the whole crate: every mutant must make some test fail. Slow;
# run it before a release and when a change is wide. A survivor is code no
# test constrains — found by what the tests do, not how they are written.
mutants *args:
    {{just_executable()}} --justfile {{justfile()}} cargo-mutants {{args}}

# Mutation-test only the lines changed since `base`, so the cost follows the
# size of the change. Work not yet committed counts, new files included, so
# this runs before a commit as well as in CI. Root-only code needs
# `mutants-docker`: its tests skip here, so its mutants show as missed.
mutants-diff base="origin/main":
    #!/usr/bin/env bash
    set -euo pipefail
    diff=$(mktemp)
    trap 'rm -f "$diff"' EXIT
    {{just_executable()}} --justfile {{justfile()}} rust-diff {{base}} > "$diff"
    {{just_executable()}} --justfile {{justfile()}} cargo-mutants --in-diff "$diff"

# Mutation-test in the privileged container, as root with the ignored tests,
# so root-only code meets the tests that can kill its mutants. With `base`,
# only the lines changed since it, as `mutants-diff` selects them; without,
# the whole crate. `mutants.out` comes back to the host either way.
mutants-docker base="":
    #!/usr/bin/env bash
    set -euo pipefail
    diff=$(mktemp)
    name="blivet-mutants-$$"
    trap 'rm -f "$diff"; docker rm -f "$name" >/dev/null 2>&1 || true' EXIT
    image=$({{just_executable()}} --justfile {{justfile()}} docker-image \
        --build-arg RUST_VERSION={{docker_rust}} --target mutants)
    mode=""
    if [ -n "{{base}}" ]; then
        {{just_executable()}} --justfile {{justfile()}} rust-diff {{base}} > "$diff"
        mode="--in-diff"
    fi
    rc=0
    docker run -i --name "$name" --init --privileged "$image" \
        sh scripts/privileged-mutants.sh $mode < "$diff" || rc=$?
    rm -rf mutants.out
    docker cp "$name:/src/mutants.out" mutants.out || true
    exit "$rc"

# The Rust lines changed since `base`, as a diff on stdout, for cargo-mutants'
# `--in-diff`. Uncommitted and untracked files count.
[private]
rust-diff base:
    #!/usr/bin/env bash
    set -euo pipefail
    # Rust sources only: cargo-mutants mutates nothing else, and its diff parser
    # takes a removed line that starts with "-- " for a file header and panics.
    # Markdown has such lines; Rust source has none outside a string literal.
    git diff "$(git merge-base {{base}} HEAD)" -- '*.rs'
    # `git diff` leaves out files git does not track yet; add each as new.
    git ls-files -z --others --exclude-standard -- '*.rs' | while IFS= read -r -d '' f; do
        git diff --no-index -- /dev/null "$f" || true
    done

# cargo-mutants, a timed-out mutant counted as caught (scripts/cargo-mutants.sh).
[private]
cargo-mutants *args:
    sh scripts/cargo-mutants.sh {{args}}

# The build context both container tiers get, as a tar stream on stdout: the
# files git tracks, plus untracked files `.gitignore` does not exclude — what
# the working tree holds for the build, and nothing it marks as local state.
# `.gitignore` is the one list of what stays out; there is no `.dockerignore`
# to fall out of step with it. A tracked file deleted in the working tree is
# skipped, as it would be from a commit of the tree as it stands.
[private]
build-context:
    #!/usr/bin/env bash
    set -euo pipefail
    git ls-files -z --cached --others --exclude-standard \
        | while IFS= read -r -d '' f; do [ -e "$f" ] && printf '%s\0' "$f"; done \
        | tar --null -T - -cf -

# Build an image from `build-context` and print its ID. The image has no tag,
# so callers run it by ID: podman resolves a short tag to `localhost/` first,
# and an old image there would run instead. `--load` puts the image where
# `run` finds it under a buildx docker-container builder, which otherwise
# keeps it to itself.
[private]
docker-image *args:
    #!/usr/bin/env bash
    set -euo pipefail
    iid=$(mktemp)
    trap 'rm -f "$iid"' EXIT
    {{just_executable()}} --justfile {{justfile()}} build-context \
        | docker build --load --iidfile "$iid" {{args}} - >&2
    cat "$iid"

# Build and run Docker container for root + Linux-specific tests.
docker-test:
    #!/usr/bin/env bash
    set -euo pipefail
    image=$({{just_executable()}} --justfile {{justfile()}} docker-image \
        --build-arg RUST_VERSION={{docker_rust}} --target test)
    docker run --rm --init --privileged "$image"

# Run the library tests against bionic, Android's libc, in a Termux container.
# The platform is pinned to linux/amd64 so a developer on any architecture runs
# what CI runs; off an x86_64 host that means emulation, and it is slow.
termux-test:
    #!/usr/bin/env bash
    set -euo pipefail
    image=$({{just_executable()}} --justfile {{justfile()}} docker-image \
        --platform linux/amd64 -f Dockerfile.termux)
    docker run --rm --platform linux/amd64 --init "$image"

# Rewrite the machine-owned cells of README.md and docs/SPEC.md.
#
# Two facts in those documents are derived elsewhere and change when it does:
# the platforms the capability table grants, and the MSRV. `tests/docgen.rs`
# owns those cells and nothing else; the rest of both documents is hand-written
# and is copied through untouched. The check that they are current is an
# ordinary test, so `just test` already runs it.
docs-bless:
    __BLIVET_DOCS_BLESS=1 {{cargo}} test --test docgen -- --ignored

# Regenerate manpage from markdown source (requires pandoc).
# The @VERSION@ placeholder is filled from Cargo.toml's package version, so the
# man-page version is never hand-maintained.
manpage:
    @version=$(grep -E '^version = ' Cargo.toml | head -1 | sed -E 's/.*"(.*)".*/\1/'); \
    sed "s/@VERSION@/$version/" docs/daemonize.1.md | pandoc -f markdown -s -t man -o docs/daemonize.1

# Generate code coverage report (requires cargo-llvm-cov + cargo-nextest).
# Under nextest for the same reason `test` is, stated there, and on the same
# profile — through NEXTEST_PROFILE rather than --profile, which cargo-llvm-cov
# reads as a cargo build profile of its own. Instrumented tests are the
# slowest thing here, so the wide margin matters most.
coverage:
    NEXTEST_PROFILE=gate cargo llvm-cov nextest --html {{locked}}
    @echo "Coverage report: target/llvm-cov/html/index.html"

# ── Public API surface ──────────────────────────────────────
# cargo-public-api builds rustdoc JSON, which is nightly-only. The nightly is
# pinned because rustdoc's rendering changes across nightlies (e.g. io::Error
# moving from std to core paths), which would show up as false snapshot
# drift. Bump the pin deliberately and re-bless the snapshot in the same
# commit. cargo-public-api itself is pinned via shell.nix for the same
# reason.
public_api_nightly := "nightly-2026-07-10"

# ── Semver ──────────────────────────────────────────────────
# cargo-semver-checks reads rustdoc JSON, whose format changes across rustc
# releases, and the pinned version (nix/semver-checks.nix, shell.nix) reads
# no newer format than 1.89's: on 1.95 it fails with "unsupported rustdoc
# format v57". So it runs on this toolchain, which the MSRV (1.85) guarantees
# can build the crate. Bump both together.
semver_checks_toolchain := "1.89.0"

# Install the toolchain semver-checks runs on.
semver-checks-toolchain:
    rustup toolchain install {{semver_checks_toolchain}} --profile minimal

# Fail if the API change since the latest crates.io release needs a bigger
# version bump than Cargo.toml's version makes. The release workflow's
# prepare job runs this on the bump commit, before the tag is pushed.
semver-checks:
    RUSTUP_TOOLCHAIN={{semver_checks_toolchain}} cargo semver-checks check-release

# Install the pinned nightly used by the public-api recipes (used by CI).
public-api-toolchain:
    rustup toolchain install {{public_api_nightly}} --profile minimal

# Print the current public API surface (--simplified omits blanket/auto-trait
# impl noise, keeping the snapshot readable and stable across toolchains).
public-api:
    cargo +{{public_api_nightly}} public-api --simplified

# Regenerate the committed public API snapshot after an intended change.
public-api-bless:
    cargo +{{public_api_nightly}} public-api --simplified > public-api.txt

# Fail if the public API has drifted from the committed snapshot.
public-api-check:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo +{{public_api_nightly}} public-api --simplified | diff -u public-api.txt - \
        || { echo "public API drifted from public-api.txt — review, then run 'just public-api-bless'"; exit 1; }

# Test the crate as a consumer receives it
#
# `src/` ships and the rest of the repository does not, so a `#[cfg(test)]`
# guard in `src/` that reaches outside `Cargo.toml`'s include list passes in a
# checkout and fails for a consumer. That shipped once: a guard read the
# justfile, which is not packaged. This recipe is what catches that: it
# unpacks the crate as published and runs its tests there, where a read of a
# file the crate does not ship fails the way a consumer's would.
package-test:
    #!/usr/bin/env bash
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

# Run CI's Rust checks and tests, the fast tier (no Docker, no release checks)
ci: check test

# Agent-facing CI: same steps as `ci`, but routes the compile-heavy recipes
# (build/clippy/check/test) through rtk for token-compressed output. Prefer this
# over `ci` when an agent runs the suite. Same pass/fail semantics.
ci-rtk:
    RTK_CARGO="rtk cargo" just ci

# Run the full CI suite including both container tiers and the release checks
ci-full: check lint-text test package-test docker-test termux-test check-attribution test-release

# Tests the attribution pattern, then rejects agent attribution anywhere in
# history. Needs full history: the scan refuses a shallow clone.
check-attribution:
    sh scripts/test-agent-attribution.sh
    sh scripts/agent-attribution.sh history

# Bump the version from the commits since the last tag, commit it with the
# changelog, and tag it. Pushes and publishes nothing:
# .github/workflows/release.yml runs this once after a successful CI run on
# main, then checks the result (`cargo publish --dry-run` and
# `semver-checks`) and pushes and publishes it in later jobs. cocogitto
# reads cog.toml and calls
# `set-version` before its bump commit. When no commit since the last tag
# needs a release, this leaves HEAD alone and exits 0.
#
# Two cases where `cog bump --auto` alone is wrong, both pinned by
# `just test-release`:
# - Before 1.0.0 it bumps a breaking change by the commit's type, so `fix!`
#   gives a patch release and `refactor!` gives none. A breaking change must
#   bump the minor version.
# - With no tag it starts from 0.0.0 and would lower the Cargo.toml version.
#   The last tag must therefore match Cargo.toml before any bump.
release:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo_version=$(sed -nE '/^\[package\]/,/^\[/ s/^version = "(.*)"/\1/p' Cargo.toml)
    last_tag=$(git describe --tags --abbrev=0 --match 'v[0-9]*' 2>/dev/null || true)
    if [ "$last_tag" != "v${cargo_version}" ]; then
        echo "release: last tag '${last_tag:-none}' does not match Cargo.toml version ${cargo_version}" >&2
        echo "  hint: tag the commit that set this version as v${cargo_version}" >&2
        exit 1
    fi
    # A tag on HEAD itself, such as one set by hand, leaves nothing to
    # release. cog would read an empty range as the tagged commit alone.
    if [ -z "$(git rev-list "${last_tag}..HEAD")" ]; then
        echo "release: no commits since ${last_tag}"
        exit 0
    fi
    # Release only when the published crate changed: a range that touches
    # no packaged file releases nothing, whatever its commit types. Once a
    # packaged file changed, every commit type in the range counts toward
    # the bump. Files cargo generates for the package (such as
    # Cargo.toml.orig) do not exist here and are skipped. The list goes
    # into a variable first, so a failing `cargo package` stops the
    # recipe instead of leaving an empty list that matches every file.
    list=$(cargo package --list --allow-dirty --quiet)
    packaged=()
    while IFS= read -r f; do
        if [ -e "$f" ]; then packaged+=("$f"); fi
    done <<<"$list"
    if git diff --quiet "$last_tag" HEAD -- "${packaged[@]}"; then
        echo "release: no packaged file changed since ${last_tag}"
        exit 0
    fi
    # Ask cog which commits are breaking, so the bump and the commit check
    # share one parser: cog accepts `Fix!:`, which a hand-written pattern
    # missed. Its changelog marks each breaking commit, omitted types
    # included. Read it into a variable first: `cog changelog | grep -q`
    # under pipefail fails when grep exits early and cog dies of SIGPIPE.
    notes=$(cog changelog "${last_tag}..HEAD")
    if [ "${cargo_version%%.*}" = "0" ] && grep -qF '>BREAKING<' <<<"$notes"; then
        cog bump --minor
    else
        cog bump --auto
    fi

# Run `just release` against commit sequences in a scratch repository and
# check the tags it cuts, then the publish scripts against stubs.
test-release:
    ./scripts/test-release.sh

# Set the crate version: the `version` line of the [package] table only,
# then rebuild the man page, which prints it. `just test-release` checks
# that the bump rewrites exactly that line.
set-version version:
    sed -i.bak -E '/^\[package\]/,/^\[/ s/^version = ".*"/version = "{{version}}"/' Cargo.toml
    rm Cargo.toml.bak
    cargo update --workspace
    just manpage
