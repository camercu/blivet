% DAEMONIZE(1) blivet @VERSION@
%
% June 2026

# NAME

daemonize - run a program as a Unix daemon

# SYNOPSIS

**daemonize** [*OPTIONS*] **--** *program* [*args*...]

# DESCRIPTION

**daemonize** runs *program* as a Unix daemon, detaching it from the controlling
terminal via the standard double-fork method. The parent process waits for
the daemon to start successfully before exiting, so **daemonize** can be used
reliably in init scripts and process supervisors.

**daemonize** is the CLI binary shipped by the **blivet** crate — named for
the "impossible fork" optical illusion (a.k.a. the devil's tuning fork),
because daemons are created by forking.

The daemonization sequence:

1. Creates a notification pipe, then forks.
2. Calls **setsid**(2) to create a new session.
3. Forks a second time so the daemon cannot reacquire a controlling terminal.
4. Sets the umask, changes the working directory, and redirects stdin to
   */dev/null* (stdout/stderr too, unless in foreground mode).
5. Acquires the lock file and writes the PID file (if configured).
6. Resets all signal dispositions to **SIG_DFL** and clears the signal mask.
   SIGPIPE is deferred until step 11 so a broken notification pipe cannot
   kill the intervening steps.
7. Applies environment variables and redirects stdout/stderr to files
   (if configured).
8. Closes all inherited file descriptors (except the lock file).
9. Transfers ownership of pidfile, lockfile, and output files to the target
   user/group (if configured) via **fchown**(2).
10. Switches user and group (if configured) via **initgroups**(3),
    **setgid**(2), and **setuid**(2), in that order.
11. Restores the default SIGPIPE disposition and exec's *program*.

In foreground mode (**-f**), steps 1-3 are skipped: no fork or setsid occurs,
and the notification pipe is not created. Stdout and stderr are left inherited
unless explicitly redirected with **-o**/**-e**. All other steps still apply.

Program names and arguments need not be UTF-8. Values supplied with **--env**
must be UTF-8 text.

The parent exits 0 when the notification channel closes after the daemon
announces a pending exec. A successful exec normally closes the channel.
If the daemon is killed between the announcement and exec, the parent sees
the same close. A reported startup or exec failure exits with a non-zero
status and a diagnostic on stderr.

A failed start puts back what the steps changed: in foreground mode the
process state. In both modes it removes the PID file it wrote, and the
lock file and any still-empty output file it created; an output file
something wrote to stays, as it may say why the start failed. It gives
the files it chowned back their owners. For each file it could not
remove or give back its owner, and for an existing output file it
emptied, whose earlier content is lost, it prints one more line after the
diagnostic: **rollback left** *state* \[*path*\]**:** *reason*.
With **-v** it prints such a line for process state too.

When **-u** or **-g** is specified, ownership of the PID file, lock file, and
output files is transferred to the target user/group before privileges are
dropped, so the daemon can continue to write to them after the switch.

# OPTIONS

**-p**, **--pidfile** *path*
:   Write the daemon's PID to *path*. The path must be absolute.
    When **--lock** is not specified, the pidfile is also used as the
    lock file, providing single-instance enforcement by default.
    An existing *path* must name a regular file. Symlinks are refused.

**-c**, **--chdir** *path*
:   Change the daemon's working directory to *path* (default: **/**).
    The path must be absolute and refer to an existing directory.

**-m**, **--umask** *mode*
:   Set the daemon's file creation mask to *mode* (octal, e.g. **022**).
    Default: **000**.

**-o**, **--stdout** *path*
:   Redirect the daemon's stdout to *path*. The path must be absolute.
    When **--stderr** is not specified, stderr is also redirected: if *path*
    ends in **.stdout**, stderr goes to the same name with a **.stderr**
    extension; if *path* ends in **.out**, stderr goes to **.err**;
    otherwise both streams share the same file and one descriptor.

**-e**, **--stderr** *path*
:   Redirect the daemon's stderr to *path*. The path must be absolute.
    Defaults to the **--stdout** path (with **.stdout**→**.stderr** or
    **.out**→**.err** extension swap) when not specified.

**-a**, **--append**
:   Open stdout/stderr files in append mode instead of truncating them.

**-l**, **--lock** *path*
:   Acquire an exclusive lock on *path* using **flock**(2). Prevents
    multiple instances of the same daemon from running simultaneously.
    The lock file is held for the lifetime of the daemon process and
    survives across **exec**(3). The path must be absolute and the opened file
    must be a regular file. Defaults to the **--pidfile** path when not
    specified, so a pidfile alone is
    sufficient for single-instance enforcement. Use **--lock** with a
    different path to separate the lock file from the PID file.

**--no-lock**
:   Do not lock the pidfile: no lock file is created or acquired, so
    multiple instances may run with the same pidfile (later instances
    overwrite it). For deployments where a supervisor or service manager
    enforces single-instance. Conflicts with **--lock**.

**-E**, **--env** *name*=*value*
:   Set environment variable *name* to *value* in the daemon. May be
    specified multiple times. If *value* is omitted (no **=**), the
    variable is set to an empty string.

**-u**, **--user** *name*|*uid*
:   Run the daemon as *name* (or numeric *uid*). Calls **initgroups**(3),
    **setgid**(2), and **setuid**(2), and sets the **USER**, **HOME**,
    and **LOGNAME** environment variables. If a numeric string is given, it
    is treated as a UID. When **--group** is not specified, the user's
    primary group is used. Requires root privileges.

