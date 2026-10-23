// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The installation credential and the consent receipt
//! (`specs/Breakage-Ingestion-API.md` § Installation credential).
//!
//! `$STATE/agent-harbor/breakage-reports/installation.json` holds the
//! installation token (`ahbr1.<id>.<secret>`), the consent receipt and,
//! once the service refused the credential, why sending stopped. It is not in
//! `accounts.toml` or the credential vault: it can only submit reports and
//! delete itself, and keeping it out keeps the vault's sync and threat model
//! unchanged. It follows the credential storage conventions of
//! `ah-credentials` (`storage.rs`): a `0700` directory, the file written to a
//! fresh `0600` temporary file (created exclusively, so a planted symlink is
//! not followed) and renamed into place, so a reader never sees half a file.
//!
//! The token is never printed: [`InstallationToken`]'s `Debug` is redacted,
//! it has no `Display`, and only the HTTP transport reads its value.

use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::consent::ConsentReceipt;
use super::local_log::LocalLog;

/// The credential file's name in the state directory.
pub const INSTALLATION_FILE: &str = "installation.json";

/// The token format's name and version.
const TOKEN_PREFIX: &str = "ahbr1";
/// 32 lower-case hexadecimal digits: the 128-bit installation id.
const TOKEN_ID_LEN: usize = 32;
/// 43 base64url characters without padding: the 256-bit secret.
const TOKEN_SECRET_LEN: usize = 43;
/// The largest credential file read; a real one is about 200 bytes.
const MAX_FILE_BYTES: u64 = 64 * 1024;

/// Why a string is not an installation token. It never holds the string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not an installation token (ahbr1.<32 hex>.<43 base64url>)")]
pub struct TokenFormatError;

/// An installation token, `ahbr1.<id>.<secret>` (spec § Authentication).
///
/// Parsed with the service's grammar, so the client never stores or sends a
/// value the service would refuse as malformed: the id is 32 lower-case hex
/// digits and the secret 43 base64url characters whose last one carries no
/// stray bits (RFC 4648 §5, canonical unpadded encoding of 32 bytes).
#[derive(Clone, PartialEq, Eq)]
pub struct InstallationToken(String);

impl InstallationToken {
    /// Parse a token.
    pub fn parse(text: &str) -> Result<Self, TokenFormatError> {
        let mut parts = text.split('.');
        let (Some(prefix), Some(id), Some(secret), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(TokenFormatError);
        };
        let id_ok = id.len() == TOKEN_ID_LEN
            && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        let secret_ok = secret.len() == TOKEN_SECRET_LEN
            && secret.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            // 43 characters carry 258 bits for 256: the last character's low
            // two bits must be zero, i.e. its index is a multiple of 4.
            && secret.bytes().last().is_some_and(|b| base64url_index(b).is_multiple_of(4));
        if prefix != TOKEN_PREFIX || !id_ok || !secret_ok {
            return Err(TokenFormatError);
        }
        Ok(Self(text.to_string()))
    }

    /// The bearer value. Only the transport reads it.
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

/// The index of a base64url character (RFC 4648 Table 2), for a character
/// already known to be in the alphabet.
fn base64url_index(byte: u8) -> u8 {
    match byte {
        b'A'..=b'Z' => byte - b'A',
        b'a'..=b'z' => byte - b'a' + 26,
        b'0'..=b'9' => byte - b'0' + 52,
        b'-' => 62,
        _ => 63,
    }
}

impl std::fmt::Debug for InstallationToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InstallationToken(<redacted>)")
    }
}

impl Serialize for InstallationToken {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for InstallationToken {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        // The error names the grammar, never the value.
        InstallationToken::parse(&text).map_err(serde::de::Error::custom)
    }
}

/// Why the sender stopped. Recorded in the installation file so that a
/// restart does not try again: sending resumes only after
/// `ah breakage-reports enable` registers a new installation (spec § Sending).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoppedReason {
    /// `401 installation_credential_invalid`: the local file is damaged.
    InstallationCredentialInvalid,
    /// `401 installation_credential_missing`.
    InstallationCredentialMissing,
    /// `401 installation_unknown` again after re-registering once.
    InstallationUnknown,
    /// `403 installation_revoked`: the maintainers revoked it for abuse.
    InstallationRevoked,
}

impl StoppedReason {
    /// The service's reason code.
    pub const fn as_str(self) -> &'static str {
        match self {
            StoppedReason::InstallationCredentialInvalid => "installation_credential_invalid",
            StoppedReason::InstallationCredentialMissing => "installation_credential_missing",
            StoppedReason::InstallationUnknown => "installation_unknown",
            StoppedReason::InstallationRevoked => "installation_revoked",
        }
    }
}

/// The contents of the installation file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallationRecord {
    /// The installation token.
    pub token: InstallationToken,
    /// The operator's consent.
    pub consent: ConsentReceipt,
    /// Set once the service refused the credential for good.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<StoppedReason>,
}

/// A failure to read or write the state directory. It names the operation and
/// the error kind, never file contents.
#[derive(Debug, thiserror::Error)]
pub enum StateError {
    /// An I/O operation failed.
    #[error("breakage reports state: {operation} failed: {source}")]
    Io {
        /// What was being done.
        operation: &'static str,
        /// The I/O error.
        #[source]
        source: io::Error,
    },
    /// The installation file is not a regular file (a symlink, a directory).
    #[error("breakage reports state: {INSTALLATION_FILE} is not a regular file")]
    NotAFile,
    /// The installation file does not parse (or is larger than 64 KiB).
    #[error("breakage reports state: {INSTALLATION_FILE} is malformed")]
    Malformed,
}

