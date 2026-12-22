use std::ffi::{CString, OsStr, OsString};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;
use nix::unistd::{getegid, geteuid, getgid, getuid};

use blivet::{ChangedState, DaemonConfig, DaemonizeError, ErrorKind};

/// Run a program as a Unix daemon.
#[derive(Parser)]
#[command(
    name = "daemonize",
    version,
    trailing_var_arg = true,
    after_help = "Real and effective user IDs must match, as must group IDs.\n\
                  Installed by the `blivet` crate (`cargo install blivet`).\n\
                  Home: https://github.com/camercu/blivet"
)]
struct Args {
    /// Pidfile path
    #[arg(short = 'p', long = "pidfile")]
    pidfile: Option<PathBuf>,

    /// Working directory
    #[arg(short = 'c', long = "chdir")]
    chdir: Option<PathBuf>,

    /// Process umask (octal, e.g. 022)
    #[arg(short = 'm', long = "umask", value_parser = parse_octal_mode)]
    umask: Option<u32>,

    /// Redirect stdout to file (also sets stderr if --stderr is not given)
    #[arg(short = 'o', long = "stdout")]
    stdout: Option<PathBuf>,

    /// Redirect stderr to file [default: stdout path, .stdout→.stderr / .out→.err]
    #[arg(short = 'e', long = "stderr")]
    stderr: Option<PathBuf>,

    /// Append to stdout/stderr files
    #[arg(short = 'a', long = "append")]
    append: bool,

    /// Lockfile path [default: pidfile path, if set]
    #[arg(short = 'l', long = "lock")]
    lockfile: Option<PathBuf>,

    /// Do not lock the pidfile (allows multiple instances)
    #[arg(long = "no-lock", conflicts_with = "lockfile")]
    no_lock: bool,

    /// Set environment variable (name=value; a bare name sets the empty string)
    #[arg(short = 'E', long = "env")]
    env: Vec<String>,

    /// Run daemon as user (name or numeric UID)
    #[arg(short = 'u', long = "user")]
    user: Option<String>,

    /// Run daemon as group (name or numeric GID)
    #[arg(short = 'g', long = "group")]
    group: Option<String>,

    /// Stay in foreground (no fork)
    #[arg(short = 'f', long = "foreground")]
    foreground: bool,

    /// Diagnostic output: the settings before daemonizing, and every change a
    /// failed start left (not only files)
    #[arg(short = 'v', long = "verbose")]
    verbose: bool,

    /// Program to daemonize and its arguments
    #[arg(required = true, allow_hyphen_values = true)]
    program: Vec<OsString>,
}

fn parse_octal_mode(s: &str) -> Result<u32, String> {
    let bits = u32::from_str_radix(s, 8).map_err(|e| format!("invalid octal umask: {e}"))?;
    if bits & !0o7777 != 0 {
        return Err(format!("umask out of range (max 7777): {s}"));
    }
    Ok(bits)
}

fn parse_env_pair(s: &str) -> (String, String) {
    match s.find('=') {
        Some(pos) => (s[..pos].to_string(), s[pos + 1..].to_string()),
        None => (s.to_string(), String::new()),
    }
}