**-g**, **--group** *name*|*gid*
:   Run the daemon as group *name* (or numeric *gid*). Calls **setgid**(2)
    to set the effective group. If a numeric string is given, it is treated
    as a GID. May be combined with **-u** to set user and group independently.
    Requires root privileges.

**-f**, **--foreground**
:   Stay in the foreground instead of daemonizing. Skips the double-fork
    and **setsid**(2), but still applies all other setup steps (umask, chdir,
    signal reset, etc.). Stdout and stderr are left inherited (not
    redirected to */dev/null*) unless explicitly set with **-o**/**-e**.
    Useful for systemd, containers, and debugging.

**-v**, **--verbose**
:   Print diagnostic information to stderr before daemonizing, and after a
    failed start, a line for every change it could not put back.

**-h**, **--help**
:   Print a help message and exit.

**-V**, **--version**
:   Print version information and exit.

# EXIT STATUS

In foreground mode, an executed program supplies its own exit status.
The launcher uses these statuses, including categorized **sysexits.h** errors:

**0**
:   The notification channel closed after an exec marker.
    This normally means the program was executed. A daemon killed after
    the message and before exec can produce the same status.

**1**
:   The notification channel closed before the daemon sent the exec marker,
    or the notification was malformed.

**2**
:   Command-line usage error, such as a missing argument or conflicting flags.

**64** (EX_USAGE)
:   Configuration or validation error.

**66** (EX_NOINPUT)
:   Program not found or not executable — whether detected before
    daemonizing or at exec time (e.g. a missing or non-executable PATH
    command, or a missing script interpreter).

**67** (EX_NOUSER)
:   User or group not found.

**69** (EX_UNAVAILABLE)
:   Lock file held by another process.

**70** (EX_SOFTWARE)
:   Internal error: the daemon panicked before it reached the program.
    The panic text is printed.

**71** (EX_OSERR)
:   OS error: fork, setsid, or chdir failed; a required post-fork
    system call failed (opening */dev/null*, **sigaction**(2),
    **sigprocmask**(2), or **getrlimit**(2)); or exec failed for a
    reason other than a missing or non-executable program.

**73** (EX_CANTCREAT)
:   Cannot create lock file, PID file, or output file; or **chown**(2)
    of those files failed.

**77** (EX_NOPERM)
:   The real and effective user IDs or group IDs differ at launch, or
    permission was denied for a user or group switch.

# EXAMPLES

Run a program as a daemon with a PID file:

    daemonize -p /var/run/myapp.pid -- /usr/bin/myapp --config /etc/myapp.conf

Redirect output and run as a specific user (stderr mirrors stdout):

    daemonize -p /var/run/myapp.pid \
              -o /var/log/myapp/output.log \
              -a \
              -u myapp \
              -- /usr/bin/myapp

Split stdout and stderr using extension convention:

    daemonize -p /var/run/myapp.pid \
              -o /var/log/myapp/app.stdout \
              -- /usr/bin/myapp  # stderr goes to app.stderr

    daemonize -p /var/run/myapp.pid \
              -o /var/log/myapp/app.out \
              -- /usr/bin/myapp  # stderr goes to app.err

Prevent duplicate instances (pidfile acts as lock file by default):

    daemonize -p /var/run/myapp.pid -- /usr/bin/myapp

Use a separate lock file:

    daemonize -p /var/run/myapp.pid \
              -l /var/run/myapp.lock \
              -- /usr/bin/myapp

Run as a specific user and group:

    daemonize -u www-data -g www-data \
              -p /var/run/myapp.pid \
              -- /usr/bin/myapp

Run in foreground mode (useful for systemd or containers):

    daemonize --foreground -p /var/run/myapp.pid -- /usr/bin/myapp

Set environment variables and working directory:

    daemonize -c /srv/myapp \
              -E DATABASE_URL=postgres://localhost/myapp \
              -E RUST_LOG=info \
              -- /usr/bin/myapp

# NOTES

Do not install **daemonize** setuid or setgid. The caller controls the
program and the paths that **daemonize** opens before switching users.
At launch, each real ID must match its effective ID. This check also
applies to wrappers that change only one ID. To switch users, start
**daemonize** as root and use **-u**.

**daemonize** **exec**(3)s *program*, replacing the process image and resetting
all signal handlers to their default disposition. Consequently **daemonize**
cannot remove the PID file when the daemon is terminated by a signal (such as
the **SIGTERM** a service manager sends to stop it): the PID file outlives the
process. The supervised program — or the supervisor — is responsible for
removing the PID file on exit. A program that uses the **blivet** library
directly does not have this limitation, as it can install its own cleanup
handler before any **exec**(3).

When **-u** or **-g** is given, the ownership transfer (step 9) uses
**fchown**(2) on the descriptors steps 5 and 7 opened, so it reaches the
files those steps opened. A symlink planted before those opens still
redirects the open itself. Point these paths only at directories not
writable by untrusted users, so a planted symlink cannot redirect the
open, and then the chown, onto an arbitrary file.

# SEE ALSO

**daemon**(3), **fork**(2), **setsid**(2), **flock**(2), **sysexits**(3)

<!-- markdownlint-disable-file MD041 -- pandoc's title block comes first -->
