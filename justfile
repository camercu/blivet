# Adjust for mutually exclusive or OS-specific features.
features := "--all-features"

# List available recipes.
default:
    @just --list

# Auto-format all workspace crates.
fmt:
    cargo fmt --all

# Git exports these to hooks, and no recipe tool should inherit them:
# cargo-deny updates its advisory db with `git -C <db> fetch` and
# `reset --hard FETCH_HEAD`, and -C does not override GIT_DIR. Inside a
# hook (a submodule's pre-push, say) that reset this repo to its origin,
# dropping unpushed commits.
unexport GIT_DIR
unexport GIT_WORK_TREE
unexport GIT_INDEX_FILE

# Environment variable: set CARGO_LOCKED=--locked in CI for reproducibility.
# Scripts under scripts/ read CARGO_LOCKED and RTK_CARGO from the
# environment themselves.
locked := env("CARGO_LOCKED", "")

# cargo driver. Defaults to plain `cargo`; set RTK_CARGO="rtk cargo" (see the
# `ci-rtk` target) to route the compile-heavy recipes through rtk for
# token-compressed output. Only used where rtk both compresses the subcommand
# and the output is for reading — recipes whose output is consumed (public-api)
# stay on plain cargo.
cargo := env("RTK_CARGO", "cargo")

# Lowest rustc that must be able to *resolve* the dev-dependency graph: the
# rust OpenBSD ships via `pkg_add rust` (Tier 3, no rustup), which the openbsd
# smoke job runs `cargo test --lib` under. Bump when OpenBSD packages a newer
# rust.
openbsd_rust := "1.90"

# Lowest rustc that must be able to *compile* the dev-dependency graph: the
# base image of the privileged container tier, which runs
# `cargo build --locked --tests` and so builds every dev-dependency. It is a
# release-gating tier, so a dev-dep landing between this and `openbsd_rust`
# would pass the cheap guard (`msrv-check`) and break the expensive one.
# Headroom is zero today: heapless declares exactly this. `docker-test`
# passes it to the Dockerfile's `FROM`, so the image cannot build on another
# version.
docker_rust := "1.87"

# cargo-public-api builds rustdoc JSON, which is nightly-only. The nightly is
# pinned because rustdoc's rendering changes across nightlies (e.g. io::Error
# moving from std to core paths), which would show up as false snapshot
# drift. Bump the pin deliberately and re-bless the snapshot in the same
# commit. cargo-public-api itself is pinned via shell.nix for the same
# reason.
public_api_nightly := "nightly-2026-07-10"

# cargo-semver-checks reads rustdoc JSON, whose format changes across rustc
# releases, and the pinned version (nix/semver-checks.nix, shell.nix) reads
# no newer format than 1.89's: on 1.95 it fails with "unsupported rustdoc
# format v57". So it runs on this toolchain, which the MSRV (1.85) guarantees
# can build the crate. Bump both together.
semver_checks_toolchain := "1.89.0"

# Set up the development environment (pre-commit hooks).
[group('setup')]
setup:
    ./scripts/setup-dev.sh

# Build all targets including tests.
[group('build')]
build:
    {{cargo}} build {{locked}} --tests

# Build docs, private items too, with warnings denied.
[group('build')]
doc *args:
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace {{features}} {{locked}} {{args}} --no-deps
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace {{features}} {{locked}} {{args}} --no-deps --document-private-items

# Requires pandoc. @VERSION@ is filled from Cargo.toml's package version.
#
# Regenerate the man page from its Markdown source.
[group('build')]
manpage:
    @version=$(grep -E '^version = ' Cargo.toml | head -1 | sed -E 's/.*"(.*)".*/\1/'); \
    sed "s/@VERSION@/$version/" docs/daemonize.1.md | pandoc -f markdown -s -t man -o docs/daemonize.1

# `tests/docgen.rs` owns the derived cells (granted platforms, MSRV); the rest
# of both documents is hand-written. `just test` checks they are current.
#
# Rewrite the machine-owned cells of README.md and docs/SPEC.md.
[group('build')]
docs-bless:
    __BLIVET_DOCS_BLESS=1 {{cargo}} test --test docgen -- --ignored

# Check Rust formatting.
[group('lint')]
fmt-check:
    cargo fmt --all -- --check

