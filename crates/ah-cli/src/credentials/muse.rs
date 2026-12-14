// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials add muse` and `ah credentials import muse`
//! (`specs/Credential-Automation.md` CRED-AREQ14,
//! `specs/Credentials-Management.md` § `ah credentials add` / `import`,
//! `specs/3rd-Party-Agents/Muse.md` § Credentials).
//!
//! - `add muse` stores a **Meta API key**, read from stdin (one line) or, on
//!   a terminal, typed without echo (CRED-AREQ11). Never from an argument. It
//!   is stored as Muse's own `{"api_key": …}` entry: a static key, sealed for
//!   every device of the vault.
//! - `import muse` reads Muse's file-backend `auth.json`
//!   (`${XDG_CONFIG_HOME:-$HOME/.config}/muse/auth.json`, or the file
//!   `--secret-file` names) and stores its `providers.meta` entry verbatim
//!   ([`ah_credentials::muse_login`]): an API key, or a Meta-account login.
//!   The file is only read: its contents, mode and mtime stay as they were.
//!   Muse's Keychain item (macOS) and Secret Service item (Linux without the
//!   file backend) are not read: their names are not known
//!   (`specs/3rd-Party-Agents/Muse.md` Q5), so a login kept there is refused
//!   with the command that signs in once more into a file of its own.
//!
//! Nothing here prints a credential: a parse error is dropped (it can quote
//! the file), and every message names a path or a field.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use ah_credentials::held_placeholder::PLACEHOLDER_REFRESH_TOKEN;
use ah_credentials::muse_login::{self, MuseAuthFileError};
use anyhow::{Context as _, Result, bail};
use serde_json::Value;

/// Muse's `auth.json` relative to its config root (`$XDG_CONFIG_HOME/muse`).
const AUTH_FILE_RELATIVE: &str = "muse/auth.json";

/// The command that signs Muse in once more into a file only Agent Harbor
/// reads, leaving the operator's own Muse login (Keychain, Secret Service or
/// `~/.config/muse`) untouched, and imports it. `{name}` is the account
/// name.
///
/// Muse keeps its state in `XDG_CONFIG_HOME` / `XDG_DATA_HOME` /
/// `XDG_CACHE_HOME` on macOS as on Linux, and `TBH_CREDENTIAL_BACKEND=file`
/// makes it save the login to `$XDG_CONFIG_HOME/muse/auth.json` instead of
/// the OS keychain. Nothing but `muse login` runs with the temporary roots,
/// so `ah` keeps its own store.
pub fn file_login_command(name: &str) -> String {
    format!(
        "D=$(mktemp -d) && \\\n  XDG_CONFIG_HOME=\"$D/config\" XDG_DATA_HOME=\"$D/data\" \
         XDG_CACHE_HOME=\"$D/cache\" TBH_CREDENTIAL_BACKEND=file muse login && \\\n  ah \
         credentials import muse {name} --secret-file \"$D/config/muse/auth.json\"; \\\n  rm -r \
         \"$D\""
    )
}

/// Muse's file-backend `auth.json`, as Muse itself resolves it: under an
/// absolute `XDG_CONFIG_HOME`, else under `$HOME/.config`. `env` reads one
/// variable (the process environment in production).
///
/// # Errors
///
/// Neither variable gives a usable directory (Muse's own error in that case
/// is "no usable config directory from XDG_CONFIG_HOME or HOME").
pub fn auth_file_path(env: &dyn Fn(&str) -> Option<OsString>) -> Result<PathBuf> {
    let non_empty = |name: &str| env(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    if let Some(config) = non_empty("XDG_CONFIG_HOME").filter(|path| path.is_absolute()) {
        return Ok(config.join(AUTH_FILE_RELATIVE));
    }
    match non_empty("HOME") {
        Some(home) => Ok(home.join(".config").join(AUTH_FILE_RELATIVE)),
        None => bail!(
            "cannot locate Muse's auth.json: neither XDG_CONFIG_HOME (absolute) nor HOME is set"
        ),
    }
}

/// Where Muse keeps a login that is not in its file backend, for the
/// refusal of an import that found none there.
fn native_store_note(macos: bool) -> &'static str {
    if macos {
        "On macOS Muse keeps its login in the Keychain unless it runs with \
         TBH_CREDENTIAL_BACKEND=file, and `ah credentials import muse` cannot read the Keychain \
         item (its name is not known yet: specs/3rd-Party-Agents/Muse.md Q5)."
    } else {
        "Muse keeps its login in this file only with its file credential backend \
         (TBH_CREDENTIAL_BACKEND=file, the default of the Nix package); otherwise it uses the \
         Secret Service, which `ah credentials import muse` does not read."
    }
}

