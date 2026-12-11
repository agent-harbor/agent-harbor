// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The package guard's decisions, shared by `ah_msi_guard.dll`
//! (`AhGuardPrepare`, `AhRefuseWhileRunning`) and the helper, which reads
//! the guard's line in an `msiexec` log.
//!
//! specs/Packaging.md, "Windows Updates": the guard fails an install,
//! upgrade or repair, killing nothing, while any process runs from the
//! installation directory; on a final uninstall (`REMOVE=ALL` without
//! `UPGRADINGPRODUCTCODE`) it runs in warning mode: it lists the processes,
//! asks with Continue and Cancel when there is a user interface, and a silent
//! uninstall logs the text and continues.

use crate::paths::{comparison_key, file_name, same_path};

/// The prefix of every log line the guard writes. The helper looks for it
/// in the `msiexec` log to recognise a refusal.
pub const MARKER: &str = "AhRefuseWhileRunning:";

/// The property the immediate action sets: the deferred action's name, so
/// Windows Installer hands it over as `CustomActionData`.
pub const DEFERRED_ACTION_NAME: &str = "AhRefuseWhileRunning";

/// Whether the guard refuses or warns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardMode {
    /// Install, upgrade, repair, modify, and the old product's removal
    /// inside an upgrade: fail while Agent Harbor runs.
    Refuse,
    /// A final uninstall: warn, and continue unless the user cancels.
    Warn,
}

impl GuardMode {
    fn token(self) -> &'static str {
        match self {
            GuardMode::Refuse => "refuse",
            GuardMode::Warn => "warn",
        }
    }
}

/// The mode, from the `REMOVE` and `UPGRADINGPRODUCTCODE` properties: warn
/// when `REMOVE` lists `ALL` (Windows Installer's "remove every feature";
/// `REMOVE` is a comma-separated feature list, and feature names are
/// case-sensitive) and `UPGRADINGPRODUCTCODE` is empty; refuse otherwise.
/// <https://learn.microsoft.com/windows/win32/msi/remove>
/// <https://learn.microsoft.com/windows/win32/msi/upgradingproductcode>
pub fn guard_mode(remove: &str, upgrading_product_code: &str) -> GuardMode {
    let removes_all = remove.split(',').any(|f| f.trim() == "ALL");
    if removes_all && upgrading_product_code.trim().is_empty() {
        GuardMode::Warn
    } else {
        GuardMode::Refuse
    }
}

/// What the deferred action receives: the mode and the directories to
/// watch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardData {
    pub mode: GuardMode,
    pub dirs: Vec<String>,
}

/// Serialises `CustomActionData`: the mode, then each directory,
/// tab-separated (a tab cannot occur in a Windows path). A directory that is
/// empty or holds a tab or a control character is refused.
pub fn serialize_guard_data(data: &GuardData) -> Result<String, String> {
    let mut out = data.mode.token().to_string();
    for d in &data.dirs {
        if d.trim().is_empty() {
            return Err("an empty directory cannot be watched".to_string());
        }
        if d.chars().any(char::is_control) {
            return Err(format!("the directory {d:?} contains a control character"));
        }
        out.push('\t');
        out.push_str(d);
    }
    Ok(out)
}

/// Parses `CustomActionData` written by [`serialize_guard_data`].
pub fn parse_guard_data(text: &str) -> Result<GuardData, String> {
    let mut fields = text.split('\t');
    let mode = match fields.next() {
        Some("refuse") => GuardMode::Refuse,
        Some("warn") => GuardMode::Warn,
        _ => return Err(format!("CustomActionData {text:?} names no mode")),
    };
    let mut dirs = Vec::new();
    for f in fields {
        if f.trim().is_empty() {
            return Err(format!(
                "CustomActionData {text:?} holds an empty directory"
            ));
        }
        dirs.push(f.to_string());
    }
    Ok(GuardData { mode, dirs })
}

/// The directories to watch: each non-empty candidate once (compared as
/// Windows paths), in the order given — `APPLICATIONFOLDER`, then the
/// `InstallLocation` of each product being upgraded, then the installed
/// product's own.
pub fn collect_dirs<I, S>(candidates: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut dirs: Vec<String> = Vec::new();
    for c in candidates {
        let c = c.as_ref().trim();
        if c.is_empty() || comparison_key(c).is_empty() {
            continue;
        }
        if !dirs.iter().any(|d| same_path(d, c)) {
            dirs.push(c.to_string());
        }
    }
    dirs
}

