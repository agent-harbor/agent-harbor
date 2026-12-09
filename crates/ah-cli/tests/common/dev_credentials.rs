// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reading a test credential from a development-credentials set.
//!
//! The contract is metacraft-dev-guidelines' "Development Credentials for
//! Tests" (`policies/dev-credentials.md`), § 3:
//!
//! - **Location (§ 3.1).** A set's directory is `$<SET>_CREDENTIALS_DIR` when
//!   that variable is set and not empty (`<SET>` is the set name in upper case
//!   with every `-` and `.` replaced by `_`), else
//!   `${XDG_CONFIG_HOME:-$HOME/.config}/metacraft/dev-credentials/<set>`. The
//!   variable names a directory, never a value, and no other source is read.
//! - **Reading (§ 3.3).** Symbolic links are followed (a team workstation links
//!   each file to its decrypted copy) and the mode of the *target* is checked:
//!   the set directory and every file in it must have no group or world
//!   permission bits, or the whole set is refused with the path and the mode
//!   found. A file is read when it is needed and its value is kept in memory
//!   ([`Secret`]), never copied or logged.
//! - **Missing (§ 3.4).** A missing directory or file is reported with the full
//!   path looked for, the variable that overrides the directory, and how to
//!   create the file. It never falls back to another source.
//! - **Never printed (§ 3.6).** Every message here carries paths, modes and
//!   names; [`Secret`]'s `Debug` and `Display` print a placeholder.

use std::fmt;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

/// One development-credentials set, by its name (`[a-z0-9][a-z0-9._-]*`).
#[derive(Clone, Copy, Debug)]
pub struct CredentialSet {
    name: &'static str,
}

/// A credential's value. It is only reachable through [`Secret::expose`], so
/// a log line or an assertion message that formats it prints a placeholder.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// The value, for the one place that hands it to a child process.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// A value made by a test, for code that takes a [`Secret`].
    #[cfg(test)]
    pub fn for_test(value: &str) -> Self {
        Self(value.to_string())
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Why a credential could not be read. No variant carries the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialError {
    /// The file (or its directory) does not exist (§ 3.4): the row is not run.
    Missing {
        path: PathBuf,
        variable: String,
        how_to_create: String,
    },
    /// The directory or a file in it is group- or world-accessible, or is not
    /// the kind of file expected (§ 3.3): the set is refused.
    Unsafe { path: PathBuf, found: String },
    /// The file exists but could not be read, or holds only whitespace.
    Unreadable { path: PathBuf, why: String },
    /// Neither the variable, `XDG_CONFIG_HOME` nor `HOME` gives a directory.
    NoDirectory { variable: String },
}

impl CredentialError {
    /// Whether the row this credential belongs to is reported not run rather
    /// than failed: only a missing file is the operator's choice not to
    /// provide one; an unsafe or unreadable one is a defect to fix.
    pub fn is_missing(&self) -> bool {
        matches!(self, Self::Missing { .. } | Self::NoDirectory { .. })
    }
}

impl fmt::Display for CredentialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing {
                path,
                variable,
                how_to_create,
            } => write!(
                f,
                "no test credential at {} (the directory is overridden by ${variable}); \
                 {how_to_create}",
                path.display()
            ),
            Self::Unsafe { path, found } => write!(
                f,
                "refusing the development-credentials set: {} is {found}; the set directory \
                 must be 0700 and no file in it group- or world-accessible",
                path.display()
            ),
            Self::Unreadable { path, why } => {
                write!(
                    f,
                    "the test credential {} cannot be used: {why}",
                    path.display()
                )
            }
            Self::NoDirectory { variable } => write!(
                f,
                "no development-credentials directory: ${variable}, XDG_CONFIG_HOME and HOME \
                 are all unset"
            ),
        }
    }
}

