//! Wire protocol for the notification channel.
//!
//! After the double fork, the grandchild (the daemon) writes to the channel;
//! the original parent reads it, and both exit. A message starts with an
//! **exit-code byte**:
//!
//! - `0x00 0x00` ([`SUCCESS`]) — the daemon is ready.
//! - `0x00 0x01` ([`EXEC_PENDING`]) — the daemon is about to `exec`. A
//!   successful `exec` closes the `O_CLOEXEC` write end, so EOF after this
//!   marker is reported as success. Process death after the marker also
//!   closes the channel. A failed exec that returns sends an error message.
//! - non-zero `code`, the message's length as two big-endian bytes, then the
//!   UTF-8 message — failure; the parent prints `message` to stderr and exits
//!   with `code` (R160).
//! - EOF with no marker — the daemon ended without notifying (a signal killed
//!   it, or it exited without dropping its context): failure (R150).
//!
//! Each two-byte message goes out in one `send`, so its second byte is already
//! there when the reader reads the first.
//!
//! Centralizing the byte layout here keeps the three writers (success, error,
//! drop-without-notify) and the single reader from drifting out of sync.

use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};

use crate::error::{DaemonizeError, Report, RestoreFailure};

/// The write end of the notification channel.
///
/// Owns the single act of writing one wire-protocol message (see the module
/// docs) and closing the channel. The channel is **one-shot**: each `signal_*`
/// method spends it, after which the write end is closed (the parent reads the
/// message, then EOF). Whether a launcher still waits is [`DaemonContext`]'s
/// launcher state to say, not this.
///
/// [`DaemonContext`]: crate::DaemonContext
///
/// The fd is held in an `Option` so the type can distinguish "already spoke on
/// the wire" (`None`) from "never spoke" (`Some`). Every consuming method takes
/// the fd out before writing; [`Drop`] uses the leftover `Some` as the signal
/// to fire the unnotified-failure safety net.
pub(crate) struct NotifyChannel(Option<OwnedFd>);

impl NotifyChannel {
    /// Wrap the write end of a notification channel.
    pub(crate) fn new(fd: OwnedFd) -> Self {
        NotifyChannel(Some(fd))
    }

    /// Borrow the underlying fd, e.g. to exempt it from
    /// [`close_inherited_fds`](crate::steps::close_inherited_fds).
    pub(crate) fn as_fd(&self) -> BorrowedFd<'_> {
        self.0
            .as_ref()
            .expect("notify pipe fd borrowed after it was consumed")
            .as_fd()
    }

    /// Close the write end without writing any message.
    ///
    /// The intermediate fork processes (the original parent and the first
    /// child) each inherit a copy of the write end but must stay silent — the
    /// grandchild daemon is the sole writer. Closing here takes the fd out so
    /// the [`Drop`] safety net does not fire a spurious failure.
    pub(crate) fn close(mut self) {
        drop(self.0.take());
    }

    /// Signal readiness: write [`SUCCESS`] and close the channel.
    ///
    /// # Errors
    ///
    /// Returns `io::Error` if writing to the channel fails.
    ///
    /// Spends the channel whether or not the write succeeds.
    #[must_use = "the parent process blocks until notified; ignoring this Result may leave it waiting"]
    pub(crate) fn signal_ready(&mut self) -> io::Result<()> {
        self.write_all(&SUCCESS)
    }

    /// Say the daemon is about to `exec`, keeping the channel open: a
    /// successful `exec` closes it (EOF reads as success), and a failed one
    /// reports its error through [`signal_error`](Self::signal_error).
    ///
    /// # Errors
    ///
    /// Returns `io::Error` if writing to the channel fails.
    pub(crate) fn signal_exec_pending(&mut self) -> io::Result<()> {
        let fd = self.0.as_ref().ok_or_else(spent)?;
        // Through the borrowed fd: a `dup` to get a `File` would need a free
        // descriptor, and a daemon at its limit must still be able to exec.
        ChannelWriter(fd.as_fd()).write_all(&EXEC_PENDING)
    }

    /// Signal a daemonization failure: write the error's exit-code byte and
    /// [report](DaemonizeError::report), then close the channel. If the write
    /// fails (the launcher is gone, or a failed send already spent the
    /// channel), the message goes to stderr instead, so it is not lost with
    /// the channel (R161). The process is aborting either way.
    pub(crate) fn signal_error(self, err: &DaemonizeError) {
        self.signal_error_also(err, &[], false);
    }

    /// As [`signal_error`](Self::signal_error), with `more` rollback
    /// failures after the ones `err` holds. If stderr already has the
    /// primary error, fallback prints only the rollback failures there.
    pub(crate) fn signal_error_also(
        mut self,
        err: &DaemonizeError,
        more: &[RestoreFailure],
        stderr_has_primary: bool,
    ) {
        let report = err.report_also(more);
        let bytes = encode(err.exit_code(), report.to_string().as_bytes());
        if self.write_all(&bytes).is_err() {
            if stderr_has_primary {
                for failure in err.rollback_failures().iter().chain(more) {
                    print_on_stderr(format_args!("rollback left {failure}"));
                }
            } else {
                print_on_stderr(report);
            }
        }
    }

    /// Signal that the daemon exited without ever calling
    /// [`notify_parent`](crate::DaemonContext::notify_parent), with what the
    /// rollback of its start could not put back. Best-effort.
    pub(crate) fn signal_unnotified(mut self, rollback_failures: &[RestoreFailure]) {
        let report = Report::new(&UNNOTIFIED_MSG, rollback_failures);
        let _ = self.write_all(&encode(UNNOTIFIED_CODE, report.to_string().as_bytes()));
    }

    /// Take the fd and write `bytes` through it, closing it. Fails without
    /// writing once the fd has been taken: nothing reached the launcher.
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        let fd = self.0.take().ok_or_else(spent)?;
        ChannelWriter(fd.as_fd()).write_all(bytes)
    }
}

