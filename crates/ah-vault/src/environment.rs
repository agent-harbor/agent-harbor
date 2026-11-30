// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The vault passphrase a process is given through its environment.
//!
//! An unattended process (the per-user daemon, and the REST server's
//! credential stores inside it) cannot prompt, so it is given the passphrase
//! in one of two variables (`specs/Self-Hosted-Fleet.md` §3.2.1, "Vault"):
//!
//! 1. [`VAULT_PASSPHRASE_ENV`] holds the passphrase itself and, when
//!    non-empty, wins;
//! 2. otherwise [`VAULT_PASSPHRASE_FILE_ENV`] names a file holding it, so a
//!    headless deployment keeps the passphrase out of its unit's environment
//!    block. The file's trailing line terminators (`\n`, `\r\n`) are trimmed
//!    and nothing else, since a passphrase may begin or end with a space. A
//!    missing, unreadable or empty file supplies no passphrase: the caller
//!    falls through to its next unlock method exactly as when neither
//!    variable is set.
//!
//! Every reader goes through [`passphrase_from_environment`], so the daemon's
//! vault unlock and the REST server's stores never disagree. Nothing here logs:
//! not the passphrase, and not the file's path or why it could not be read
//! either, since the callers report a locked vault in their own terms.

use std::ffi::OsString;
use std::path::Path;

/// Environment variable that supplies the vault passphrase non-interactively.
pub const VAULT_PASSPHRASE_ENV: &str = "AH_VAULT_PASSPHRASE";

/// Environment variable naming a file that holds the vault passphrase
/// (consulted only when [`VAULT_PASSPHRASE_ENV`] is unset or empty).
pub const VAULT_PASSPHRASE_FILE_ENV: &str = "AH_VAULT_PASSPHRASE_FILE";

/// The vault passphrase this process's environment supplies, if any: see the
/// [module documentation](self) for the rules.
pub fn passphrase_from_environment() -> Option<String> {
    passphrase_from(
        ah_proc_contain::server_secrets::var_os(VAULT_PASSPHRASE_ENV),
        ah_proc_contain::server_secrets::var_os(VAULT_PASSPHRASE_FILE_ENV),
    )
}

/// Which variable supplied the environment's passphrase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvironmentPassphraseSource {
    /// [`VAULT_PASSPHRASE_ENV`] itself.
    Variable,
    /// The file [`VAULT_PASSPHRASE_FILE_ENV`] names.
    File,
}

impl EnvironmentPassphraseSource {
    /// The variable's name.
    pub fn variable_name(self) -> &'static str {
        match self {
            Self::Variable => VAULT_PASSPHRASE_ENV,
            Self::File => VAULT_PASSPHRASE_FILE_ENV,
        }
    }
}

/// [`passphrase_from_environment`], also saying which variable supplied it
/// (`ah credentials passphrase change` names the source that still holds the
/// old passphrase after the change).
pub fn passphrase_from_environment_with_source() -> Option<(String, EnvironmentPassphraseSource)> {
    passphrase_and_source_from(
        ah_proc_contain::server_secrets::var_os(VAULT_PASSPHRASE_ENV),
        ah_proc_contain::server_secrets::var_os(VAULT_PASSPHRASE_FILE_ENV),
    )
}

/// [`passphrase_from_environment_with_source`] over given variable values;
/// the same rules as [`passphrase_or_reason`].
fn passphrase_and_source_from(
    passphrase: Option<OsString>,
    file: Option<OsString>,
) -> Option<(String, EnvironmentPassphraseSource)> {
    let from_variable = passphrase
        .as_ref()
        .and_then(|value| value.to_str())
        .is_some_and(|value| !value.is_empty());
    let source = if from_variable {
        EnvironmentPassphraseSource::Variable
    } else {
        EnvironmentPassphraseSource::File
    };
    passphrase_or_reason(passphrase, file).ok().map(|pass| (pass, source))
}

/// The vault passphrase this process's environment supplies, or why it
/// supplies none, for a caller that has no other unlock method to fall
/// through to and must report the gap: the per-user daemon joining a vault it
/// was declared to join (`specs/Self-Hosted-Fleet.md` §3.2.2).
///
/// The rules are those of [`passphrase_from_environment`]. The reason names
/// the variables and, for a passphrase file, the file's path and the kind of
/// error reading it met; it never contains anything read from the file.
pub fn require_passphrase_from_environment() -> Result<String, String> {
    passphrase_or_reason(
        ah_proc_contain::server_secrets::var_os(VAULT_PASSPHRASE_ENV),
        ah_proc_contain::server_secrets::var_os(VAULT_PASSPHRASE_FILE_ENV),
    )
}

/// [`require_passphrase_from_environment`] over given variable values (the
/// daemon's own environment, or a test's), so the rules can be exercised
/// without changing the process environment.
pub fn passphrase_or_reason(
    passphrase: Option<OsString>,
    file: Option<OsString>,
) -> Result<String, String> {
    // A value that is not UTF-8 cannot be a passphrase the vault was created
    // with (the prompt and the flags take UTF-8), so it counts as unset.
    if let Some(pass) = passphrase.and_then(|value| value.into_string().ok()) {
        if !pass.is_empty() {
            return Ok(pass);
        }
    }
    let Some(file) = file.filter(|value| !value.is_empty()) else {
        return Err(format!(
            "neither {VAULT_PASSPHRASE_ENV} nor {VAULT_PASSPHRASE_FILE_ENV} is set in this \
             process's environment"
        ));
    };
    read_passphrase_file(Path::new(&file))
}