# --all-targets: without it clippy never compiles the test sources, which is
# where a guard's own logic lives.
#
# Run clippy over every target with warnings denied.
[group('lint')]
lint *args:
    {{cargo}} clippy --workspace --all-targets {{features}} {{locked}} {{args}} -- -D warnings

# Not part of `check`: CI's `ci` job runs `check` on hosts without these
# tools; the `lint-text` job runs this in the nix shell at shell.nix's pins.
#
# Lint everything that is not Rust: spelling, TOML, Markdown, workflows, shell.
[group('lint')]
lint-text: lint-typos lint-taplo lint-markdown lint-actions lint-shell

# Check spelling with typos.
[group('lint')]
lint-typos:
    typos

# Files come from git: taplo's own globbing ignores .git/info/exclude.
#
# Check TOML formatting with taplo.
[group('lint')]
lint-taplo:
    git ls-files -z --cached --others --exclude-standard -- '*.toml' \
        | xargs -0 taplo format --check

# Files come from git: markdownlint's own globbing ignores .git/info/exclude
# and so linted local working dirs such as .scratch/.
#
# Lint Markdown structure and line length.
[group('lint')]
lint-markdown:
    git ls-files -z --cached --others --exclude-standard -- '*.md' \
        | xargs -0 markdownlint-cli2

# Lint GitHub workflows, shellcheck over each `run:` block included.
[group('lint')]
lint-actions:
    actionlint