/// The error for a write to a channel an earlier send already spent.
fn spent() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotConnected,
        "the notification channel is already spent",
    )
}

/// The notification channel: a connected `AF_UNIX` stream pair, returned as
/// `(launcher's end, daemon's end)` and made one-way, so the launcher cannot
/// write and the daemon cannot read (ADR 0006).
///
/// A socket pair rather than a pipe because a socket can be written with
/// `MSG_NOSIGNAL` (see [`ChannelWriter`]). Both ends are close-on-exec
/// (R107): from creation where `socketpair` takes `SOCK_CLOEXEC`, else by a
/// second step that a subprocess spawned on another thread in between can
/// beat. The caller moves the ends above stdio.
#[expect(unsafe_code, reason = "the channel operation requires raw socket FFI")]
#[expect(
    clippy::disallowed_methods,
    reason = "channel creation owns its socket pair before moving it above stdio"
)]
pub(crate) fn channel() -> io::Result<(OwnedFd, OwnedFd)> {
    #[cfg(blivet_sock_cloexec)]
    let kind = libc::SOCK_STREAM | libc::SOCK_CLOEXEC;
    #[cfg(not(blivet_sock_cloexec))]
    let kind = libc::SOCK_STREAM;
    let mut fds = [0; 2];
    // SAFETY: on success socketpair writes two new descriptors into `fds`.
    let ret = unsafe { libc::socketpair(libc::AF_UNIX, kind, 0, fds.as_mut_ptr()) };
    nix::errno::Errno::result(ret)?;
    // SAFETY: socketpair succeeded, so each descriptor is new, open, and
    // owned by nothing else.
    let [launcher, daemon] = fds.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
    #[cfg(not(blivet_sock_cloexec))]
    for end in [&launcher, &daemon] {
        use nix::fcntl::{FcntlArg, FdFlag, fcntl};
        fcntl(end, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
    }
    // In this order: macOS fails a shutdown with ENOTCONN once the peer has
    // shut down its writing side.
    shutdown(daemon.as_fd(), libc::SHUT_RD)?;
    shutdown(launcher.as_fd(), libc::SHUT_WR)?;
    Ok((launcher, daemon))
}

#[expect(unsafe_code, reason = "the channel operation requires raw socket FFI")]
fn shutdown(fd: BorrowedFd<'_>, how: libc::c_int) -> io::Result<()> {
    // SAFETY: `fd` is a live descriptor for the borrow's lifetime.
    let ret = unsafe { libc::shutdown(fd.as_raw_fd(), how) };
    nix::errno::Errno::result(ret)?;
    Ok(())
}

/// `Write` over the daemon's end of the channel, which it does not own, so
/// `write_all` brings its retry on `EINTR` and on a short write.
///
/// Sends with `MSG_NOSIGNAL`: a launcher that is gone makes the send fail with
/// `EPIPE` and raises no SIGPIPE, whatever disposition the caller kept (ADR
/// 0006). Every message the daemon sends goes through here.
struct ChannelWriter<'a>(BorrowedFd<'a>);