#[expect(
    clippy::disallowed_macros,
    reason = "the CLI owns its diagnostic output"
)]
fn main() -> ExitCode {
    // The caller chooses both the program and the files opened before -u or -g.
    if getuid() != geteuid() || getgid() != getegid() {
        let error = ErrorKind::PermissionDenied(
            "daemonize requires matching real and effective user and group IDs".into(),
        );
        let _ = writeln!(std::io::stderr().lock(), "{error}");
        return ExitCode::from(error.exit_code());
    }

    let args = Args::parse();

    let mut config = DaemonConfig::new();
    if let Some(ref p) = args.pidfile {
        config.pidfile(p);
    }
    if let Some(ref p) = args.chdir {
        config.chdir(p);
    }
    if let Some(m) = args.umask {
        config.umask(m);
    }
    if let Some(ref p) = args.stdout {
        config.stdout(p);
    }
    // Without --stderr, stderr follows --stdout (see `derive_stderr_path`).
    let stderr = args.stderr.as_ref().or(args.stdout.as_ref());
    let stderr = stderr.map(|p| {
        if args.stderr.is_some() {
            p.clone()
        } else {
            derive_stderr_path(p)
        }
    });
    if let Some(ref p) = stderr {
        config.stderr(p);
    }
    config.append(args.append);
    // The library derives the lockfile from the pidfile by default; only the
    // explicit path and the opt-out need forwarding.
    if args.no_lock {
        config.no_lockfile();
    } else if let Some(ref p) = args.lockfile {
        config.lockfile(p);
    }
    for env_str in &args.env {
        let (key, value) = parse_env_pair(env_str);
        config.env(key, value);
    }
    if let Some(ref u) = args.user {
        config.user(u);
    }
    if let Some(ref g) = args.group {
        config.group(g);
    }
    config.foreground(args.foreground).close_fds(true);

    // Before the daemon leaves the caller's directory.
    let program = resolve_program(&args.program[0]);
    let Program {
        path: program_path,
        argv0,
    } = match program {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(e.exit_code());
        }
    };

    if args.verbose {
        eprintln!("daemonize: program={}", program_path.to_string_lossy());
        if let Some(ref p) = args.pidfile {
            eprintln!("daemonize: pidfile={}", p.display());
        }
        // Display-only mirror of the library's lockfile derivation
        // (explicit path, else the pidfile, unless --no-lock).
        let lockfile = if args.no_lock {
            None
        } else {
            args.lockfile.as_ref().or(args.pidfile.as_ref())
        };
        if let Some(p) = lockfile {
            eprintln!("daemonize: lockfile={}", p.display());
        }
        if let Some(ref p) = args.chdir {
            eprintln!("daemonize: chdir={}", p.display());
        }
        if let Some(m) = args.umask {
            eprintln!("daemonize: umask={m:03o}");
        }
        if let Some(ref p) = args.stdout {
            eprintln!("daemonize: stdout={}", p.display());
        }
        if let Some(ref p) = stderr {
            eprintln!("daemonize: stderr={}", p.display());
        }
        if args.append {
            eprintln!("daemonize: append=true");
        }
        if let Some(ref u) = args.user {
            eprintln!("daemonize: user={u}");
        }
        if let Some(ref g) = args.group {
            eprintln!("daemonize: group={g}");
        }
        if args.foreground {
            eprintln!("daemonize: foreground=true");
        }
        for env_str in &args.env {
            eprintln!("daemonize: env={env_str}");
        }
    }

    // Daemonize, switching to the configured user and group before it returns
    // (and chowning the pidfile, lockfile, and logs to them first).
    // SAFETY: the CLI runs on its initial thread and owns no descriptors
    // outside stdio. It can sweep descriptors inherited from its launcher.

    let mut ctx = match unsafe { blivet::daemonize_unchecked(&config) } {
        Ok(ctx) => ctx,
        Err(e) => {
            eprintln!("{e}");
            for failure in e.rollback_failures() {
                if reported(failure.state(), args.verbose) {
                    eprintln!("rollback left {failure}");
                }
            }
            return ExitCode::from(e.exit_code());
        }
    };

    let c_program = CString::new(program_path.as_bytes()).unwrap_or_else(|_| {
        ctx.report_error(&ErrorKind::ExecFailed("program path contains null byte".into()).into());
    });
    let c_args: Vec<CString> = std::iter::once(&argv0)
        .chain(&args.program[1..])
        .map(|a| {
            CString::new(a.as_bytes()).unwrap_or_else(|_| {
                ctx.report_error(
                    &ErrorKind::ExecFailed(format!("argument contains null byte: {a:?}")).into(),
                );
            })
        })
        .collect();

    // Keeps the lock across the exec, restores the default SIGPIPE, and tells
    // the launcher an exec is pending; reports and exits if the exec fails.
    ctx.exec(&c_program, &c_args)
}

/// The program to exec, worked out before the daemon changes directory.
struct Program {
    /// What `execvp` runs: canonical for a path, a bare name for `PATH`.
    path: OsString,
    /// `argv[0]` (R111). Not the canonical path: a multi-call binary reached
    /// through a symlink picks its applet by the link's name. A relative path
    /// is made absolute, as the daemon runs from `/`.
    argv0: OsString,
}

fn resolve_program(program: &OsStr) -> Result<Program, DaemonizeError> {
    if !program.as_bytes().contains(&b'/') {
        // Bare name: execvp searches PATH at exec time. An absolute entry
        // means the same from the daemon's directory; a relative or empty
        // one resolves against that directory, `/` by default (R56).
        return Ok(Program {
            path: program.to_os_string(),
            argv0: program.to_os_string(),
        });
    }
    let not_found = |e: std::io::Error| {
        ErrorKind::ProgramNotFound(format!("cannot resolve {}: {e}", program.to_string_lossy()))
    };
    let canonical = std::fs::canonicalize(program).map_err(not_found)?;
    if nix::unistd::access(&canonical, nix::unistd::AccessFlags::X_OK).is_err() {
        return Err(
            ErrorKind::ProgramNotFound(format!("not executable: {}", canonical.display())).into(),
        );
    }
    Ok(Program {
        path: canonical.into_os_string(),
        argv0: std::path::absolute(program)
            .map_err(not_found)?
            .into_os_string(),
    })
}

/// Derive a stderr path from a stdout path.
///
/// If the stdout path has a `.stdout` extension, swaps it for `.stderr`.
/// If the stdout path has a `.out` extension, swaps it for `.err`.
/// Otherwise returns the path unchanged (stderr shares the same file).
fn derive_stderr_path(stdout: &Path) -> PathBuf {
    match stdout.extension() {
        Some(ext) if ext == "stdout" => stdout.with_extension("stderr"),
        Some(ext) if ext == "out" => stdout.with_extension("err"),
        _ => stdout.to_path_buf(),
    }
}

