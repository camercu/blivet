# 0009. Portable exec notification

Status: accepted. Related to [ADR 0006].

[ADR 0006]: 0006-the-notification-channel-cannot-raise-sigpipe.md

## Context

`DaemonContext::exec` sends an exec marker before calling `execvp`. The
launcher reads the notification channel closing after that marker as success.
A successful exec closes the channel through close-on-exec. If the daemon
dies between the marker and exec, process teardown closes the channel too.
The launcher cannot distinguish those events from EOF alone.

A consumer experiment paused the CLI at `execvp` entry and killed the daemon
before program replacement. The launcher exited 0, although the target never
ran and the pidfile remained.

## Decision

Keep the portable close-on-exec protocol and document its limitation. Defer
positive exec evidence from platform-specific kernel observers. Such an
observer needs its own lifecycle and synchronization before the daemon can
send the marker.

## Consequences

Exit 0 after the exec marker remains an indication of successful exec, with
the process-death ambiguity above. Reported exec errors still fail startup.
EOF before the marker still exits 1. Applications that require readiness
from the executed program need a separate readiness channel implemented by
that program.