# The shebang-less scripts run as `sh x.sh` carry `# shellcheck shell=sh`.
#
# Run shellcheck over scripts/.
[group('lint')]
lint-shell:
    shellcheck scripts/*.sh

# Check advisories, licenses, and bans with cargo-deny.
[group('lint')]
lint-deny:
    cargo deny check

# Fail on a dependency nothing uses.
[group('lint')]
machete:
    cargo machete

# Run all static checks.
[group('check')]
check: fmt-check lint test lint-deny machete doc msrv-check check-cross check-non-unix check-no-default-features

# Fail if a dependency's rust-version exceeds the supported rustc floors.
[group('check')]
msrv-check:
    ./scripts/msrv-check.sh {{openbsd_rust}} {{docker_rust}}

# Lint the non-host Unix targets (Linux, BSDs, Android, illumos).
[group('check')]
check-cross:
    ./scripts/check-cross.sh

# Check a non-Unix target fails with only the crate's compile_error!.
[group('check')]
check-non-unix:
    ./scripts/check-non-unix.sh

# Check the library without its `cli` feature, and that clap is gone.
[group('check')]
check-no-default-features:
    ./scripts/check-no-default-features.sh

# Under nextest on the gate profile (.config/nextest.toml): it kills a hung
# test after a bound where the plain harness would wait forever, and each
# test's own process contains anything that changes process-wide state and
# slips past test_support::assert_isolated. The package and bionic tiers run
# the plain harness, so a test that breaks it still fails somewhere.
# nextest does not run doctests, so they run after it on the plain harness;
# rustdoc compiles them fresh and they touch no process state.
#
# Run tests (excludes ignored root/Linux tests).
[group('test')]
test *args:
    RUSTFLAGS="-D warnings" {{cargo}} nextest run --workspace {{features}} --profile gate {{locked}} {{args}}
    RUSTFLAGS="-D warnings" {{cargo}} test --workspace {{features}} {{locked}} {{args}} --doc

# Test the crate as unpacked from its published package.
[group('test')]
package-test:
    ./scripts/package-test.sh

# Requires cargo-llvm-cov + cargo-nextest. Uses the gate profile like `test`,
# through NEXTEST_PROFILE, since cargo-llvm-cov reads --profile as a cargo
# build profile.
#
# Write an HTML coverage report.
[group('test')]
coverage:
    NEXTEST_PROFILE=gate cargo llvm-cov nextest --html {{locked}}
    @echo "Coverage report: target/llvm-cov/html/index.html"

# Run root and Linux-specific tests in the privileged container.
[group('docker')]
docker-test:
    image=$(./scripts/docker-image.sh --build-arg RUST_VERSION={{docker_rust}} --target test) && \
    docker run --rm --init --privileged "$image"

# Pinned to linux/amd64 so every developer runs what CI runs; off an x86_64
# host that means emulation, and it is slow.
#
# Run the library tests against bionic in a Termux container.
[group('docker')]
termux-test:
    image=$(./scripts/docker-image.sh --platform linux/amd64 -f Dockerfile.termux) && \
    docker run --rm --platform linux/amd64 --init "$image"

# Print a tar stream of the container build context.
[private]
build-context:
    ./scripts/build-context.sh

# Build an untagged image from the build context and print its ID.
[private]
docker-image *args:
    ./scripts/docker-image.sh {{args}}

# Slow; run it before a release and when a change is wide. A survivor is
# code no test constrains.
#
# Mutation-test the whole crate.
[group('mutants')]
mutants *args:
    sh scripts/cargo-mutants.sh {{args}}

# Root-only code needs `mutants-docker`: its tests skip here, so its mutants
# show as missed.
#
# Mutation-test Rust lines changed since `base`, uncommitted work included.
[group('mutants')]
mutants-diff base="origin/main":
    ./scripts/mutants-diff.sh '{{base}}'

# Mutation-test as root in the privileged container (whole crate, or since `base`).
[group('mutants')]
mutants-docker base="":
    ./scripts/mutants-docker.sh {{docker_rust}} '{{base}}'

# Print the Rust lines changed since `base` as a diff.
[private]
rust-diff base:
    ./scripts/rust-diff.sh '{{base}}'

# Run cargo-mutants, counting a timed-out mutant as caught.
[private]
cargo-mutants *args:
    sh scripts/cargo-mutants.sh {{args}}

# Install the pinned nightly the public-api recipes use.
[group('api')]
public-api-toolchain:
    rustup toolchain install {{public_api_nightly}} --profile minimal

# --simplified omits blanket and auto-trait impl noise, keeping the snapshot
# readable and stable across toolchains.
#
# Print the current public API surface.
[group('api')]
public-api:
    cargo +{{public_api_nightly}} public-api --simplified

# Regenerate the committed public API snapshot after an intended change.
[group('api')]
public-api-bless:
    cargo +{{public_api_nightly}} public-api --simplified > public-api.txt

# Fail if the public API has drifted from the committed snapshot.
[group('api')]
public-api-check:
    cargo +{{public_api_nightly}} public-api --simplified | diff -u public-api.txt - \
        || { echo "public API drifted from public-api.txt — review, then run 'just public-api-bless'"; exit 1; }

# Install the toolchain semver-checks runs on.
[group('api')]
semver-checks-toolchain:
    rustup toolchain install {{semver_checks_toolchain}} --profile minimal

# The release workflow's prepare job runs this on the bump commit, before
# the tag is pushed.
#
# Fail if the API change since the last release needs a bigger version bump.
[group('api')]
semver-checks:
    RUSTUP_TOOLCHAIN={{semver_checks_toolchain}} cargo semver-checks check-release

# Run CI's Rust checks and tests, the fast tier (no Docker, no release checks).
[group('ci')]
ci:
    CARGO_LOCKED=--locked {{just_executable()}} check

# Same pass/fail semantics as `ci`; prefer it when an agent runs the suite.
#
# Run `just ci` with cargo output compressed by rtk.
[group('ci')]
ci-rtk:
    RTK_CARGO="rtk cargo" just ci

# Run the full CI suite including both container tiers and the release checks.
[group('ci')]
ci-full: check lint-text package-test docker-test termux-test check-attribution test-release

# Needs full history: the scan refuses a shallow clone.
#
# Test the attribution pattern, then reject agent attribution in history.
[group('ci')]
check-attribution:
    sh scripts/test-agent-attribution.sh
    sh scripts/agent-attribution.sh history

# Bump, commit, and tag a release; pushes nothing.
[group('release')]
release:
    ./scripts/release.sh

# Check `just release` and the publish scripts in a scratch repo.
[group('release')]
test-release:
    ./scripts/test-release.sh

# `just test-release` checks that the bump rewrites exactly that line.
#
# Set the [package] version in Cargo.toml and rebuild the man page.
[group('release')]
set-version version:
    sed -i.bak -E '/^\[package\]/,/^\[/ s/^version = ".*"/version = "{{version}}"/' Cargo.toml
    rm Cargo.toml.bak
    cargo update --workspace
    just manpage
