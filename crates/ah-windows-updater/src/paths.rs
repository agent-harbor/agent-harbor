// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows path comparison, on strings, so it is tested on every platform:
//! "is this the installation directory", "does this process run from it",
//! and where the helper's copies live.
//!
//! NTFS names compare case-insensitively (by upper-casing), `/` and `\` are
//! the same separator, a trailing separator does not change a directory, and
//! the `\\?\` prefix `QueryFullProcessImageNameW` may return names the same
//! file as the plain path.
//! <https://learn.microsoft.com/windows/win32/fileio/naming-a-file>

use crate::constants::{HELPER_EXE_NAME, LOCAL_APP_DATA_DIR};

/// A path in the one form used for comparison: `\` separators, no `\\?\`
/// prefix, no trailing separator, upper case.
pub fn comparison_key(path: &str) -> String {
    let p = path.replace('/', "\\");
    let p = if let Some(rest) = p.strip_prefix("\\\\?\\UNC\\") {
        format!("\\\\{rest}")
    } else if let Some(rest) = p.strip_prefix("\\\\?\\") {
        rest.to_string()
    } else {
        p
    };
    let p = p.trim_end_matches('\\');
    p.chars()
        .map(|c| {
            let mut up = c.to_uppercase();
            match (up.next(), up.next()) {
                (Some(u), None) => u,
                _ => c,
            }
        })
        .collect()
}

/// Whether two paths name the same file or directory.
pub fn same_path(a: &str, b: &str) -> bool {
    let (ka, kb) = (comparison_key(a), comparison_key(b));
    !ka.is_empty() && ka == kb
}

/// Whether `path` lies inside `dir` (at any depth, not `dir` itself), on a
/// separator boundary: `C:\App2\x.exe` is not under `C:\App`.
pub fn is_under(path: &str, dir: &str) -> bool {
    let d = comparison_key(dir);
    if d.is_empty() {
        return false;
    }
    let p = comparison_key(path);
    p.len() > d.len() + 1 && p.starts_with(&d) && p[d.len()..].starts_with('\\')
}

/// The last component of a path.
pub fn file_name(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['\\', '/']);
    match trimmed.rfind(['\\', '/']) {
        Some(i) => &trimmed[i + 1..],
        None => trimmed,
    }
}

/// The path without its last component, or `None` at a root.
pub fn parent(path: &str) -> Option<&str> {
    let trimmed = path.trim_end_matches(['\\', '/']);
    let i = trimmed.rfind(['\\', '/'])?;
    let p = &trimmed[..i];
    (!p.is_empty() && !p.ends_with(':')).then_some(p)
}

/// Whether a directory is a drive's root (`C:\`, `C:`) or a share's root,
/// which is never an installation directory.
pub fn is_root(dir: &str) -> bool {
    let k = comparison_key(dir);
    let b = k.as_bytes();
    (b.len() == 2 && b[1] == b':')
        || (k.starts_with("\\\\") && k[2..].split('\\').filter(|s| !s.is_empty()).count() <= 2)
}

/// The installation directory of a helper that runs as
/// `<dir>\resources\cli\ah-update-helper.exe`, or `None` when it runs from
/// anywhere else.
pub fn install_dir_from_helper(exe: &str) -> Option<String> {
    if !file_name(exe).eq_ignore_ascii_case(HELPER_EXE_NAME) {
        return None;
    }
    let cli = parent(exe)?;
    let resources = parent(cli)?;
    if !file_name(cli).eq_ignore_ascii_case("cli")
        || !file_name(resources).eq_ignore_ascii_case("resources")
    {
        return None;
    }
    parent(resources).map(|d| d.to_string())
}

/// `%LOCALAPPDATA%\Agent Harbor\updates`.
pub fn updates_root(local_app_data: &str) -> String {
    format!(
        "{}\\{LOCAL_APP_DATA_DIR}\\updates",
        local_app_data.trim_end_matches(['\\', '/'])
    )
}

/// `%LOCALAPPDATA%\Agent Harbor\update-logs`.
pub fn logs_root(local_app_data: &str) -> String {
    format!(
        "{}\\{LOCAL_APP_DATA_DIR}\\update-logs",
        local_app_data.trim_end_matches(['\\', '/'])
    )
}

