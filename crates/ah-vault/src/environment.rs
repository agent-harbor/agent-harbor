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
        std::env::var_os(VAULT_PASSPHRASE_ENV),
        std::env::var_os(VAULT_PASSPHRASE_FILE_ENV),
    )
}

/// [`passphrase_from_environment`] over given variable values, so the rules
/// can be tested without changing the process environment.
fn passphrase_from(passphrase: Option<OsString>, file: Option<OsString>) -> Option<String> {
    // A value that is not UTF-8 cannot be a passphrase the vault was created
    // with (the prompt and the flags take UTF-8), so it counts as unset.
    if let Some(pass) = passphrase.and_then(|value| value.into_string().ok()) {
        if !pass.is_empty() {
            return Some(pass);
        }
    }
    let file = file.filter(|value| !value.is_empty())?;
    read_passphrase_file(Path::new(&file))
}

/// The passphrase in `path`, its trailing line terminators trimmed; `None`
/// when the file cannot be read as UTF-8 text or holds nothing else.
fn read_passphrase_file(path: &Path) -> Option<String> {
    let raw = zeroize::Zeroizing::new(std::fs::read_to_string(path).ok()?);
    let trimmed = raw.trim_end_matches(['\n', '\r']);
    (!trimmed.is_empty()).then(|| trimmed.to_string())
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
}