impl Write for ChannelWriter<'_> {
    #[expect(unsafe_code, reason = "the channel operation requires raw socket FFI")]
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // SAFETY: `buf` is valid for `buf.len()` bytes, and the descriptor
        // is live for the borrow's lifetime.
        let sent = unsafe {
            libc::send(
                self.0.as_raw_fd(),
                buf.as_ptr().cast(),
                buf.len(),
                libc::MSG_NOSIGNAL,
            )
        };
        // `send` returns -1 or the byte count, so a count is never negative.
        Ok(nix::errno::Errno::result(sent)?.unsigned_abs())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Print `message` on stderr, best-effort.
///
/// `eprintln!` panics when the write fails (a pipe nobody reads, a full
/// disk), and on a library error path that panic unwinds into the caller's
/// code, inside the daemon, instead of exiting with the error's code.
pub(crate) fn print_on_stderr(message: impl std::fmt::Display) {
    let _ = writeln!(io::stderr(), "{message}");
}

impl Drop for NotifyChannel {
    /// Safety net: a `NotifyChannel` still holding its fd at drop means the daemon
    /// process is going away without having reported an outcome — e.g. a panic
    /// unwound past the signalling seam. Report a failure that names the cause:
    /// a bare EOF already reads as failure (R150), but after the exec marker it
    /// reads as success, which would tell the parent that a crashed daemon
    /// started cleanly. The intended exits (`signal_*`, `close`) take the
    /// fd first, leaving this a no-op. Never panics, so it is safe during an
    /// unwind.
    fn drop(&mut self) {
        if self.0.is_some() {
            let _ = self.write_all(&unnotified_bytes());
        }
    }
}

/// Exit-code byte written when a [`DaemonContext`](crate::DaemonContext) is
/// dropped before the daemon signalled readiness.
const UNNOTIFIED_CODE: u8 = 1;

/// Message paired with [`UNNOTIFIED_CODE`].
const UNNOTIFIED_MSG: &str = "daemon exited without signaling readiness";

/// Message for a channel that closed with no message and no exec marker.
const EOF_UNNOTIFIED_MSG: &str = "daemon ended without signaling readiness (killed by a signal, or exited without dropping its DaemonContext)";

/// Readiness: the daemon is up.
pub(crate) const SUCCESS: [u8; 2] = [0x00, 0x00];

/// The daemon is about to `exec`. EOF after this is reported as success.
pub(crate) const EXEC_PENDING: [u8; 2] = [0x00, 0x01];

/// Encode a failure message: exit-code byte followed by the error's
/// [report](DaemonizeError::report).
///
/// [`exit_code`](crate::DaemonizeError::exit_code) is always non-zero, so the message
/// can never collide with the [`SUCCESS`] byte.
#[cfg(test)]
pub(crate) fn error_bytes(err: &DaemonizeError) -> Vec<u8> {
    encode(err.exit_code(), err.report().to_string().as_bytes())
}

/// Encode the "dropped without notifying the parent" failure message.
pub(crate) fn unnotified_bytes() -> Vec<u8> {
    encode(UNNOTIFIED_CODE, UNNOTIFIED_MSG.as_bytes())
}

/// A failure on the wire: the code byte, the message's length as two
/// big-endian bytes, then the message (R160). The length lets the launcher
/// stop at the message's end instead of waiting for EOF.
fn encode(code: u8, msg: &[u8]) -> Vec<u8> {
    let len = u16::try_from(msg.len()).unwrap_or(u16::MAX);
    let msg = &msg[..usize::from(len)];
    let mut buf = Vec::with_capacity(3 + msg.len());
    buf.push(code);
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(msg);
    buf
}