/// Whether a name is a private directory's: 32 lower-case hex digits (128
/// random bits).
pub fn is_private_dir_name(name: &str) -> bool {
    name.len() == 32 && name.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The private directory the helper's image runs from, when it runs as
/// `%LOCALAPPDATA%\Agent Harbor\updates\<32 hex>\ah-update-helper.exe` — the
/// only place `apply` runs from (bpp-windows-updater-question.md §3.9).
pub fn staged_dir(image: &str, local_app_data: &str) -> Option<String> {
    if !file_name(image).eq_ignore_ascii_case(HELPER_EXE_NAME) {
        return None;
    }
    let dir = parent(image)?;
    let root = parent(dir)?;
    (is_private_dir_name(file_name(dir)) && same_path(root, &updates_root(local_app_data)))
        .then(|| dir.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_path_ignores_case_separators_prefix_and_trailing_slash() {
        assert!(same_path(
            "C:\\Program Files\\Agent Harbor",
            "c:\\program files\\agent harbor\\"
        ));
        assert!(same_path("C:/Apps/AH", "C:\\Apps\\AH"));
        assert!(same_path("\\\\?\\C:\\Apps\\AH", "C:\\Apps\\AH"));
        assert!(same_path(
            "\\\\?\\UNC\\srv\\share\\AH",
            "\\\\srv\\share\\AH"
        ));
        assert!(same_path("C:\\Ä", "C:\\ä"));
        assert!(!same_path("C:\\Apps\\AH", "C:\\Apps\\AH2"));
        assert!(!same_path("", ""));
    }

    #[test]
    fn is_under_respects_component_boundaries() {
        assert!(is_under("C:\\App\\x.exe", "C:\\App"));
        assert!(is_under("C:\\App\\sub\\x.exe", "C:\\App\\"));
        assert!(is_under("c:\\app\\X.EXE", "C:\\App"));
        assert!(is_under("\\\\?\\C:\\App\\x.exe", "C:\\App"));
        assert!(!is_under("C:\\App2\\x.exe", "C:\\App"));
        assert!(!is_under("C:\\App", "C:\\App"));
        assert!(!is_under("C:\\App\\", "C:\\App"));
        assert!(!is_under("C:\\Ap\\x.exe", "C:\\App"));
        assert!(!is_under("C:\\x.exe", ""));
        assert!(!is_under("D:\\App\\x.exe", "C:\\App"));
    }

    #[test]
    fn names_and_parents() {
        assert_eq!(file_name("C:\\a\\b.exe"), "b.exe");
        assert_eq!(file_name("C:\\a\\b\\"), "b");
        assert_eq!(file_name("b.exe"), "b.exe");
        assert_eq!(parent("C:\\a\\b.exe"), Some("C:\\a"));
        assert_eq!(parent("C:\\a"), None);
        assert_eq!(parent("a"), None);
    }

    #[test]
    fn roots() {
        assert!(is_root("C:\\"));
        assert!(is_root("c:"));
        assert!(is_root("\\\\srv\\share\\"));
        assert!(!is_root("C:\\Apps"));
        assert!(!is_root("\\\\srv\\share\\dir"));
    }

    #[test]
    fn the_install_dir_is_the_helpers_grandparents_parent() {
        assert_eq!(
            install_dir_from_helper("C:\\Users\\u\\AppData\\Local\\Programs\\Agent Harbor\\resources\\cli\\ah-update-helper.exe")
                .as_deref(),
            Some("C:\\Users\\u\\AppData\\Local\\Programs\\Agent Harbor")
        );
        assert_eq!(
            install_dir_from_helper("D:\\AH\\Resources\\CLI\\AH-UPDATE-HELPER.EXE").as_deref(),
            Some("D:\\AH")
        );
        assert_eq!(
            install_dir_from_helper("C:\\AH\\resources\\bin\\ah-update-helper.exe"),
            None
        );
        assert_eq!(
            install_dir_from_helper("C:\\AH\\x\\cli\\ah-update-helper.exe"),
            None
        );
        assert_eq!(
            install_dir_from_helper("C:\\resources\\cli\\ah-update-helper.exe"),
            None
        );
        assert_eq!(
            install_dir_from_helper("C:\\AH\\resources\\cli\\other.exe"),
            None
        );
    }

    #[test]
    fn staged_location() {
        let lad = "C:\\Users\\u\\AppData\\Local";
        let dir =
            "C:\\Users\\u\\AppData\\Local\\Agent Harbor\\updates\\0123456789abcdef0123456789abcdef";
        assert_eq!(
            staged_dir(&format!("{dir}\\ah-update-helper.exe"), lad).as_deref(),
            Some(dir)
        );
        assert_eq!(
            staged_dir(
                &format!("\\\\?\\{dir}\\ah-update-helper.exe"),
                &format!("{lad}\\")
            )
            .as_deref(),
            Some(format!("\\\\?\\{dir}").as_str())
        );
        for bad in [
            "C:\\Users\\u\\AppData\\Local\\Agent Harbor\\updates\\0123456789ABCDEF0123456789ABCDEF\\ah-update-helper.exe",
            "C:\\Users\\u\\AppData\\Local\\Agent Harbor\\updates\\0123\\ah-update-helper.exe",
            "C:\\Users\\u\\AppData\\Local\\Agent Harbor\\updates\\ah-update-helper.exe",
            "C:\\Users\\u\\AppData\\Local\\Agent Harbor\\updates\\0123456789abcdef0123456789abcdef\\x\\ah-update-helper.exe",
            "C:\\Users\\u\\AppData\\Local\\Agent Harbor\\updates\\0123456789abcdef0123456789abcdef\\other.exe",
            "C:\\Program Files\\Agent Harbor\\resources\\cli\\ah-update-helper.exe",
        ] {
            assert_eq!(staged_dir(bad, lad), None, "{bad}");
        }
    }

    #[test]
    fn roots_under_local_app_data() {
        assert_eq!(updates_root("C:\\L\\"), "C:\\L\\Agent Harbor\\updates");
        assert_eq!(logs_root("C:\\L"), "C:\\L\\Agent Harbor\\update-logs");
        assert!(is_private_dir_name("0123456789abcdef0123456789abcdef"));
        assert!(!is_private_dir_name("0123456789abcdef0123456789abcdeg"));
    }
}
