# The rustc floor the justfile's `docker_rust` names, passed in by
# `just docker-test`, so this tier and `msrv-check` read one number. No
# default: a build that does not pass it fails here instead of guessing.
ARG RUST_VERSION

# cargo-mutants for the `mutants` stage, built in a stage of its own so a source
# change does not rebuild it. Built from source: its releases carry no aarch64
# Linux binary. Pinned to the version the nixpkgs revision in nix/pinned.nix
# provides (shell.nix), as NEXTEST_VERSION below is. Bump both together.
FROM rust:${RUST_VERSION}-slim-bookworm AS cargo-mutants
ARG CARGO_MUTANTS_VERSION=26.0.0
RUN cargo install --locked cargo-mutants --version "${CARGO_MUTANTS_VERSION}"

FROM rust:${RUST_VERSION}-slim-bookworm AS test

# The base image sets RUST_VERSION to the exact preinstalled release.
# Keep that compiler selected after COPY brings in rust-toolchain.toml.
ENV RUSTUP_TOOLCHAIN=${RUST_VERSION}

# Install tools used by integration test helpers
RUN apt-get update && apt-get install -y --no-install-recommends \
    lsof procps curl ca-certificates \
    && rm -rf /var/lib/apt/lists/*

# The tier runs under nextest, which gives each test its own process: the tests
# that close std fds process-wide are exactly the ones this tier exists to run,
# and under a shared harness they corrupt its result pipe.
#
# Pinned, like the nixpkgs revision, the rustdoc nightly and cargo-public-api:
# an image rebuilt months apart otherwise runs a different harness than the one
# a result was recorded against. This is the version shell.nix carries, so a
# developer and the tier agree. Bump both together.
ARG NEXTEST_VERSION=0.9.116
RUN case "$(uname -m)" in \
      x86_64) arch=linux ;; \
      aarch64) arch=linux-arm ;; \
      *) echo "no nextest build for $(uname -m)" >&2; exit 1 ;; \
    esac; \
    curl -LsSf "https://get.nexte.st/${NEXTEST_VERSION}/${arch}" \
      | tar zxf - -C "$CARGO_HOME/bin"

# Create a non-root user and extra group for user/group-switching tests
RUN useradd --create-home --shell /bin/bash testuser \
    && groupadd testgroup \
    && groupadd testsupp && usermod -aG testsupp testuser

WORKDIR /src

# Cache dependencies by copying manifests first
COPY Cargo.toml Cargo.lock ./
# The stub crate's own fingerprint goes with the stub. Cargo decides a path
# crate is fresh by comparing mtimes, and COPY preserves the build context's,
# which are older than this layer — so leaving the fingerprint behind makes the
# real source look stale and the suite runs zero tests while reporting ok.
RUN mkdir src && echo '' > src/lib.rs && echo 'fn main() {}' > src/main.rs \
    && cargo build --locked --tests 2>/dev/null || true \
    && rm -rf src target/debug/.fingerprint/blivet-*

# Copy full source
COPY . .

# Check the selected compiler from the checkout before building the suite.
RUN rustc --version && test "$(rustc --version | cut -d ' ' -f 2)" = "$RUST_VERSION" \
    && cargo build --locked --tests

# One name, not a line of flags. The tier's preconditions — root, and every
# ignored test actually requested — are asserted inside it, next to the flags
# that satisfy them, so neither can be dropped while the other stays.
CMD ["sh", "scripts/privileged-test.sh"]

# `just mutants-docker`: the test image plus cargo-mutants, so mutants meet the
# root tests that kill them.
FROM test AS mutants
COPY --from=cargo-mutants /usr/local/cargo/bin/cargo-mutants /usr/local/cargo/bin/
CMD ["sh", "scripts/privileged-mutants.sh"]
