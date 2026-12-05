// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Showing a notice when a link opened nothing
//! (`specs/Handling-AH-URL-Scheme.md` § Telemetry and Logging, "On
//! user-visible failures, show OS notification").
//!
//! Best effort: Linux uses `notify-send` (the freedesktop notification
//! service's client), macOS `osascript`'s `display notification`, Windows a
//! message box. When none can be shown the notice is only logged; a notice
//! never decides anything.

use crate::handoff::Notice;

/// The argument vector that shows `notice` on this system, or `None` when it
/// is shown without a command (Windows).
pub fn notice_command(notice: &Notice) -> Option<(String, Vec<String>)> {
    if cfg!(target_os = "macos") {
        // AppleScript string literals: backslash and quote escaped.
        let quote = |text: &str| format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""));
        Some((
            "osascript".to_string(),
            vec![
                "-e".to_string(),
                format!(
                    "display notification {} with title {}",
                    quote(notice.body),
                    quote(notice.title)
                ),
            ],
        ))
    } else if cfg!(windows) {
        None
    } else {
        Some((
            "notify-send".to_string(),
            vec![
                "--app-name=Agent Harbor".to_string(),
                notice.title.to_string(),
                notice.body.to_string(),
            ],
        ))
    }
}

/// Show `notice`; returns whether it was shown.
pub fn show(notice: &Notice) -> bool {
    #[cfg(windows)]
    {
        windows_message_box(notice)
    }
    #[cfg(not(windows))]
    {
        use std::process::{Command, Stdio};
        let Some((program, args)) = notice_command(notice) else {
            return false;
        };
        Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }
}

#[cfg(windows)]
fn windows_message_box(notice: &Notice) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_OK, MessageBoxW};
    let wide = |text: &str| text.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (title, body) = (wide(notice.title), wide(notice.body));
    // SAFETY: both strings are NUL-terminated UTF-16 that outlive the call;
    // a null owner window is allowed.
    let result = unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            body.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONINFORMATION,
        )
    };
    result != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn linux_names_the_app_and_passes_the_words_as_arguments() {
        let notice = Notice {
            title: "T \"q\"",
            body: "B; rm -rf /",
        };
        let (program, args) = notice_command(&notice).unwrap();
        assert_eq!(program, "notify-send");
        assert_eq!(args, ["--app-name=Agent Harbor", "T \"q\"", "B; rm -rf /"]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_escapes_the_applescript_strings() {
        let notice = Notice {
            title: "T \"q\"",
            body: "B \\ x",
        };
        let (_, args) = notice_command(&notice).unwrap();
        assert_eq!(
            args[1],
            "display notification \"B \\\\ x\" with title \"T \\\"q\\\"\""
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_shows_a_message_box_instead_of_a_command() {
        let notice = Notice {
            title: "T",
            body: "B",
        };
        assert!(notice_command(&notice).is_none());
    }
}
