//! What a start undoes when it fails (R164).

use super::{Ledger, OpenedFiles, Rollback};

/// What a failed sequence undoes (R164): each change in the [`Ledger`], in
/// the reverse of the order the steps made them, then the owners step 16
/// replaced, and last the lock (step 7). A half-done identity switch (step 17)
/// undoes itself. A panic in foreground mode, unwinding past the sequence,
/// rolls back as the guard drops, with nowhere to report; a daemon catches
/// its panic and rolls back as for an error (R166).
///
/// In foreground mode the process is the caller's, and it gets back the parts
/// that can be restored. In daemon mode the process exits on failure, so only
/// the tokens for files on disk hold anything. What cannot be restored is in
/// R164. Step 18 hands over the lock. In foreground mode it keeps every
/// change; in daemon mode the `DaemonContext` takes the guard, to roll back a
/// failure before readiness (R170).
///
/// The pidfile goes while the lock is still held: released first, the lock
/// would let a second instance in to write its pid into a file this one then
/// removes. [`Drop`] rolls the ledger back in its body, and `files`, the
/// lock among them, drops after the body.
pub(crate) struct AbortGuard {
    /// What the steps changed.
    pub(crate) ledger: Ledger,
    /// The files steps 7, 8 and 12 opened, the lock among them.
    pub(crate) files: OpenedFiles,
    /// Set by [`keep`](Self::keep): the start succeeded, and the drop that
    /// follows rolls back nothing, so it leaves stdout's buffer alone.
    kept: bool,
}

impl AbortGuard {
    /// Writes the primary error to a newly created stderr log before rollback
    /// can remove it as empty. Compare the live descriptor with the removal
    /// record so a redirected or shared stream keeps the correct file.
    /// Leaves SIGXFSZ ignored until exit, so an exhausted file-size limit
    /// cannot kill it before rollback. Both callers
    /// end the process after reporting the failure.
    pub(crate) fn log_start_error_before_exit(&self, err: &crate::DaemonizeError) -> bool {
        // Rollback also flushes stdout, even without a new stderr log.
        if crate::signals::ignore_sigxfsz_before_exit().is_err() {
            return false;
        }
        if crate::file_identity::raw_file_id(libc::STDERR_FILENO)
            .is_some_and(|id| self.ledger.created_log(id))
        {
            use std::io::Write;

            return writeln!(std::io::stderr().lock(), "{err}").is_ok();
        }
        false
    }

    /// Puts back what the steps changed and returns what it could not put
    /// back. The owners step 16 replaced go after the ledger: a file the
    /// ledger removed needs no owner, and a daemon switched to a user could
    /// not give it one.
    ///
    /// Flushes stdout first unless the start was kept: what init left in its
    /// buffer belongs in the log, decides whether the rollback keeps it, and
    /// is lost to a daemon's `_exit` otherwise. Not keyed on the ledger: a
    /// daemon's records only files, so it can fail with the ledger empty.
    pub(crate) fn roll_back(&mut self) -> Vec<crate::RestoreFailure> {
        if !self.kept {
            let _ = std::io::Write::flush(&mut std::io::stdout());
        }
        let mut failures = self.ledger.roll_back();
        failures.extend(self.files.give_owners_back());
        failures
    }

    /// Keeps every change: the ledger's, and the owners step 16 gave.
    pub(crate) fn keep(&mut self) {
        self.ledger.keep_all();
        self.files.keep_owners();
        self.kept = true;
    }

    /// Moves every change out to a new guard, which then answers for them.
    /// This one is left kept and empty, so its drop neither rolls back nor
    /// flushes.
    pub(crate) fn take(&mut self) -> Self {
        let left = Self {
            ledger: Ledger::new(self.ledger.rollback()),
            files: OpenedFiles::default(),
            kept: true,
        };
        std::mem::replace(self, left)
    }

    pub(crate) fn new(foreground: bool) -> Self {
        let rollback = if foreground {
            Rollback::PutBack
        } else {
            Rollback::Skip
        };
        Self {
            ledger: Ledger::new(rollback),
            files: OpenedFiles::default(),
            kept: false,
        }
    }
}

impl Drop for AbortGuard {
    fn drop(&mut self) {
        // Empty unless a foreground panic unwound past `run_post_fork`, or a
        // `DaemonContext` let go of a start it neither kept nor rolled back:
        // neither leaves an error to report the failures in. Here, not by
        // field order, so the pidfile goes before the lock whatever order
        // the fields are in.
        let _ = self.roll_back();
    }
}
