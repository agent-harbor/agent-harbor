// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The helper's exit statuses (bpp-windows-updater-question.md §3.7, "The
//! helper's own statuses"). The GUI reads them, so they never change.

/// An exit status of `ah-update-helper.exe`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperStatus {
    /// Done, or up to date.
    Done,
    /// Updates are turned off (`DISABLE_AUTOUPDATER`).
    Disabled,
    /// A verification refused the file (or the feed could not be used).
    Refused,
    /// Processes still run from the installation directory.
    StillRunning,
    /// `msiexec` failed; its code is in the result.
    MsiexecFailed,
    /// A network or disk failure.
    NetworkOrDisk,
    /// The command line was wrong, or the command is not available on this
    /// operating system.
    Usage,
}

impl HelperStatus {
    /// The process exit code.
    pub fn code(self) -> i32 {
        match self {
            HelperStatus::Done => 0,
            HelperStatus::Disabled => 10,
            HelperStatus::Refused => 11,
            HelperStatus::StillRunning => 12,
            HelperStatus::MsiexecFailed => 13,
            HelperStatus::NetworkOrDisk => 14,
            HelperStatus::Usage => 2,
        }
    }
}

/// An error that ends a command with a status and a reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub status: HelperStatus,
    pub reason: String,
}

impl Failure {
    pub fn new(status: HelperStatus, reason: impl Into<String>) -> Failure {
        Failure {
            status,
            reason: reason.into(),
        }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for Failure {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_table_is_pinned() {
        assert_eq!(HelperStatus::Done.code(), 0);
        assert_eq!(HelperStatus::Disabled.code(), 10);
        assert_eq!(HelperStatus::Refused.code(), 11);
        assert_eq!(HelperStatus::StillRunning.code(), 12);
        assert_eq!(HelperStatus::MsiexecFailed.code(), 13);
        assert_eq!(HelperStatus::NetworkOrDisk.code(), 14);
        assert_eq!(HelperStatus::Usage.code(), 2);
    }
}
