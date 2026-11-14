# 0008. Preserve inherited descriptors in Rust

Status: accepted. Supersedes the descriptor sweep policy in [ADR 0004].

[ADR 0004]: 0004-privileged-init-runs-inside-daemonize.md

## Context

A Rust program can hold a `File` across `daemonize()`. The descriptor sweep
closes the descriptor by number, leaving the `File` with a stale descriptor.
Dropping the `File` can abort the process or close another resource if the
kernel has reused the number. The thread-count check cannot establish whether
the caller holds any such values.

## Decision

`DaemonConfig` defaults `close_fds` to `false`. Both checked Rust entry points
reject `close_fds(true)` before changing process state. A Rust caller can
request the sweep through an unchecked entry point if it can account for
every descriptor the sweep closes. The CLI requests the sweep because it
controls the process and can account for the descriptors it owns.

## Consequences

Rust callers that relied on the old default must choose how to close their
descriptors. Callers that keep the sweep must uphold the unchecked entry
point's ownership contract. A requested sweep still precedes privileged
`init`, so descriptors opened in `init` survive it.