/// The product codes listed in `WIX_UPGRADE_DETECTED` (`;`-separated).
pub fn split_product_codes(list: &str) -> Vec<String> {
    list.split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// The `<names>` of the messages: the distinct image file names (compared
/// case-insensitively, the first spelling kept), sorted case-insensitively,
/// comma-separated.
pub fn format_process_names<S: AsRef<str>>(images: &[S]) -> String {
    let mut names: Vec<&str> = Vec::new();
    for i in images {
        let n = file_name(i.as_ref());
        if !n.is_empty() && !names.iter().any(|x| x.eq_ignore_ascii_case(n)) {
            names.push(n);
        }
    }
    names.sort_by_key(|n| n.to_lowercase());
    names.join(", ")
}

/// The refusal (install, upgrade, repair).
pub fn refuse_message(names: &str) -> String {
    format!(
        "Agent Harbor is running ({names}). Quit it, and finish or stop its sessions, then try again."
    )
}

/// The final uninstall's warning.
pub fn warn_message(names: &str) -> String {
    format!(
        "Agent Harbor is running ({names}). If you continue, its sessions keep running until they end or Windows restarts, Agent Harbor files they have not loaded yet are removed now, and the rest are removed at the next restart. Cancel, then quit Agent Harbor and finish or stop its sessions, to uninstall cleanly."
    )
}

/// A guard log line: the marker, then the text.
pub fn log_line(text: &str) -> String {
    format!("{MARKER} {text}")
}

/// The log line for one process found.
pub fn process_log_line(pid: u32, image: &str) -> String {
    log_line(&format!(
        "running from the installation directory: {image} (PID {pid})"
    ))
}

/// What the deferred action does once it has listed the processes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardAction {
    /// Nothing runs: succeed.
    Proceed,
    /// Show the refusal as an error and fail with 1603.
    Refuse(String),
    /// Ask with OK and Cancel; the answer decides.
    Warn(String),
}

/// The action for a mode and the images found running.
pub fn guard_action<S: AsRef<str>>(mode: GuardMode, images: &[S]) -> GuardAction {
    if images.is_empty() {
        return GuardAction::Proceed;
    }
    let names = format_process_names(images);
    match mode {
        GuardMode::Refuse => GuardAction::Refuse(refuse_message(&names)),
        GuardMode::Warn => GuardAction::Warn(warn_message(&names)),
    }
}

/// `ERROR_SUCCESS`.
pub const ERROR_SUCCESS: u32 = 0;
/// `ERROR_INSTALL_USEREXIT`: the user cancelled.
pub const ERROR_INSTALL_USEREXIT: u32 = 1602;
/// `ERROR_INSTALL_FAILURE`: fatal error, the install rolls back.
pub const ERROR_INSTALL_FAILURE: u32 = 1603;
/// `IDCANCEL`, as `MsiProcessMessage` returns it.
pub const IDCANCEL: i32 = 2;

/// The deferred action's result after the warning: Cancel ends the
/// uninstall (1602); OK, or 0 when there is no user interface (`/qn`),
/// continues; -1 (an error showing it) continues too, since warning mode
/// never blocks an uninstall.
/// <https://learn.microsoft.com/windows/win32/api/msiquery/nf-msiquery-msiprocessmessage>
pub fn warn_response_code(response: i32) -> u32 {
    if response == IDCANCEL {
        ERROR_INSTALL_USEREXIT
    } else {
        ERROR_SUCCESS
    }
}

