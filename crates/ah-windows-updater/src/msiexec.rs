// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `msiexec` per scope, and what its exit code means
//! (bpp-windows-updater-question.md §3.7; specs/Packaging.md, "Windows
//! Updates": "It runs `msiexec` in the installation's own scope and
//! directory (`ALLUSERS=1 /passive` per machine, `MSIINSTALLPERUSER=1 /qn`
//! per user, `APPLICATIONFOLDER` always) and never runs elevated itself").
//!
//! A major upgrade finds the old product only in the same context, so both
//! the scope and the directory are passed: a per-user run over a per-machine
//! installation would add a second installation.
//! <https://learn.microsoft.com/windows/win32/msi/using-windows-installer-with-uac>
//! <https://learn.microsoft.com/windows/win32/msi/error-codes>

use crate::guard::MARKER;
use crate::paths::is_root;
use crate::status::HelperStatus;

/// The installation's Windows Installer context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// `MSIINSTALLCONTEXT_USERUNMANAGED`.
    User,
    /// `MSIINSTALLCONTEXT_MACHINE`.
    Machine,
}

impl Scope {
    /// The name `check --json` and the progress events report.
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::User => "user",
            Scope::Machine => "machine",
        }
    }
}

fn quoted(what: &str, value: &str) -> Result<String, String> {
    if value.is_empty() {
        return Err(format!("the {what} path is empty"));
    }
    // msiexec has no escape for a double quote inside a quoted value.
    if value.contains('"') || value.chars().any(char::is_control) {
        return Err(format!(
            "the {what} path {value:?} contains a double quote or a control character"
        ));
    }
    Ok(format!("\"{value}\""))
}

/// The arguments after `msiexec.exe` for an upgrade in `scope`:
///
/// - per user: `/i "<msi>" /qn /norestart /l*v "<log>" MSIINSTALLPERUSER=1 ALLUSERS=2 APPLICATIONFOLDER="<dir>"`
/// - per machine: `/i "<msi>" /passive /norestart /l*v "<log>" ALLUSERS=1 APPLICATIONFOLDER="<dir>"`
///
/// `/passive`, not `/qn`, per machine: Windows Installer asks for elevation,
/// and a silent run cannot show the prompt. The directory is passed without
/// a trailing `\` (inside quotes, `\"` would be ambiguous); a drive or share
/// root is refused.
pub fn msiexec_arguments(scope: Scope, msi: &str, log: &str, dir: &str) -> Result<String, String> {
    let dir_trimmed = dir.trim_end_matches('\\');
    if is_root(dir) || dir_trimmed.is_empty() {
        return Err(format!("the installation directory {dir:?} is a root"));
    }
    let msi = quoted("package", msi)?;
    let log = quoted("log", log)?;
    let dir = quoted("installation directory", dir_trimmed)?;
    Ok(match scope {
        Scope::User => format!(
            "/i {msi} /qn /norestart /l*v {log} MSIINSTALLPERUSER=1 ALLUSERS=2 APPLICATIONFOLDER={dir}"
        ),
        Scope::Machine => {
            format!("/i {msi} /passive /norestart /l*v {log} ALLUSERS=1 APPLICATIONFOLDER={dir}")
        }
    })
}

/// The full command line: the quoted absolute `msiexec.exe` path, then the
/// arguments.
pub fn msiexec_command_line(msiexec: &str, arguments: &str) -> Result<String, String> {
    Ok(format!("{} {arguments}", quoted("msiexec", msiexec)?))
}

/// What an `msiexec` run did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MsiexecOutcome {
    /// The helper's status: 0 when updated, 13 otherwise.
    pub status: HelperStatus,
    /// A restart finishes the update (3010).
    pub restart_required: bool,
    /// The message for the user; `None` for a plain success.
    pub reason: Option<String>,
}

/// Whether an `msiexec` log carries the package guard's line.
pub fn log_has_guard_marker(log: &str) -> bool {
    log.contains(MARKER)
}