fn io_error(operation: &'static str) -> impl FnOnce(io::Error) -> StateError {
    move |source| StateError::Io { operation, source }
}

/// The default state directory, `$XDG_STATE_HOME/agent-harbor/breakage-reports`
/// or `~/.local/state/agent-harbor/breakage-reports`, as the other AH state
/// directories (`ah-cli`'s `llm_proxy_client::default_state_dir`). `None`
/// without either variable. The daemon (BI5b) passes its own directory.
pub fn default_state_dir() -> Option<PathBuf> {
    let non_empty = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    if let Some(state) = non_empty("XDG_STATE_HOME") {
        return Some(PathBuf::from(state).join("agent-harbor/breakage-reports"));
    }
    let home = non_empty("HOME").or_else(|| non_empty("USERPROFILE"))?;
    Some(PathBuf::from(home).join(".local/state/agent-harbor/breakage-reports"))
}

/// The state directory: the installation file and the local log.
#[derive(Debug, Clone)]
pub struct InstallationStore {
    dir: PathBuf,
}

impl InstallationStore {
    /// The store in `dir` (created on the first write).
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The state directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The installation file's path.
    pub fn installation_path(&self) -> PathBuf {
        self.dir.join(INSTALLATION_FILE)
    }

    /// The local log in this directory.
    pub fn log(&self) -> LocalLog {
        LocalLog::new(&self.dir)
    }

    /// The installation file, or `None` when there is none.
    ///
    /// On Unix a file readable by the group or others is first narrowed back
    /// to `0600`: the token stays private even after a careless copy.
    pub fn load(&self) -> Result<Option<InstallationRecord>, StateError> {
        let path = self.installation_path();
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io_error("stat the installation file")(error)),
        };
        if !metadata.is_file() {
            return Err(StateError::NotAFile);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            if metadata.permissions().mode() & 0o077 != 0 {
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
                    .map_err(io_error("narrow the installation file's permissions"))?;
            }
        }
        let mut bytes = Vec::new();
        fs::File::open(&path)
            .map_err(io_error("open the installation file"))?
            .take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(io_error("read the installation file"))?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(StateError::Malformed);
        }
        serde_json::from_slice(&bytes).map(Some).map_err(|_| StateError::Malformed)
    }

    /// Write the installation file atomically with mode `0600`.
    pub fn save(&self, record: &InstallationRecord) -> Result<(), StateError> {
        let bytes = serde_json::to_vec_pretty(record).map_err(|_| StateError::Malformed)?;
        create_private_dir(&self.dir)?;
        let temp = self.dir.join(format!(
            ".{INSTALLATION_FILE}.tmp-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        let result = write_private_file(&temp, &bytes)
            .and_then(|()| fs::rename(&temp, self.installation_path()).map_err(io_error("rename")));
        if result.is_err() {
            // Best effort: the temporary file is ours and must not linger.
            let _ = fs::remove_file(&temp);
        }
        result
    }

    /// Delete the installation file. `true` when there was one.
    pub fn delete(&self) -> Result<bool, StateError> {
        match fs::remove_file(self.installation_path()) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(io_error("delete the installation file")(error)),
        }
    }
}

/// A suffix that differs between two saves in one process.
fn unique_suffix() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Create `dir` (and its parents) with mode `0700` for the leaf.
///
/// On Unix a leaf that already exists with group or other permission bits
/// (created by hand, or by an older build) is narrowed back to `0700`, so the
/// directory holding the token is private whoever created it.
pub(crate) fn create_private_dir(dir: &Path) -> Result<(), StateError> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(dir).map_err(io_error("create the state directory"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        // `symlink_metadata`: a symlinked state directory is left alone
        // rather than having its target's mode changed.
        let metadata = fs::symlink_metadata(dir).map_err(io_error("stat the state directory"))?;
        if metadata.is_dir() && metadata.permissions().mode() & 0o077 != 0 {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
                .map_err(io_error("narrow the state directory's permissions"))?;
        }
    }
    Ok(())
}

/// Create `path` exclusively with mode `0600` and write `bytes` durably.
fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), StateError> {
    let mut options = fs::OpenOptions::new();
    // `create_new` is O_CREAT | O_EXCL: it never follows a symlink planted at
    // the temporary name.
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(io_error("create the temporary file"))?;
    file.write_all(bytes).map_err(io_error("write the temporary file"))?;
    file.sync_all().map_err(io_error("sync the temporary file"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A syntactically valid token assembled at run time.
    fn token_text(id_digit: char, secret_char: char) -> String {
        let id: String = std::iter::repeat_n(id_digit, TOKEN_ID_LEN).collect();
        let mut secret: String = std::iter::repeat_n(secret_char, TOKEN_SECRET_LEN - 1).collect();
        secret.push('A');
        [TOKEN_PREFIX, &id, &secret].join(".")
    }

    #[test]
    fn token_grammar_is_strict_and_debug_is_redacted() {
        let text = token_text('a', 'x');
        let token = InstallationToken::parse(&text).expect("valid");
        assert_eq!(format!("{token:?}"), "InstallationToken(<redacted>)");
        let mut bad_tail = text.clone();
        bad_tail.pop();
        bad_tail.push('B');
        for refused in [
            token_text('A', 'x'),
            format!("{text}.extra"),
            text.replacen(TOKEN_PREFIX, "ahbr2", 1),
            bad_tail,
            text[..text.len() - 1].to_string(),
        ] {
            assert_eq!(InstallationToken::parse(&refused), Err(TokenFormatError));
        }
    }
}