/// The result when the guard itself fails: closed in refuse mode, open in
/// warning mode (an uninstall is never blocked by the guard's own error).
pub fn internal_error_code(mode: Option<GuardMode>) -> u32 {
    match mode {
        Some(GuardMode::Warn) => ERROR_SUCCESS,
        _ => ERROR_INSTALL_FAILURE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_matrix() {
        // (REMOVE, UPGRADINGPRODUCTCODE) → mode
        let cases = [
            ("", "", GuardMode::Refuse), // install, repair
            (
                "",
                "{11111111-1111-1111-1111-111111111111}",
                GuardMode::Refuse,
            ), // upgrade (new product)
            (
                "ALL",
                "{11111111-1111-1111-1111-111111111111}",
                GuardMode::Refuse,
            ), // old product's removal in an upgrade
            ("ALL", "", GuardMode::Warn), // final uninstall
            ("ALL", "  ", GuardMode::Warn),
            ("SomeFeature", "", GuardMode::Refuse), // modify
            ("SomeFeature,ALL", "", GuardMode::Warn),
            ("ALLFeatures", "", GuardMode::Refuse),
            ("all", "", GuardMode::Refuse),
        ];
        for (remove, upc, mode) in cases {
            assert_eq!(
                guard_mode(remove, upc),
                mode,
                "REMOVE={remove:?} UPGRADINGPRODUCTCODE={upc:?}"
            );
        }
    }

    #[test]
    fn custom_action_data_round_trips() {
        for data in [
            GuardData {
                mode: GuardMode::Refuse,
                dirs: vec!["C:\\Program Files\\Agent Harbor".into()],
            },
            GuardData {
                mode: GuardMode::Warn,
                dirs: vec!["C:\\A".into(), "D:\\B; with, punctuation=\"x\"".into()],
            },
            GuardData {
                mode: GuardMode::Warn,
                dirs: vec![],
            },
        ] {
            let s = serialize_guard_data(&data).unwrap();
            assert_eq!(parse_guard_data(&s).unwrap(), data);
        }
        assert_eq!(
            serialize_guard_data(&GuardData {
                mode: GuardMode::Refuse,
                dirs: vec!["C:\\A".into(), "C:\\B".into()]
            })
            .unwrap(),
            "refuse\tC:\\A\tC:\\B"
        );
    }

    #[test]
    fn custom_action_data_rejects_bad_input() {
        assert!(
            serialize_guard_data(&GuardData {
                mode: GuardMode::Refuse,
                dirs: vec!["".into()]
            })
            .is_err()
        );
        assert!(
            serialize_guard_data(&GuardData {
                mode: GuardMode::Refuse,
                dirs: vec!["C:\\a\tb".into()]
            })
            .is_err()
        );
        for bad in [
            "",
            "REFUSE\tC:\\A",
            "stop\tC:\\A",
            "refuse\t",
            "refuse\tC:\\A\t\tC:\\B",
            "warn\t  ",
        ] {
            assert!(parse_guard_data(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn dirs_are_collected_once_in_order() {
        assert_eq!(
            collect_dirs([
                "C:\\AH\\",
                "",
                "c:\\ah",
                "  ",
                "D:\\Old AH",
                "\\\\?\\D:\\old ah\\"
            ]),
            vec!["C:\\AH\\".to_string(), "D:\\Old AH".to_string()]
        );
        assert_eq!(
            split_product_codes("{A};{B}; ;"),
            vec!["{A}".to_string(), "{B}".to_string()]
        );
        assert!(split_product_codes("").is_empty());
    }

    #[test]
    fn names_are_distinct_sorted_and_comma_separated() {
        assert_eq!(
            format_process_names(&[
                "C:\\AH\\resources\\cli\\ah.exe",
                "C:\\AH\\Agent Harbor.exe",
                "C:\\AH\\Agent Harbor.exe",
                "C:\\AH\\resources\\cli\\AH.EXE",
                "C:\\AH\\resources\\cli\\llm-api-proxy.exe",
            ]),
            "Agent Harbor.exe, ah.exe, llm-api-proxy.exe"
        );
        assert_eq!(format_process_names::<&str>(&[]), "");
    }

    #[test]
    fn message_texts_are_the_specs() {
        assert_eq!(
            refuse_message("ah.exe"),
            "Agent Harbor is running (ah.exe). Quit it, and finish or stop its sessions, then try again."
        );
        assert_eq!(
            warn_message("Agent Harbor.exe, ah.exe"),
            "Agent Harbor is running (Agent Harbor.exe, ah.exe). If you continue, its sessions keep running until they end or Windows restarts, Agent Harbor files they have not loaded yet are removed now, and the rest are removed at the next restart. Cancel, then quit Agent Harbor and finish or stop its sessions, to uninstall cleanly."
        );
        assert_eq!(
            process_log_line(42, "C:\\AH\\ah.exe"),
            "AhRefuseWhileRunning: running from the installation directory: C:\\AH\\ah.exe (PID 42)"
        );
        assert!(log_line("continuing").starts_with(MARKER));
    }

    #[test]
    fn actions_and_result_codes() {
        assert_eq!(
            guard_action::<&str>(GuardMode::Refuse, &[]),
            GuardAction::Proceed
        );
        assert_eq!(
            guard_action::<&str>(GuardMode::Warn, &[]),
            GuardAction::Proceed
        );
        assert_eq!(
            guard_action(GuardMode::Refuse, &["C:\\AH\\ah.exe"]),
            GuardAction::Refuse(refuse_message("ah.exe"))
        );
        assert_eq!(
            guard_action(GuardMode::Warn, &["C:\\AH\\ah.exe"]),
            GuardAction::Warn(warn_message("ah.exe"))
        );
        assert_eq!(warn_response_code(IDCANCEL), 1602);
        assert_eq!(warn_response_code(1), 0); // IDOK
        assert_eq!(warn_response_code(0), 0); // no user interface
        assert_eq!(warn_response_code(-1), 0);
        assert_eq!(internal_error_code(Some(GuardMode::Refuse)), 1603);
        assert_eq!(internal_error_code(None), 1603);
        assert_eq!(internal_error_code(Some(GuardMode::Warn)), 0);
    }
}