/// The decoded result of a message read from the notification channel.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Daemon is ready, or exec'd after the exec marker.
    Success,
    /// Daemon failed; report `message` to stderr and exit with `code`.
    Failure { code: i32, message: String },
}

/// Read the daemon's message from the channel and decode it.
///
/// Returns on [`SUCCESS`] without reading on. A process the daemon forked
/// before notifying holds a copy of the write end, so the channel reaches EOF
/// only when that process exits too: waiting for EOF would hold the launcher
/// until then. A failure reads only its length-framed message (R160), for the
/// same reason. After [`EXEC_PENDING`] the read waits for the exec: a
/// successful one closes the channel (EOF), a failed one sends its error.
pub(crate) fn read_outcome(pipe: &mut impl io::Read) -> Outcome {
    let code = match read_byte(pipe) {
        None => {
            return Outcome::Failure {
                code: UNNOTIFIED_CODE as i32,
                message: EOF_UNNOTIFIED_MSG.into(),
            };
        }
        // Only SUCCESS and EXEC_PENDING start with 0x00 (R159). The second
        // byte went out in the same send, so it is already here.
        Some(0x00) => match read_byte(pipe) {
            Some(second) if [0x00, second] == SUCCESS => return Outcome::Success,
            Some(second) if [0x00, second] == EXEC_PENDING => match read_byte(pipe) {
                // EOF after the marker is the protocol's success condition.
                None => return Outcome::Success,
                Some(0x00) => return malformed(&[0x00, second, 0x00]),
                Some(code) => code,
            },
            Some(second) => return malformed(&[0x00, second]),
            None => return malformed(&[0x00]),
        },
        Some(code) => code,
    };
    // An error message: its length, then that many bytes, and no further.
    let mut message = Vec::new();
    let _ = pipe.by_ref().take(2).read_to_end(&mut message);
    if let Ok(len) = <[u8; 2]>::try_from(message.as_slice()) {
        message.clear();
        let _ = pipe
            .by_ref()
            .take(u64::from(u16::from_be_bytes(len)))
            .read_to_end(&mut message);
    }
    Outcome::Failure {
        code: i32::from(code),
        message: String::from_utf8_lossy(&message).into_owned(),
    }
}

/// The failure for a message that starts as neither readiness nor an error.
fn malformed(header: &[u8]) -> Outcome {
    Outcome::Failure {
        code: UNNOTIFIED_CODE as i32,
        message: format!("daemon sent the launcher a malformed message: {header:02x?}"),
    }
}

