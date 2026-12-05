// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linux and the other freedesktop systems: a desktop entry declaring
//! `x-scheme-handler/agent-harbor`, made the default with `xdg-mime`
//! (`specs/Handling-AH-URL-Scheme.md` § Linux, AUL-AREQ6).
//!
//! References: the Desktop Entry Specification
//! (<https://specifications.freedesktop.org/desktop-entry-spec/latest/>, the
//! `Exec` key's quoting) and the MIME Applications Associations Specification
//! (<https://specifications.freedesktop.org/mime-apps-spec/latest/>, where
//! `mimeapps.list` lives and what `[Default Applications]` holds).

use std::path::{Path, PathBuf};

use super::Handler;

/// The handler's desktop entry's id (its file name).
pub const DESKTOP_ID: &str = "ah-url-handler.desktop";
/// The desktop app's desktop entry (`packaging/nfpm/desktop/agent-harbor.desktop`).
pub const APP_DESKTOP_ID: &str = "agent-harbor.desktop";
/// The scheme's MIME type.
pub const MIME_TYPE: &str = "x-scheme-handler/agent-harbor";

/// `path` as one argument of a desktop entry's `Exec`: quoted when it needs
/// to be, with `"`, `` ` ``, `$` and `\` escaped inside the quotes, and `%`
/// doubled (the field codes' escape).
pub fn exec_argument(path: &Path) -> String {
    let text = path.to_string_lossy().replace('%', "%%");
    let reserved = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\''
                    | '\\'
                    | '>'
                    | '<'
                    | '~'
                    | '|'
                    | '&'
                    | ';'
                    | '$'
                    | '*'
                    | '?'
                    | '#'
                    | '('
                    | ')'
                    | '`'
            )
    };
    if !text.chars().any(reserved) {
        return text;
    }
    let mut quoted = String::from("\"");
    for c in text.chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    quoted.push('"');
    quoted
}

/// The desktop entry `register` writes for the handler at `exe`.
pub fn desktop_entry(exe: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Agent Harbor URL Handler\n\
         Comment=Opens agent-harbor:// links in Agent Harbor\n\
         Exec={} %u\n\
         Terminal=false\n\
         NoDisplay=true\n\
         MimeType={MIME_TYPE};\n",
        exec_argument(exe)
    )
}

/// Who a desktop entry id names.
pub fn classify(desktop_id: &str) -> Handler {
    match desktop_id.trim() {
        "" => Handler::None,
        DESKTOP_ID => Handler::ThisHandler,
        APP_DESKTOP_ID => Handler::App(APP_DESKTOP_ID.to_string()),
        other => Handler::Other(other.to_string()),
    }
}

/// `text` (a `mimeapps.list`) without the default that names this handler for
/// the scheme; every other line is kept as it is. `None` when there was none.
pub fn without_our_default(text: &str) -> Option<String> {
    let mut in_defaults = false;
    let mut removed = false;
    let mut kept = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_defaults = trimmed == "[Default Applications]";
        } else if let Some((_, value)) = trimmed
            .split_once('=')
            .filter(|(key, _)| in_defaults && key.trim() == MIME_TYPE)
        {
            let others: Vec<&str> = value
                .split(';')
                .map(str::trim)
                .filter(|id| !id.is_empty() && *id != DESKTOP_ID)
                .collect();
            if others.len() != value.split(';').filter(|id| !id.trim().is_empty()).count() {
                removed = true;
                if !others.is_empty() {
                    kept.push(format!("{MIME_TYPE}={};", others.join(";")));
                }
                continue;
            }
        }
        kept.push(line.to_string());
    }
    removed.then(|| {
        let mut out = kept.join("\n");
        out.push('\n');
        out
    })
}

/// `$XDG_DATA_HOME` (default `~/.local/share`).
pub fn data_home() -> Option<PathBuf> {
    xdg_dir("XDG_DATA_HOME", ".local/share")
}

/// `$XDG_CONFIG_HOME` (default `~/.config`).
pub fn config_home() -> Option<PathBuf> {
    xdg_dir("XDG_CONFIG_HOME", ".config")
}

fn xdg_dir(var: &str, default: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(default)))
}

#[cfg(not(any(target_os = "macos", windows)))]
mod apply {
    use std::process::{Command, Stdio};

    use ah_process_output::ReliableOutput;

    use super::*;
    use crate::register::refuse_over_app;

    fn applications_dir() -> Result<PathBuf, String> {
        data_home()
            .map(|dir| dir.join("applications"))
            .ok_or_else(|| "neither XDG_DATA_HOME nor HOME is set".to_string())
    }