/// Decodes an `msiexec` log: UTF-16 LE (with its BOM, or detected by the
/// zero high bytes of ASCII text) or else UTF-8/ANSI, lossily. Windows
/// Installer writes either, depending on the version and the `/l` options.
pub fn decode_log(bytes: &[u8]) -> String {
    let utf16 = if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        Some(rest)
    } else if bytes.len() >= 4 && bytes[1] == 0 && bytes[3] == 0 && bytes[0] != 0 {
        Some(bytes)
    } else {
        None
    };
    match utf16 {
        Some(b) => {
            let units: Vec<u16> =
                b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            String::from_utf16_lossy(&units)
        }
        None => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// Interprets `msiexec`'s exit code. `log` is the log's text when it could
/// be read (only consulted for 1603).
///
/// - 0: updated. 3010: updated, and a restart finishes it.
/// - 1602 or 1625: the prompt was declined (or policy forbids it): the update
///   is cancelled, and the old version is relaunched.
/// - 1618: another installation is running.
/// - 1603 with the guard's line in the log: Agent Harbor was running.
/// - Anything else: the code and the log path.
pub fn interpret_exit_code(code: u32, log: Option<&str>, log_path: &str) -> MsiexecOutcome {
    let failed = |reason: String| MsiexecOutcome {
        status: HelperStatus::MsiexecFailed,
        restart_required: false,
        reason: Some(reason),
    };
    match code {
        0 => MsiexecOutcome {
            status: HelperStatus::Done,
            restart_required: false,
            reason: None,
        },
        3010 => MsiexecOutcome {
            status: HelperStatus::Done,
            restart_required: true,
            reason: Some("Restart Windows to finish the update.".to_string()),
        },
        1602 | 1625 => failed(format!(
            "Update cancelled (msiexec exit code {code}). Nothing was installed."
        )),
        1618 => failed(
            "Another installation is in progress (msiexec exit code 1618): try again when it finishes. Nothing was installed."
                .to_string(),
        ),
        1603 if log.is_some_and(log_has_guard_marker) => failed(format!(
            "Agent Harbor was running, so Windows Installer refused the update (msiexec exit code 1603). Nothing was installed. The log is at {log_path}"
        )),
        _ => failed(format!(
            "msiexec failed with exit code {code}. The log is at {log_path}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_user_command_line() {
        assert_eq!(
            msiexec_arguments(
                Scope::User,
                "C:\\L\\Agent Harbor\\updates\\ab\\AgentHarbor-0.7.1-x64.msi",
                "C:\\L\\Agent Harbor\\update-logs\\x-msiexec.log",
                "C:\\L\\Programs\\Agent Harbor\\"
            )
            .unwrap(),
            "/i \"C:\\L\\Agent Harbor\\updates\\ab\\AgentHarbor-0.7.1-x64.msi\" /qn /norestart /l*v \"C:\\L\\Agent Harbor\\update-logs\\x-msiexec.log\" MSIINSTALLPERUSER=1 ALLUSERS=2 APPLICATIONFOLDER=\"C:\\L\\Programs\\Agent Harbor\""
        );
    }

    #[test]
    fn per_machine_command_line() {
        assert_eq!(
            msiexec_arguments(
                Scope::Machine,
                "C:\\m.msi",
                "C:\\m.log",
                "C:\\Program Files\\Agent Harbor"
            )
            .unwrap(),
            "/i \"C:\\m.msi\" /passive /norestart /l*v \"C:\\m.log\" ALLUSERS=1 APPLICATIONFOLDER=\"C:\\Program Files\\Agent Harbor\""
        );
        assert_eq!(
            msiexec_command_line("C:\\Windows\\System32\\msiexec.exe", "/i x").unwrap(),
            "\"C:\\Windows\\System32\\msiexec.exe\" /i x"
        );
    }

    #[test]
    fn unsafe_paths_are_refused() {
        assert!(msiexec_arguments(Scope::User, "C:\\a\".msi", "C:\\l", "C:\\d").is_err());
        assert!(msiexec_arguments(Scope::User, "C:\\a.msi", "C:\\l\"", "C:\\d").is_err());
        assert!(msiexec_arguments(Scope::User, "C:\\a.msi", "C:\\l", "C:\\d\" /x \"").is_err());
        assert!(msiexec_arguments(Scope::User, "C:\\a\n.msi", "C:\\l", "C:\\d").is_err());
        assert!(msiexec_arguments(Scope::User, "", "C:\\l", "C:\\d").is_err());
        assert!(msiexec_arguments(Scope::User, "C:\\a.msi", "C:\\l", "C:\\").is_err());
        assert!(msiexec_arguments(Scope::User, "C:\\a.msi", "C:\\l", "").is_err());
        assert!(msiexec_command_line("C:\\\"x", "").is_err());
    }

    #[test]
    fn exit_codes() {
        let ok = interpret_exit_code(0, None, "L");
        assert_eq!(
            (ok.status, ok.restart_required, ok.reason),
            (HelperStatus::Done, false, None)
        );
        let r = interpret_exit_code(3010, None, "L");
        assert_eq!((r.status, r.restart_required), (HelperStatus::Done, true));
        for code in [1602, 1625] {
            let c = interpret_exit_code(code, None, "L");
            assert_eq!(c.status, HelperStatus::MsiexecFailed);
            assert_eq!(
                c.reason.unwrap(),
                format!("Update cancelled (msiexec exit code {code}). Nothing was installed.")
            );
        }
        assert_eq!(
            interpret_exit_code(1618, None, "L").reason.unwrap(),
            "Another installation is in progress (msiexec exit code 1618): try again when it finishes. Nothing was installed."
        );
    }

    #[test]
    fn exit_code_1603_depends_on_the_guard_marker() {
        let with = interpret_exit_code(
            1603,
            Some(
                "MSI (s) ...\r\nAhRefuseWhileRunning: running from the installation directory: C:\\AH\\ah.exe (PID 4)\r\n",
            ),
            "C:\\x.log",
        );
        assert_eq!(with.status, HelperStatus::MsiexecFailed);
        assert_eq!(
            with.reason.unwrap(),
            "Agent Harbor was running, so Windows Installer refused the update (msiexec exit code 1603). Nothing was installed. The log is at C:\\x.log"
        );
        for log in [None, Some("MSI (s) ... Return value 3.")] {
            assert_eq!(
                interpret_exit_code(1603, log, "C:\\x.log").reason.unwrap(),
                "msiexec failed with exit code 1603. The log is at C:\\x.log"
            );
        }
        assert_eq!(
            interpret_exit_code(1620, None, "C:\\x.log").reason.unwrap(),
            "msiexec failed with exit code 1620. The log is at C:\\x.log"
        );
    }

    #[test]
    fn logs_decode_in_either_encoding() {
        let text = "a\r\nAhRefuseWhileRunning: x\r\n";
        let mut utf16 = vec![0xFF, 0xFE];
        for u in text.encode_utf16() {
            utf16.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(decode_log(&utf16), text);
        assert_eq!(decode_log(&utf16[2..]), text);
        assert_eq!(decode_log(text.as_bytes()), text);
        assert!(log_has_guard_marker(&decode_log(&utf16)));
        assert_eq!(decode_log(b""), "");
    }
}