/// The hint every "no login here" refusal ends with: the file login of
/// [`file_login_command`], and `add muse` for an API key.
fn sign_in_hint(name: &str) -> String {
    format!(
        "To import a Meta-account login without touching the login Muse already has, sign in \
         once more into a file of its own and import that file:\n\n  {}\n\nTo store a Meta API \
         key instead: `ah credentials add muse {name}` (the key is read from stdin, or typed \
         without echo).",
        file_login_command(name)
    )
}

/// The `muse` account payload `import muse` stores: the `providers.meta`
/// entry of the `auth.json` at `source`. `explicit` is whether the operator
/// named the file (`--secret-file`); `macos` selects the refusal text for a
/// missing login; `name` is the account name, for the hint.
///
/// The file is opened read-only and read once; nothing writes to it.
///
/// # Errors
///
/// The file is missing (with where Muse keeps its login instead, and the
/// command that imports one), unreadable, not JSON, of another
/// `schema_version`, holds no Meta credential or an unrecognised one, or holds
/// the remote LLM proxy's placeholder.
pub fn import_payload_from(
    source: &Path,
    explicit: bool,
    macos: bool,
    name: &str,
) -> Result<Value> {
    let bytes = match std::fs::read(source) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && !explicit => {
            bail!(
                "no Muse login found: {} does not exist. {}\n{}",
                source.display(),
                native_store_note(macos),
                sign_in_hint(name)
            )
        }
        Err(error) => {
            return Err(error).with_context(|| format!("read {}", source.display()));
        }
    };
    // The parse error is dropped: serde's message can quote the file.
    let file: Value = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("{} is not valid JSON", source.display()))?;
    let meta = match muse_login::meta_entry_from_auth_file(&file) {
        Ok(meta) => meta,
        Err(MuseAuthFileError::NoMetaCredential) if !explicit => bail!(
            "no Muse login found: {} holds no Meta credential (Muse is logged out there). {}\n{}",
            source.display(),
            native_store_note(macos),
            sign_in_hint(name)
        ),
        Err(error) => bail!("{}: {error}; nothing was imported", source.display()),
    };
    let carries_placeholder = meta.as_object().is_some_and(|entry| {
        entry.values().any(|value| value.as_str() == Some(PLACEHOLDER_REFRESH_TOKEN))
    });
    if carries_placeholder {
        bail!(
            "{} holds the remote LLM proxy's placeholder (`{PLACEHOLDER_REFRESH_TOKEN}`), not a \
             Muse credential; nothing was imported",
            source.display()
        );
    }
    Ok(meta)
}

/// [`import_payload_from`] for this process: `secret_file` when given, else
/// Muse's own `auth.json` location ([`auth_file_path`]).
pub fn import_payload(secret_file: Option<&Path>, name: &str) -> Result<Value> {
    let (source, explicit) = match secret_file {
        Some(path) => (path.to_path_buf(), true),
        None => (auth_file_path(&|name| std::env::var_os(name))?, false),
    };
    import_payload_from(&source, explicit, cfg!(target_os = "macos"), name)
}

/// The payload `add muse` stores: a Meta API key read with the shared secret
/// prompt (CRED-AREQ11): without echo on a terminal, else one line of stdin
/// with its terminator removed. Refuses an empty answer, a key with inner
/// whitespace and the remote proxy's placeholder.
pub fn api_key_payload_for_add() -> Result<Value> {
    let answer = ah_secret_prompt::read_secret(
        "Meta API key for Muse Code (not shown): ",
        ah_secret_prompt::PipedPrompt::Hide,
    )
    .context("read the Meta API key from stdin")?;
    api_key_payload_from_answer(answer.as_str())
}