/// One byte from the channel, or `None` at EOF or on an error. A read a signal
/// interrupts is retried (R158): `read` returns `EINTR` then, not data.
fn read_byte(pipe: &mut impl io::Read) -> Option<u8> {
    let mut byte = [0u8; 1];
    loop {
        match pipe.read(&mut byte) {
            Ok(1) => return Some(byte[0]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            _ => return None,
        }
    }
}

/// [`read_outcome`] over bytes already read, for tests.
#[cfg(test)]
pub(crate) fn decode(buf: &[u8]) -> Outcome {
    read_outcome(&mut &buf[..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;
    use crate::test_support::{make_pipe, read_pipe, writer_with_no_reader};

    #[test]
    fn signal_ready_writes_success_byte() {
        let (rd, wr) = make_pipe();
        NotifyChannel::new(wr).signal_ready().unwrap();
        assert_eq!(read_pipe(rd), SUCCESS);
    }

    #[test]
    fn signal_error_writes_protocol() {
        let (rd, wr) = make_pipe();
        let err: DaemonizeError = ErrorKind::ForkFailed("boom".into()).into();
        NotifyChannel::new(wr).signal_error(&err);
        assert_eq!(decode(&read_pipe(rd)), decode(&error_bytes(&err)));
    }

    #[test]
    fn signal_unnotified_writes_protocol() {
        let (rd, wr) = make_pipe();
        NotifyChannel::new(wr).signal_unnotified(&[]);
        assert_eq!(
            decode(&read_pipe(rd)),
            Outcome::Failure {
                code: UNNOTIFIED_CODE as i32,
                message: "daemon exited without signaling readiness".into(),
            }
        );
    }

    // Covers: R137
    #[test]
    fn drop_without_signal_reports_unnotified_failure() {
        // Safety net: a NotifyChannel that is dropped without any signal_* call
        // (e.g. a panic unwinding past the signalling seam) must report a
        // failure that names the cause, not leave a bare EOF.
        let (rd, wr) = make_pipe();
        drop(NotifyChannel::new(wr));
        assert_eq!(
            decode(&read_pipe(rd)),
            Outcome::Failure {
                code: UNNOTIFIED_CODE as i32,
                message: "daemon exited without signaling readiness".into(),
            }
        );
    }

    #[test]
    fn close_writes_nothing() {
        // The intermediate fork processes close their write-end copy silently;
        // the reader sees a bare EOF, not the Drop safety net's report.
        let (rd, wr) = make_pipe();
        NotifyChannel::new(wr).close();
        assert_eq!(read_pipe(rd), Vec::<u8>::new());
    }

    #[test]
    fn drop_with_closed_reader_does_not_panic() {
        if !crate::test_support::isolated() {
            return;
        }
        // The Drop safety net runs during unwinds; a failing channel write
        // there (reader already gone -> EPIPE) must stay silent, or the safety
        // net would turn one panic into an abort.
        let wr = writer_with_no_reader();
        drop(NotifyChannel::new(wr));
    }

    #[test]
    fn drop_after_signal_does_not_double_write() {
        let (rd, wr) = make_pipe();
        NotifyChannel::new(wr).signal_ready().unwrap();
        assert_eq!(read_pipe(rd), SUCCESS);
    }

    #[test]
    fn signal_ready_errors_on_closed_reader() {
        if !crate::test_support::isolated() {
            return;
        }
        let wr = writer_with_no_reader();
        let result = NotifyChannel::new(wr).signal_ready();
        assert!(result.is_err());
    }

    #[test]
    fn decode_success_byte() {
        assert_eq!(decode(&SUCCESS), Outcome::Success);
    }

    /// A channel that has delivered `.0` and whose write end another process
    /// still holds open, as one forked before `notify_parent` does: reading
    /// past the delivered bytes would block the launcher.
    struct StillOpen(std::collections::VecDeque<u8>);

    impl io::Read for StillOpen {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            assert!(
                !self.0.is_empty(),
                "read past the message: the launcher would block"
            );
            let n = buf.len().min(self.0.len());
            for slot in &mut buf[..n] {
                *slot = self.0.pop_front().unwrap();
            }
            Ok(n)
        }
    }

    /// A channel read that a signal interrupts before each byte, as a SIGCHLD
    /// arriving in the launcher would.
    struct Interrupted(std::collections::VecDeque<u8>, bool);

    impl io::Read for Interrupted {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.1 = !self.1;
            if self.1 {
                return Err(io::ErrorKind::Interrupted.into());
            }
            match self.0.pop_front() {
                Some(byte) => {
                    buf[0] = byte;
                    Ok(1)
                }
                None => Ok(0),
            }
        }
    }

    // Covers: R158
    #[test]
    fn read_outcome_retries_a_read_a_signal_interrupts() {
        let mut ready = Interrupted(SUCCESS.into_iter().collect(), false);
        assert_eq!(read_outcome(&mut ready), Outcome::Success);

        let err: DaemonizeError = ErrorKind::ForkFailed("boom".into()).into();
        let mut failed = Interrupted(error_bytes(&err).into_iter().collect(), false);
        assert_eq!(read_outcome(&mut failed), decode(&error_bytes(&err)));
    }

    /// A channel whose read fails for good, as on `EBADF`.
    struct Broken;

    impl io::Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::Other.into())
        }
    }

    // Covers: R158
    #[test]
    fn read_outcome_gives_up_on_a_read_error_other_than_eintr() {
        assert_eq!(read_outcome(&mut Broken), decode(&[]));
    }

    #[test]
    fn read_outcome_stops_at_the_success_byte() {
        let mut pipe = StillOpen(SUCCESS.into_iter().collect());
        assert_eq!(read_outcome(&mut pipe), Outcome::Success);
    }

    // Covers: R160
    #[test]
    fn read_outcome_stops_at_the_end_of_an_error_message() {
        let err: DaemonizeError = ErrorKind::ForkFailed("boom".into()).into();
        let mut pipe = StillOpen(error_bytes(&err).into_iter().collect());
        assert_eq!(
            read_outcome(&mut pipe),
            Outcome::Failure {
                code: err.exit_code() as i32,
                message: "fork failed: boom".into(),
            }
        );
    }

    // Covers: R160
    #[test]
    fn decode_takes_the_message_its_length_names() {
        let err: DaemonizeError = ErrorKind::ForkFailed("boom".into()).into();
        let mut bytes = error_bytes(&err);
        bytes.extend_from_slice(b" and more");
        assert_eq!(decode(&bytes), decode(&error_bytes(&err)));
    }

    // Covers: R160
    #[test]
    fn read_outcome_stops_at_the_end_of_an_exec_error() {
        let err: DaemonizeError = ErrorKind::ExecFailed("exec /x: E2BIG".into()).into();
        let mut bytes = EXEC_PENDING.to_vec();
        bytes.extend(error_bytes(&err));
        let mut pipe = StillOpen(bytes.into_iter().collect());
        assert_eq!(read_outcome(&mut pipe), decode(&error_bytes(&err)));
    }

    // Covers: R159
    #[test]
    fn a_malformed_header_is_a_failure_that_says_so() {
        for bytes in [
            &[0x00][..],
            &[0x00, 0x07][..],
            &[0x00, 0x07, b'x'][..],
            &[0x00, 0x01, 0x00][..],
        ] {
            match read_outcome(&mut &bytes[..]) {
                Outcome::Failure { code, message } => {
                    assert_eq!(code, UNNOTIFIED_CODE as i32, "{bytes:?}");
                    assert!(message.contains("malformed"), "{bytes:?}: {message}");
                }
                Outcome::Success => panic!("{bytes:?} read as readiness"),
            }
        }
    }

    // Covers: R150
    #[test]
    fn eof_without_the_exec_marker_is_failure() {
        assert_eq!(
            decode(&[]),
            Outcome::Failure {
                code: UNNOTIFIED_CODE as i32,
                message: EOF_UNNOTIFIED_MSG.into(),
            }
        );
    }

    // Covers: R150
    #[test]
    fn eof_after_the_exec_marker_is_success() {
        assert_eq!(read_outcome(&mut &EXEC_PENDING[..]), Outcome::Success);
    }

    // Covers: R150
    #[test]
    fn an_error_after_the_exec_marker_is_that_error() {
        let err: DaemonizeError = ErrorKind::ExecFailed("exec /x: E2BIG".into()).into();
        let mut bytes = EXEC_PENDING.to_vec();
        bytes.extend(error_bytes(&err));
        assert_eq!(read_outcome(&mut &bytes[..]), decode(&error_bytes(&err)));
    }

    // Covers: R150
    #[test]
    fn signal_exec_pending_leaves_the_pipe_open_for_an_exec_error() {
        let (rd, wr) = make_pipe();
        let err: DaemonizeError = ErrorKind::ProgramNotFound("exec /x: ENOENT".into()).into();
        let mut pipe = NotifyChannel::new(wr);
        pipe.signal_exec_pending().unwrap();
        pipe.signal_error(&err);
        assert_eq!(
            read_outcome(&mut std::fs::File::from(rd)),
            decode(&error_bytes(&err))
        );
    }

    // Covers: R150
    /// A daemon at its descriptor limit must still be able to `exec`.
    #[test]
    fn the_exec_marker_needs_no_free_descriptor() {
        if !crate::test_support::isolated() {
            return;
        }
        let (rd, wr) = make_pipe();
        let mut pipe = NotifyChannel::new(wr);
        let held = crate::test_support::fill_fd_table(0);
        let written = pipe.signal_exec_pending();
        drop(held);
        written.unwrap();
        pipe.close();
        assert_eq!(read_pipe(rd), EXEC_PENDING);
    }

    // Covers: R161
    /// The launcher is gone and stderr is a pipe nobody reads (or a full
    /// disk): the report is lost, but a panic here would unwind into the
    /// caller's code inside the daemon instead of exiting.
    #[test]
    fn an_error_report_with_nowhere_to_go_does_not_panic() {
        if !crate::test_support::isolated() {
            return;
        }
        let wr = writer_with_no_reader();
        let err_wr = writer_with_no_reader();
        #[expect(clippy::disallowed_methods, reason = "the test's own process")]
        nix::unistd::dup2_stderr(err_wr).unwrap();

        let reported = std::panic::catch_unwind(|| {
            NotifyChannel::new(wr).signal_error(&ErrorKind::ForkFailed("boom".into()).into());
        });

        assert!(reported.is_ok());
    }

    // Covers: R165
    #[test]
    fn the_launcher_cannot_send_on_the_channel() {
        let (launcher, _daemon) = channel().unwrap();
        let sent = ChannelWriter(launcher.as_fd()).write(b"x");
        assert_eq!(
            sent.map_err(|e| e.kind()).err(),
            Some(io::ErrorKind::BrokenPipe)
        );
    }

    // Covers: R165
    /// A handler records any SIGPIPE, whichever thread the kernel delivers
    /// it to. A raised one arrives within microseconds; the wait only gives a
    /// regression time to show, so a correct send can never fail this test.
    #[test]
    #[expect(
        unsafe_code,
        reason = "the isolated test installs a SIGPIPE handler through unsafe sigaction"
    )]
    fn a_send_to_a_gone_launcher_raises_no_sigpipe() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static RAISED: AtomicBool = AtomicBool::new(false);
        extern "C" fn record(_: libc::c_int) {
            RAISED.store(true, Ordering::SeqCst);
        }
        if !crate::test_support::isolated() {
            return;
        }
        let (launcher, daemon) = channel().unwrap();
        drop(launcher);
        // SAFETY: the handler only stores to an atomic, which is
        // async-signal-safe.
        unsafe {
            libc::signal(
                libc::SIGPIPE,
                record as extern "C" fn(libc::c_int) as libc::sighandler_t,
            )
        };

        let sent = ChannelWriter(daemon.as_fd()).write(b"x");
        std::thread::sleep(std::time::Duration::from_millis(50));

        assert_eq!(
            (
                sent.map_err(|e| e.kind()).err(),
                RAISED.load(Ordering::SeqCst)
            ),
            (Some(io::ErrorKind::BrokenPipe), false)
        );
    }

    // Covers: R165
    #[test]
    #[expect(unsafe_code, reason = "the channel operation requires raw socket FFI")]
    fn the_daemon_cannot_receive_on_the_channel() {
        let (_launcher, daemon) = channel().unwrap();
        let mut byte = 0u8;
        // SAFETY: one writable byte; MSG_DONTWAIT so an open receive side
        // answers EAGAIN instead of blocking.
        let got = unsafe {
            libc::recv(
                daemon.as_raw_fd(),
                (&mut byte as *mut u8).cast(),
                1,
                libc::MSG_DONTWAIT,
            )
        };
        assert_eq!(got, 0, "the daemon's end still receives");
    }

    #[test]
    fn error_bytes_round_trip() {
        let err: DaemonizeError = ErrorKind::ForkFailed("boom".into()).into();
        let code = err.exit_code();
        assert_eq!(
            decode(&error_bytes(&err)),
            Outcome::Failure {
                code: code as i32,
                message: "fork failed: boom".into(),
            }
        );
    }

    #[test]
    fn application_zero_code_is_not_silently_success() {
        // A caller-chosen code of 0 would collide with the readiness header and be
        // decoded as readiness. exit_code() remaps it, so the encoded message
        // is still a real failure.
        let err: DaemonizeError = ErrorKind::application(0, "boom").into();
        match decode(&error_bytes(&err)) {
            Outcome::Failure { code, message } => {
                assert_ne!(code, 0);
                assert_eq!(message, "application error: boom");
            }
            Outcome::Success => panic!("a reported error was decoded as success"),
        }
    }

    #[test]
    fn unnotified_round_trip() {
        assert_eq!(
            decode(&unnotified_bytes()),
            Outcome::Failure {
                code: UNNOTIFIED_CODE as i32,
                message: "daemon exited without signaling readiness".into(),
            }
        );
    }
}