/// [`passphrase_from_environment`] over given variable values, so the rules
/// can be tested without changing the process environment.
fn passphrase_from(passphrase: Option<OsString>, file: Option<OsString>) -> Option<String> {
    passphrase_or_reason(passphrase, file).ok()
}

/// The passphrase in `path`, its trailing line terminators trimmed, or why
/// there is none: the file cannot be read as UTF-8 text, or holds nothing
/// else. The reason names the file and never quotes its contents.
fn read_passphrase_file(path: &Path) -> Result<String, String> {
    let raw = zeroize::Zeroizing::new(std::fs::read_to_string(path).map_err(|error| {
        format!(
            "{VAULT_PASSPHRASE_FILE_ENV} names '{}', which cannot be read ({})",
            path.display(),
            error.kind()
        )
    })?);
    let trimmed = raw.trim_end_matches(['\n', '\r']);
    if trimmed.is_empty() {
        return Err(format!(
            "{VAULT_PASSPHRASE_FILE_ENV} names '{}', which holds no passphrase",
            path.display()
        ));
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASS: &str = "correct horse battery staple";

    fn file_with(dir: &tempfile::TempDir, content: &str) -> OsString {
        let path = dir.path().join("vault-passphrase");
        std::fs::write(&path, content).expect("write passphrase file");
        path.into_os_string()
    }

    #[test]
    fn the_variable_supplies_the_passphrase() {
        assert_eq!(
            passphrase_from(Some(PASS.into()), None).as_deref(),
            Some(PASS)
        );
    }

    #[test]
    fn the_file_supplies_the_passphrase_with_its_line_terminator_trimmed() {
        let dir = tempfile::tempdir().expect("tempdir");
        for content in [format!("{PASS}\n"), format!("{PASS}\r\n"), PASS.to_string()] {
            let file = file_with(&dir, &content);
            assert_eq!(passphrase_from(None, Some(file)).as_deref(), Some(PASS));
        }
    }

    #[test]
    fn the_file_keeps_surrounding_spaces() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = file_with(&dir, " spaced \n");
        assert_eq!(
            passphrase_from(None, Some(file)).as_deref(),
            Some(" spaced ")
        );
    }

    #[test]
    fn the_variable_wins_over_the_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = file_with(&dir, "from-the-file\n");
        assert_eq!(
            passphrase_from(Some("from-the-variable".into()), Some(file)).as_deref(),
            Some("from-the-variable")
        );
    }

    #[test]
    fn an_empty_variable_falls_through_to_the_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = file_with(&dir, "from-the-file\n");
        assert_eq!(
            passphrase_from(Some("".into()), Some(file)).as_deref(),
            Some("from-the-file")
        );
    }

    #[test]
    fn an_empty_missing_or_unnamed_file_supplies_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        for content in ["", "\n", "\r\n\n"] {
            let file = file_with(&dir, content);
            assert_eq!(
                passphrase_from(None, Some(file)),
                None,
                "content {content:?}"
            );
        }
        let missing = dir.path().join("absent").into_os_string();
        assert_eq!(passphrase_from(None, Some(missing)), None);
        assert_eq!(passphrase_from(None, Some("".into())), None);
        assert_eq!(passphrase_from(None, None), None);
    }

    /// The source is the variable when it supplies the passphrase, the file
    /// otherwise, and there is none when neither does.
    #[test]
    fn the_source_names_the_variable_that_supplied_the_passphrase() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = file_with(&dir, "from-the-file\n");
        assert_eq!(
            passphrase_and_source_from(Some("v".into()), Some(file.clone())),
            Some(("v".to_string(), EnvironmentPassphraseSource::Variable))
        );
        assert_eq!(
            passphrase_and_source_from(Some("".into()), Some(file.clone())),
            Some((
                "from-the-file".to_string(),
                EnvironmentPassphraseSource::File
            ))
        );
        assert_eq!(
            passphrase_and_source_from(None, Some(file)),
            Some((
                "from-the-file".to_string(),
                EnvironmentPassphraseSource::File
            ))
        );
        let missing = dir.path().join("absent").into_os_string();
        assert_eq!(passphrase_and_source_from(None, Some(missing)), None);
        assert_eq!(passphrase_and_source_from(None, None), None);
    }

    /// The reason a caller that must report the gap is given names the
    /// variables or the file, and never what the file holds.
    #[test]
    fn the_reason_names_the_file_and_never_its_contents() {
        let dir = tempfile::tempdir().expect("tempdir");
        let unset = passphrase_or_reason(None, None).expect_err("nothing is set");
        assert!(unset.contains(VAULT_PASSPHRASE_FILE_ENV), "{unset}");

        let missing = dir.path().join("absent");
        let error = passphrase_or_reason(None, Some(missing.clone().into_os_string()))
            .expect_err("a missing file supplies nothing");
        assert!(error.contains(&missing.display().to_string()), "{error}");
        assert!(error.contains("cannot be read"), "{error}");

        let empty = file_with(&dir, "\n");
        let error = passphrase_or_reason(None, Some(empty)).expect_err("an empty file");
        assert!(error.contains("holds no passphrase"), "{error}");

        let file = file_with(&dir, &format!("{PASS}\n"));
        assert_eq!(passphrase_or_reason(None, Some(file)).as_deref(), Ok(PASS));
    }
}