    fn xdg_mime(args: &[&str]) -> Result<String, String> {
        let output = Command::new("xdg-mime")
            .args(args)
            .stdin(Stdio::null())
            .reliable_output()
            .map_err(|err| format!("could not run xdg-mime ({err}); install xdg-utils"))?;
        if !output.status.success() {
            return Err(format!(
                "xdg-mime {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    /// Refresh the desktop-entry cache of `dir`; a system without
    /// `update-desktop-database` reads the entries directly.
    fn update_database(dir: &Path) {
        let _ = Command::new("update-desktop-database")
            .arg(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    /// `xdg-mime`'s own trace of the query (`XDG_UTILS_DEBUG_LEVEL`), for a
    /// default that did not take: it names each file it read and why it
    /// passed over an entry.
    fn query_trace() -> String {
        Command::new("xdg-mime")
            .args(["query", "default", MIME_TYPE])
            .env("XDG_UTILS_DEBUG_LEVEL", "4")
            .stdin(Stdio::null())
            .reliable_output()
            .map(|out| String::from_utf8_lossy(&out.stderr).into_owned())
            .unwrap_or_default()
    }

    pub fn current_handler() -> Result<Handler, String> {
        xdg_mime(&["query", "default", MIME_TYPE]).map(|id| classify(&id))
    }

    pub fn register(exe: &Path, force: bool) -> Result<String, String> {
        if let Handler::App(name) = current_handler()? {
            if !force {
                return Err(refuse_over_app(&name));
            }
        }
        let dir = applications_dir()?;
        std::fs::create_dir_all(&dir).map_err(|err| format!("{}: {err}", dir.display()))?;
        let entry = dir.join(DESKTOP_ID);
        std::fs::write(&entry, desktop_entry(exe))
            .map_err(|err| format!("{}: {err}", entry.display()))?;
        update_database(&dir);
        // `xdg-mime default` writes `$XDG_CONFIG_HOME/mimeapps.list` through
        // `readlink -f`, which yields nothing when the directory is missing:
        // it then writes nothing and still succeeds. So the directory is
        // made first.
        if let Some(config) = config_home() {
            std::fs::create_dir_all(&config)
                .map_err(|err| format!("{}: {err}", config.display()))?;
        }
        xdg_mime(&["default", DESKTOP_ID, MIME_TYPE])?;
        match current_handler()? {
            Handler::ThisHandler => Ok(format!(
                "registered {} as the handler of agent-harbor:// links",
                entry.display()
            )),
            other => Err(format!(
                "xdg-mime did not take the default: {}\n{}",
                other.describe(),
                query_trace()
            )),
        }
    }

    pub fn unregister() -> Result<String, String> {
        let dir = applications_dir()?;
        let entry = dir.join(DESKTOP_ID);
        let mut done = Vec::new();
        // The defaults `xdg-mime default` writes, and the older location.
        for list in [
            config_home().map(|d| d.join("mimeapps.list")),
            Some(dir.join("mimeapps.list")),
        ]
        .into_iter()
        .flatten()
        {
            let Ok(text) = std::fs::read_to_string(&list) else {
                continue;
            };
            if let Some(updated) = without_our_default(&text) {
                std::fs::write(&list, updated)
                    .map_err(|err| format!("{}: {err}", list.display()))?;
                done.push(format!("removed the default from {}", list.display()));
            }
        }
        match std::fs::remove_file(&entry) {
            Ok(()) => done.push(format!("removed {}", entry.display())),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("{}: {err}", entry.display())),
        }
        update_database(&dir);
        if done.is_empty() {
            Ok("ah-url-handler was not registered".to_string())
        } else {
            Ok(done.join("; "))
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
pub use apply::{current_handler, register, unregister};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_entry_runs_the_handler_with_the_link_and_declares_the_scheme() {
        let entry = desktop_entry(Path::new("/opt/ah/bin/ah-url-handler"));
        assert!(entry.starts_with("[Desktop Entry]\n"));
        assert!(
            entry.contains("\nExec=/opt/ah/bin/ah-url-handler %u\n"),
            "{entry}"
        );
        assert!(entry.contains("\nMimeType=x-scheme-handler/agent-harbor;\n"));
        assert!(entry.contains("\nNoDisplay=true\n"));
    }

    #[test]
    fn a_path_with_spaces_or_reserved_characters_is_quoted_and_escaped() {
        assert_eq!(
            exec_argument(Path::new("/home/a b/$x/ah-url-handler")),
            "\"/home/a b/\\$x/ah-url-handler\""
        );
        assert_eq!(exec_argument(Path::new("/p/100%/h")), "/p/100%%/h");
    }

    #[test]
    fn the_handlers_are_told_apart_by_their_desktop_ids() {
        assert_eq!(classify(""), Handler::None);
        assert_eq!(classify("ah-url-handler.desktop\n"), Handler::ThisHandler);
        assert_eq!(
            classify("agent-harbor.desktop"),
            Handler::App("agent-harbor.desktop".to_string())
        );
        assert_eq!(
            classify("firefox.desktop"),
            Handler::Other("firefox.desktop".to_string())
        );
    }

    #[test]
    fn unregister_removes_only_our_default() {
        let list = "[Default Applications]\ntext/html=firefox.desktop\n\
                    x-scheme-handler/agent-harbor=ah-url-handler.desktop;\n\
                    [Added Associations]\nx-scheme-handler/agent-harbor=ah-url-handler.desktop;\n";
        let updated = without_our_default(list).expect("our default was there");
        assert_eq!(
            updated,
            "[Default Applications]\ntext/html=firefox.desktop\n[Added Associations]\n\
             x-scheme-handler/agent-harbor=ah-url-handler.desktop;\n"
        );
        // Another default for the scheme is kept, and the line with it.
        let shared = "[Default Applications]\n\
                      x-scheme-handler/agent-harbor=ah-url-handler.desktop;agent-harbor.desktop;\n";
        assert_eq!(
            without_our_default(shared).unwrap(),
            "[Default Applications]\nx-scheme-handler/agent-harbor=agent-harbor.desktop;\n"
        );
        assert_eq!(
            without_our_default("[Default Applications]\ntext/html=a.desktop\n"),
            None
        );
    }
}