/// Whether the CLI prints a `rollback left` line for `state`. This process
/// exits on a failed start, so only what outlives it is worth a line, unless
/// asked for everything.
fn reported(state: ChangedState, verbose: bool) -> bool {
    verbose || state.outlives_process()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_left_on_disk_is_reported_without_verbose() {
        assert!(reported(ChangedState::Pidfile, false));
    }

    #[test]
    fn process_state_is_reported_only_when_verbose() {
        assert_eq!(
            (
                reported(ChangedState::WorkingDirectory, false),
                reported(ChangedState::WorkingDirectory, true)
            ),
            (false, true)
        );
    }

    /// daemonize(1)'s OPTIONS must list exactly the binary's flags, clap's
    /// own `--help` and `--version` among them.
    #[test]
    fn man_page_options_match_clap() {
        use clap::CommandFactory;

        let mut cmd = Args::command();
        // Adds the `--help` and `--version` clap generates.
        cmd.build();
        let mut clap_longs: Vec<String> = cmd
            .get_arguments()
            .filter_map(|a| a.get_long())
            .map(String::from)
            .collect();
        clap_longs.sort();

        const MAN: &str = include_str!("../docs/daemonize.1.md");
        let options = MAN
            .split("\n# OPTIONS\n")
            .nth(1)
            .expect("daemonize(1) has an OPTIONS section")
            .split("\n# ")
            .next()
            .unwrap();
        let mut man_longs: Vec<String> = options
            .lines()
            // An option's term line starts in column 0, e.g.
            // "**-p**, **--pidfile** *path*"; its description is indented, so
            // prose that mentions a flag does not match.
            .filter(|line| line.starts_with("**"))
            .filter_map(parse_long_flag)
            .collect();
        man_longs.sort();
        man_longs.dedup();

        assert_eq!(
            clap_longs, man_longs,
            "daemonize(1) OPTIONS are out of sync with the binary's flags"
        );
    }

    /// Extract the long-flag name from a man page term line like
    /// `**-p**, **--pidfile** *path*`.
    fn parse_long_flag(line: &str) -> Option<String> {
        let start = line.find("**--")? + 4;
        let name: String = line[start..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        (!name.is_empty()).then_some(name)
    }

    #[test]
    fn parse_long_flag_extracts_name() {
        assert_eq!(
            parse_long_flag("**-p**, **--pidfile** *path*").as_deref(),
            Some("pidfile")
        );
        assert_eq!(parse_long_flag("**--no-lock**").as_deref(), Some("no-lock"));
        assert_eq!(
            parse_long_flag("**-E**, **--env** *name*=*value*").as_deref(),
            Some("env")
        );
    }

    // --- parse_octal_mode ---

    #[test]
    fn parse_octal_mode_valid() {
        assert_eq!(parse_octal_mode("022").unwrap(), 0o022);
    }

    #[test]
    fn parse_octal_mode_zero() {
        assert_eq!(parse_octal_mode("000").unwrap(), 0);
    }

    #[test]
    fn parse_octal_mode_full() {
        assert_eq!(parse_octal_mode("7777").unwrap(), 0o7777);
    }

    #[test]
    fn parse_octal_mode_invalid() {
        assert!(parse_octal_mode("999").is_err());
        assert!(parse_octal_mode("abc").is_err());
        assert!(parse_octal_mode("").is_err());
    }

    #[test]
    fn parse_octal_mode_out_of_range() {
        // Valid octal but wider than the 12 permission bits.
        assert!(parse_octal_mode("10000").is_err());
    }

    // --- parse_env_pair ---

    #[test]
    fn parse_env_pair_key_value() {
        assert_eq!(parse_env_pair("FOO=bar"), ("FOO".into(), "bar".into()));
    }

    #[test]
    fn parse_env_pair_empty_value() {
        assert_eq!(parse_env_pair("FOO="), ("FOO".into(), String::new()));
    }

    #[test]
    fn parse_env_pair_no_equals() {
        assert_eq!(parse_env_pair("FOO"), ("FOO".into(), String::new()));
    }

    #[test]
    fn parse_env_pair_multiple_equals() {
        assert_eq!(
            parse_env_pair("FOO=bar=baz"),
            ("FOO".into(), "bar=baz".into())
        );
    }

    // --- derive_stderr_path ---

    #[test]
    fn derive_stderr_stdout_extension() {
        let result = derive_stderr_path(Path::new("/var/log/app.stdout"));
        assert_eq!(result, PathBuf::from("/var/log/app.stderr"));
    }

    #[test]
    fn derive_stderr_out_extension() {
        let result = derive_stderr_path(Path::new("/var/log/app.out"));
        assert_eq!(result, PathBuf::from("/var/log/app.err"));
    }

    #[test]
    fn derive_stderr_other_extension() {
        let result = derive_stderr_path(Path::new("/var/log/app.log"));
        assert_eq!(result, PathBuf::from("/var/log/app.log"));
    }

    #[test]
    fn derive_stderr_no_extension() {
        let result = derive_stderr_path(Path::new("/var/log/app"));
        assert_eq!(result, PathBuf::from("/var/log/app"));
    }
}