/// [`api_key_payload_for_add`] after the key was read.
fn api_key_payload_from_answer(answer: &str) -> Result<Value> {
    let key = answer.trim();
    if key.is_empty() {
        bail!(
            "no Meta API key provided: pipe it on stdin (`ah credentials add muse NAME < key-file`) \
             or run the command on a terminal to type it; nothing was stored"
        );
    }
    if key.chars().any(char::is_whitespace) {
        bail!("a Meta API key is one word without whitespace; nothing was stored");
    }
    if key == PLACEHOLDER_REFRESH_TOKEN {
        bail!(
            "that is the remote LLM proxy's placeholder (`{PLACEHOLDER_REFRESH_TOKEN}`), not a \
             Meta API key; nothing was stored"
        );
    }
    Ok(muse_login::api_key_payload(key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn env_of<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(*value))
        }
    }

    #[test]
    fn the_auth_file_follows_muses_own_resolution() {
        let both = [("XDG_CONFIG_HOME", "/x/config"), ("HOME", "/h")];
        assert_eq!(
            auth_file_path(&env_of(&both)).unwrap(),
            PathBuf::from("/x/config/muse/auth.json")
        );
        let relative = [("XDG_CONFIG_HOME", "config"), ("HOME", "/h")];
        assert_eq!(
            auth_file_path(&env_of(&relative)).unwrap(),
            PathBuf::from("/h/.config/muse/auth.json")
        );
        let home = [("HOME", "/h")];
        assert_eq!(
            auth_file_path(&env_of(&home)).unwrap(),
            PathBuf::from("/h/.config/muse/auth.json")
        );
        assert!(auth_file_path(&env_of(&[])).is_err());
    }

    #[test]
    fn a_missing_login_names_the_file_login_command() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("auth.json");
        for macos in [true, false] {
            let error = import_payload_from(&source, false, macos, "work").unwrap_err().to_string();
            assert!(error.contains("no Muse login found"), "{error}");
            assert!(
                error.contains("TBH_CREDENTIAL_BACKEND=file muse login"),
                "{error}"
            );
            assert!(
                error.contains("ah credentials import muse work --secret-file"),
                "{error}"
            );
            assert_eq!(error.contains("Keychain"), macos, "{error}");
        }
        // A file the operator named must exist.
        let error = import_payload_from(&source, true, false, "work").unwrap_err();
        assert!(format!("{error:#}").contains("read "), "{error:#}");
    }

    #[test]
    fn a_logged_out_file_is_refused_with_the_hint() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("auth.json");
        std::fs::write(&source, r#"{"schema_version":1,"providers":{}}"#).unwrap();
        let error = import_payload_from(&source, false, false, "w").unwrap_err().to_string();
        assert!(error.contains("holds no Meta credential"), "{error}");
        assert!(error.contains("--secret-file"), "{error}");
    }

    #[test]
    fn refusals_never_quote_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("auth.json");
        let secret = "muse-unit-secret-value";
        for body in [
            format!(
                "{{\"schema_version\":2,\"providers\":{{\"meta\":{{\"api_key\":\"{secret}\"}}}}}}"
            ),
            format!(
                "{{\"schema_version\":1,\"providers\":{{\"meta\":{{\"token\":\"{secret}\"}}}}}}"
            ),
            format!("{{\"schema_version\":1, \"providers\": {secret}"),
            format!(
                "{{\"schema_version\":1,\"providers\":{{\"meta\":{{\"api_key\":\"{PLACEHOLDER_REFRESH_TOKEN}\"}}}}}}"
            ),
        ] {
            std::fs::write(&source, &body).unwrap();
            let error = format!(
                "{:#}",
                import_payload_from(&source, false, false, "w").unwrap_err()
            );
            assert!(!error.contains(secret), "{error}");
        }
    }

    #[test]
    fn a_login_is_read_verbatim() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("auth.json");
        let meta = json!({
            "mechanism": "oauth",
            "obtained_via": "device_code",
            "access_token": "at",
            "refresh_token": "rt",
            "api_key": "minted",
            "user_email": "u@example.invalid"
        });
        std::fs::write(
            &source,
            serde_json::to_vec(&muse_login::auth_file_from_meta_entry(&meta)).unwrap(),
        )
        .unwrap();
        assert_eq!(
            import_payload_from(&source, true, false, "w").unwrap(),
            meta
        );
    }

    #[test]
    fn api_key_answers_are_checked() {
        assert_eq!(
            api_key_payload_from_answer(" key-1 ").unwrap(),
            json!({"api_key": "key-1"})
        );
        assert!(api_key_payload_from_answer("").is_err());
        assert!(api_key_payload_from_answer("a b").is_err());
        assert!(api_key_payload_from_answer(PLACEHOLDER_REFRESH_TOKEN).is_err());
    }
}