impl CredentialSet {
    pub const fn new(name: &'static str) -> Self {
        Self { name }
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    /// The variable that overrides the set's directory (§ 3.1):
    /// `agent-harbor-sac-e2e` gives `AGENT_HARBOR_SAC_E2E_CREDENTIALS_DIR`.
    pub fn directory_variable(&self) -> String {
        let stem: String = self
            .name
            .chars()
            .map(|c| match c {
                '-' | '.' => '_',
                other => other.to_ascii_uppercase(),
            })
            .collect();
        format!("{stem}_CREDENTIALS_DIR")
    }

    /// The set's directory, resolved from `env` (§ 3.1). An empty value
    /// counts as unset, as the policy says for the override variable and as
    /// the XDG Base Directory specification says for `XDG_CONFIG_HOME`
    /// (<https://specifications.freedesktop.org/basedir-spec/latest/>).
    pub fn directory_with(
        &self,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<PathBuf, CredentialError> {
        let non_empty = |name: &str| env(name).filter(|value| !value.is_empty());
        let variable = self.directory_variable();
        if let Some(dir) = non_empty(&variable) {
            return Ok(PathBuf::from(dir));
        }
        let config = non_empty("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| non_empty("HOME").map(|home| PathBuf::from(home).join(".config")))
            .ok_or(CredentialError::NoDirectory { variable })?;
        Ok(config.join("metacraft/dev-credentials").join(self.name))
    }

    /// Read `file` of the set, the directory resolved from `env`.
    /// `how_to_create` is the § 3.4 remedy shown when the file is missing.
    pub fn read_with(
        &self,
        file: &str,
        how_to_create: &str,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Secret, CredentialError> {
        let dir = self.directory_with(env)?;
        read_from(&dir, file, &self.directory_variable(), how_to_create)
    }
}

/// The permission bits a set's directory and files must not have.
const GROUP_OR_WORLD: u32 = 0o077;

fn mode_of(meta: &std::fs::Metadata) -> u32 {
    meta.permissions().mode() & 0o7777
}

/// Read `file` from the set directory `dir` after checking the directory and
/// every entry in it (§ 3.3). `std::fs::metadata` follows symbolic links, so
/// the target's mode is what is checked.
fn read_from(
    dir: &Path,
    file: &str,
    variable: &str,
    how_to_create: &str,
) -> Result<Secret, CredentialError> {
    let path = dir.join(file);
    let missing = || CredentialError::Missing {
        path: path.clone(),
        variable: variable.to_string(),
        how_to_create: how_to_create.to_string(),
    };
    let dir_meta = match std::fs::metadata(dir) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(missing()),
        Err(error) => {
            return Err(CredentialError::Unreadable {
                path: dir.to_path_buf(),
                why: error.to_string(),
            });
        }
    };
    if !dir_meta.is_dir() {
        return Err(CredentialError::Unsafe {
            path: dir.to_path_buf(),
            found: "not a directory".to_string(),
        });
    }
    if mode_of(&dir_meta) & GROUP_OR_WORLD != 0 {
        return Err(CredentialError::Unsafe {
            path: dir.to_path_buf(),
            found: format!("mode {:04o}", mode_of(&dir_meta)),
        });
    }
    // Every file of the set, not only the one read: the policy refuses an
    // unsafe directory, not one unsafe file.
    let entries = std::fs::read_dir(dir).map_err(|error| CredentialError::Unreadable {
        path: dir.to_path_buf(),
        why: error.to_string(),
    })?;
    for entry in entries.flatten() {
        let entry_path = entry.path();
        // A dangling link (a set file a workstation cannot decrypt) is not
        // unsafe; it is missing when it is the one asked for.
        let Ok(meta) = std::fs::metadata(&entry_path) else {
            continue;
        };
        if mode_of(&meta) & GROUP_OR_WORLD != 0 {
            return Err(CredentialError::Unsafe {
                path: entry_path,
                found: format!("mode {:04o}", mode_of(&meta)),
            });
        }
    }
    let meta = match std::fs::metadata(&path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(missing()),
        Err(error) => {
            return Err(CredentialError::Unreadable {
                path,
                why: error.to_string(),
            });
        }
    };
    if !meta.is_file() {
        return Err(CredentialError::Unsafe {
            path,
            found: "not a regular file".to_string(),
        });
    }
    let text = std::fs::read_to_string(&path).map_err(|error| CredentialError::Unreadable {
        path: path.clone(),
        why: error.to_string(),
    })?;
    // One value per file; the trailing newline an editor or `cat >` leaves is
    // not part of it.
    let value = text.trim();
    if value.is_empty() {
        return Err(CredentialError::Unreadable {
            path,
            why: "the file is empty".to_string(),
        });
    }
    if value.lines().count() > 1 {
        return Err(CredentialError::Unreadable {
            path,
            why: "the file holds more than one line; it must hold the value alone".to_string(),
        });
    }
    Ok(Secret(value.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    const SET: CredentialSet = CredentialSet::new("agent-harbor-sac-e2e");
    const SENTINEL: &str = "sk-sentinel-4f1d9c";

    fn set_mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// A 0700 set directory under a scratch config home, with `files`
    /// written 0600.
    fn scratch_set(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".config/metacraft/dev-credentials").join(SET.name());
        std::fs::create_dir_all(&dir).unwrap();
        set_mode(&dir, 0o700);
        for (name, value) in files {
            let path = dir.join(name);
            std::fs::write(&path, value).unwrap();
            set_mode(&path, 0o600);
        }
        (home, dir)
    }

    fn env_home(home: &Path) -> impl Fn(&str) -> Option<String> + '_ {
        move |name| (name == "HOME").then(|| home.display().to_string())
    }

    #[test]
    fn the_directory_follows_the_variable_then_xdg_then_home() {
        assert_eq!(
            SET.directory_variable(),
            "AGENT_HARBOR_SAC_E2E_CREDENTIALS_DIR"
        );
        assert_eq!(
            CredentialSet::new("a.b-c").directory_variable(),
            "A_B_C_CREDENTIALS_DIR"
        );
        let all = |name: &str| match name {
            "AGENT_HARBOR_SAC_E2E_CREDENTIALS_DIR" => Some("/override".to_string()),
            "XDG_CONFIG_HOME" => Some("/xdg".to_string()),
            "HOME" => Some("/home/u".to_string()),
            _ => None,
        };
        assert_eq!(SET.directory_with(all).unwrap(), PathBuf::from("/override"));
        let empty_override = |name: &str| match name {
            "AGENT_HARBOR_SAC_E2E_CREDENTIALS_DIR" => Some(String::new()),
            other => all(other),
        };
        assert_eq!(
            SET.directory_with(empty_override).unwrap(),
            PathBuf::from("/xdg/metacraft/dev-credentials/agent-harbor-sac-e2e")
        );
        let home_only = |name: &str| (name == "HOME").then(|| "/home/u".to_string());
        assert_eq!(
            SET.directory_with(home_only).unwrap(),
            PathBuf::from("/home/u/.config/metacraft/dev-credentials/agent-harbor-sac-e2e")
        );
        assert!(SET.directory_with(|_| None).unwrap_err().is_missing());
    }

    #[test]
    fn a_safe_file_is_read_through_a_link_and_trimmed() {
        let (home, dir) = scratch_set(&[]);
        let target_dir = home.path().join("decrypted");
        std::fs::create_dir(&target_dir).unwrap();
        let target = target_dir.join("key");
        std::fs::write(&target, format!("{SENTINEL}\n")).unwrap();
        set_mode(&target, 0o600);
        symlink(&target, dir.join("anthropic-api-key")).unwrap();
        let secret =
            SET.read_with("anthropic-api-key", "create it", env_home(home.path())).unwrap();
        assert_eq!(secret.expose(), SENTINEL);
        assert!(!format!("{secret:?} {secret}").contains(SENTINEL));
    }

    #[test]
    fn a_missing_file_names_its_path_the_variable_and_the_remedy() {
        let (home, dir) = scratch_set(&[]);
        let error = SET
            .read_with(
                "openai-api-key",
                "see the harness header",
                env_home(home.path()),
            )
            .unwrap_err();
        assert!(error.is_missing());
        let shown = error.to_string();
        assert!(
            shown.contains(&dir.join("openai-api-key").display().to_string()),
            "{shown}"
        );
        assert!(
            shown.contains("$AGENT_HARBOR_SAC_E2E_CREDENTIALS_DIR"),
            "{shown}"
        );
        assert!(shown.contains("see the harness header"), "{shown}");
        // A missing directory is reported the same way, by the file's path.
        let nowhere = tempfile::tempdir().unwrap();
        let error = SET.read_with("openai-api-key", "x", env_home(nowhere.path())).unwrap_err();
        assert!(error.is_missing());
        assert!(
            error
                .to_string()
                .contains("dev-credentials/agent-harbor-sac-e2e/openai-api-key")
        );
    }

    #[test]
    fn an_unsafe_directory_or_file_is_refused_without_its_value() {
        let (home, dir) = scratch_set(&[("anthropic-api-key", SENTINEL), ("other", SENTINEL)]);
        set_mode(&dir, 0o755);
        let error = SET.read_with("anthropic-api-key", "x", env_home(home.path())).unwrap_err();
        assert!(!error.is_missing());
        assert!(error.to_string().contains("mode 0755"), "{error}");
        set_mode(&dir, 0o700);
        // Another file of the set being readable refuses the whole set.
        set_mode(&dir.join("other"), 0o644);
        let error = SET.read_with("anthropic-api-key", "x", env_home(home.path())).unwrap_err();
        assert!(matches!(&error, CredentialError::Unsafe { path, .. } if path.ends_with("other")));
        assert!(!error.to_string().contains(SENTINEL));
        set_mode(&dir.join("other"), 0o600);
        // A link is judged by its target's mode.
        let target = home.path().join("loose");
        std::fs::write(&target, SENTINEL).unwrap();
        set_mode(&target, 0o640);
        symlink(&target, dir.join("linked")).unwrap();
        let error = SET.read_with("linked", "x", env_home(home.path())).unwrap_err();
        assert!(error.to_string().contains("mode 0640"), "{error}");
        assert!(!error.to_string().contains(SENTINEL));
    }

    #[test]
    fn an_empty_or_multi_line_file_is_refused() {
        let (home, _dir) = scratch_set(&[("empty", "  \n"), ("two", "a\nb\n")]);
        for file in ["empty", "two"] {
            let error = SET.read_with(file, "x", env_home(home.path())).unwrap_err();
            assert!(
                matches!(error, CredentialError::Unreadable { .. }),
                "{file}: {error}"
            );
        }
    }
}
