// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where an editor built on VS Code keeps its per-user state.
//!
//! VS Code and its forks (VS Code Insiders, Cursor, Windsurf, …) keep a
//! user's state in `<user data dir>/User`, whose place depends on the
//! platform and on the product's data folder name (`Code`, `Code - Insiders`,
//! `Cursor`): `~/Library/Application Support/<product>` on macOS,
//! `$XDG_CONFIG_HOME/<product>` (default `~/.config/<product>`) on Linux, and
//! `%APPDATA%\<product>` on Windows
//! (<https://code.visualstudio.com/docs/configure/settings#_settings-file-locations>).
//! A `--user-data-dir` or portable installation moves it elsewhere; those
//! are not searched.
//!
//! Readers of the editors' session stores (`crate::cursor_session`,
//! `crate::copilot_chat_session`) take their store directories from here.

use std::path::{Path, PathBuf};

/// The `User` directories of `product` under `home`, on every platform the
/// editor runs on (callers keep the existing ones). `env` looks a variable
/// up (`None` when it is unset or ignored); `XDG_CONFIG_HOME` and `APPDATA`
/// relocate the Linux and Windows directories.
pub fn user_dirs(home: &Path, env: &dyn Fn(&str) -> Option<String>, product: &str) -> Vec<PathBuf> {
    let set = |name: &str| env(name).filter(|value| !value.trim().is_empty()).map(PathBuf::from);
    let mut dirs = vec![
        home.join("Library/Application Support").join(product).join("User"),
        set("XDG_CONFIG_HOME")
            .unwrap_or_else(|| home.join(".config"))
            .join(product)
            .join("User"),
        set("APPDATA")
            .unwrap_or_else(|| home.join("AppData").join("Roaming"))
            .join(product)
            .join("User"),
    ];
    dirs.dedup();
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn user_dirs_cover_every_platform_and_honor_relocations() {
        let home = Path::new("/h");
        let none = |_: &str| None;
        assert_eq!(
            user_dirs(home, &none, "Code - Insiders"),
            vec![
                PathBuf::from("/h/Library/Application Support/Code - Insiders/User"),
                PathBuf::from("/h/.config/Code - Insiders/User"),
                PathBuf::from("/h/AppData/Roaming/Code - Insiders/User"),
            ]
        );
        let relocated = |name: &str| match name {
            "XDG_CONFIG_HOME" => Some("/xdg".to_string()),
            "APPDATA" => Some(" ".to_string()),
            _ => None,
        };
        let dirs = user_dirs(home, &relocated, "Code");
        assert_eq!(dirs[1], PathBuf::from("/xdg/Code/User"));
        // A blank variable is unset.
        assert_eq!(dirs[2], PathBuf::from("/h/AppData/Roaming/Code/User"));
    }
}
