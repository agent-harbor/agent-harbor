// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The decision service: the Linux decision helper of
//! `specs/Interactive-Login-Requests.md` APR-AREQ12, inside the key-custody
//! broker (APR-AREQ14).
//!
//! An approval front-end's **decision key** is a P-256 key the TPM creates and
//! holds ([`DecisionTpm`]). The broker keeps only what the TPM needs to load
//! it again: its public area, its private area (encrypted by the TPM under its
//! storage parent, loadable on this TPM alone) and the key's auth value, in a
//! `0600` file of the broker's state directory. The auth value never leaves
//! the broker, so a process that reaches the TPM (APR-AREQ13's `tss` group)
//! cannot use the key without the broker's file.
//!
//! The service signs only after polkit has authenticated the person for
//! [`DECIDE_ACTION_ID`] with the requesting process as the subject
//! ([`PersonCheck`]). The action is `auth_self` with nothing retained, so every
//! signature asks again. The broker has verified the requesting process
//! before any request reaches this service (a pinned Agent Harbor executable
//! of the served user, untraced; [`crate::linux::broker`]).
//!
//! No answer carries anything but a key's public half, a signature, or a
//! refusal.

use std::io;
use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use crate::protocol::{Refusal, RefusalCode, Request, Response};

/// The polkit action a decision signature is authorized by (APR-AREQ12,
/// APR-AREQ15).
pub const DECIDE_ACTION_ID: &str = "dev.agentharbor.approvals.decide";

/// The longest front-end name accepted, as the server's.
pub const MAX_NAME_LEN: usize = 64;

/// A decision key as the broker keeps it: enough for the TPM to load and use
/// it, and its public half.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredDecisionKey {
    public_key: Vec<u8>,
    tpm_public: Vec<u8>,
    tpm_private: Vec<u8>,
    auth: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for StoredDecisionKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredDecisionKey")
            .field("public_key", &hex::encode(&self.public_key))
            .finish_non_exhaustive()
    }
}

impl StoredDecisionKey {
    /// A key: its public half (uncompressed SEC1), the TPM's marshalled
    /// public and private areas, and its auth value.
    pub fn new(
        public_key: Vec<u8>,
        tpm_public: Vec<u8>,
        tpm_private: Vec<u8>,
        auth: Vec<u8>,
    ) -> Self {
        Self {
            public_key,
            tpm_public,
            tpm_private,
            auth: Zeroizing::new(auth),
        }
    }

    /// Its public half: a P-256 point, uncompressed SEC1.
    pub fn public_key(&self) -> &[u8] {
        &self.public_key
    }

    /// The TPM's marshalled public area.
    pub fn tpm_public(&self) -> &[u8] {
        &self.tpm_public
    }

    /// The TPM's private area, encrypted under its storage parent.
    pub fn tpm_private(&self) -> &[u8] {
        &self.tpm_private
    }

    /// Its auth value.
    pub fn auth(&self) -> &[u8] {
        &self.auth
    }
}

/// The TPM side: create a decision key, and sign a SHA-256 digest with one.
pub trait DecisionTpm: Send + Sync {
    /// Create a P-256 signing key (ECDSA, SHA-256) under a fresh random auth
    /// value.
    fn create(&self) -> Result<StoredDecisionKey, Refusal>;
    /// Sign `digest` with `key`: the 64-byte `r || s`.
    fn sign(&self, key: &StoredDecisionKey, digest: &[u8; 32]) -> Result<[u8; 64], Refusal>;
}

/// polkit: authenticate the person for [`DECIDE_ACTION_ID`], with process
/// `pid` as the subject.
pub trait PersonCheck: Send + Sync {
    /// `Ok` only when polkit authenticated the person just now; `prompt` says
    /// what they are confirming.
    fn confirm(&self, pid: i32, prompt: &str) -> Result<(), Refusal>;
}

/// The decision service: a directory of key files, the TPM and polkit.
pub struct DecisionService {
    dir: PathBuf,
    tpm: Box<dyn DecisionTpm>,
    person: Box<dyn PersonCheck>,
}

impl DecisionService {
    /// A service keeping its key files in `dir` (created `0700` if missing).
    ///
    /// On Windows it refuses to start ([`unsupported_on_this_platform`])
    /// until owner-only protection of its key files exists there; the store
    /// itself is retired (LAC-M7).
    pub fn new(
        dir: &Path,
        tpm: Box<dyn DecisionTpm>,
        person: Box<dyn PersonCheck>,
    ) -> io::Result<Self> {
        #[cfg(not(unix))]
        {
            let _ = (dir, tpm, person);
            Err(unsupported_on_this_platform())
        }
        #[cfg(unix)]
        {
            Self::new_owner_only(dir, tpm, person)
        }
    }

    #[cfg(unix)]
    fn new_owner_only(
        dir: &Path,
        tpm: Box<dyn DecisionTpm>,
        person: Box<dyn PersonCheck>,
    ) -> io::Result<Self> {
        use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
        if !dir.is_dir() {
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        }
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        Ok(Self {
            dir: dir.to_path_buf(),
            tpm,
            person,
        })
    }

    /// Answer a decision request from verified process `pid`. Any other
    /// request is refused `malformed`.
    pub fn handle(&self, pid: i32, request: &Request) -> Response {
        let answer = match request {
            Request::DecisionCreate { name } => self.create(name),
            Request::DecisionSign {
                name,
                message,
                prompt,
            } => self.sign(pid, name, message, prompt),
            Request::DecisionDelete { name } => self.delete(name),
            _ => Err(Refusal::new(
                RefusalCode::Malformed,
                "not a decision request",
            )),
        };
        answer.unwrap_or_else(Response::Refused)
    }

    fn create(&self, name: &str) -> Result<Response, Refusal> {
        let path = self.key_path(name)?;
        if path.exists() {
            return Err(exists(name));
        }
        let key = self.tpm.create()?;
        write_new(&self.dir, &path, encode_key(&key).as_bytes()).map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                exists(name)
            } else {
                Refusal::new(
                    RefusalCode::InspectionFailed,
                    format!("cannot store the decision key of {name}: {error}"),
                )
            }
        })?;
        Ok(Response::DecisionKey(key.public_key().to_vec()))
    }

    fn sign(
        &self,
        pid: i32,
        name: &str,
        message: &[u8],
        prompt: &str,
    ) -> Result<Response, Refusal> {
        use sha2::{Digest as _, Sha256};
        let key = self.load(name)?;
        self.person.confirm(pid, prompt)?;
        let digest: [u8; 32] = Sha256::digest(message).into();
        let signature = self.tpm.sign(&key, &digest)?;
        Ok(Response::Signature(signature.to_vec()))
    }

    fn delete(&self, name: &str) -> Result<Response, Refusal> {
        let path = self.key_path(name)?;
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(Response::Done),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Response::Done),
            Err(error) => Err(Refusal::new(
                RefusalCode::InspectionFailed,
                format!("cannot delete the decision key of {name}: {error}"),
            )),
        }
    }

    fn load(&self, name: &str) -> Result<StoredDecisionKey, Refusal> {
        let path = self.key_path(name)?;
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => Zeroizing::new(text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(Refusal::new(
                    RefusalCode::NoDecisionKey,
                    format!("no decision key for front-end {name}"),
                ));
            }
            Err(error) => {
                return Err(Refusal::new(
                    RefusalCode::InspectionFailed,
                    format!("cannot read the decision key of {name}: {error}"),
                ));
            }
        };
        decode_key(&text).ok_or_else(|| {
            Refusal::new(
                RefusalCode::NoDecisionKey,
                format!("the decision key file of {name} is damaged"),
            )
        })
    }

    /// The key file of `name`, refusing a name that is not a plain front-end
    /// name (so no name reaches outside the directory).
    fn key_path(&self, name: &str) -> Result<PathBuf, Refusal> {
        if !is_plain_name(name) {
            return Err(Refusal::new(
                RefusalCode::Malformed,
                "a front-end name needs 1..=64 ASCII letters, digits, '-', '_' or '.'",
            ));
        }
        Ok(self.dir.join(format!("{name}.key")))
    }
}

fn exists(name: &str) -> Refusal {
    Refusal::new(
        RefusalCode::DecisionKeyExists,
        format!("a decision key for front-end {name} exists already"),
    )
}

/// The key file's text: four labelled hex lines.
fn encode_key(key: &StoredDecisionKey) -> Zeroizing<String> {
    Zeroizing::new(format!(
        "ah-decision-key-v1\npublic-key {}\ntpm-public {}\ntpm-private {}\nauth {}\n",
        hex::encode(key.public_key()),
        hex::encode(key.tpm_public()),
        hex::encode(key.tpm_private()),
        hex::encode(key.auth()),
    ))
}

fn decode_key(text: &str) -> Option<StoredDecisionKey> {
    let mut lines = text.lines();
    if lines.next()? != "ah-decision-key-v1" {
        return None;
    }
    let mut field = |label: &str| -> Option<Vec<u8>> {
        hex::decode(lines.next()?.strip_prefix(label)?.strip_prefix(' ')?).ok()
    };
    let public_key = field("public-key")?;
    let tpm_public = field("tpm-public")?;
    let tpm_private = field("tpm-private")?;
    let auth = field("auth")?;
    Some(StoredDecisionKey::new(
        public_key,
        tpm_public,
        tpm_private,
        auth,
    ))
}

/// The message of the error the decision key store refuses to start with on
/// Windows.
pub const UNSUPPORTED_ON_THIS_PLATFORM: &str =
    "the decision key store is not supported on Windows yet";

/// The error, of kind [`io::ErrorKind::Unsupported`], that the decision key
/// store refuses with on Windows ([`UNSUPPORTED_ON_THIS_PLATFORM`]).
pub fn unsupported_on_this_platform() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, UNSUPPORTED_ON_THIS_PLATFORM)
}

/// Write `text` to `path` as a new `0600` file, refusing one that exists:
/// written to a temporary file in `dir`, then hard-linked into place, which
/// fails when `path` exists. Refuses on Windows
/// ([`unsupported_on_this_platform`]).
#[cfg(not(unix))]
pub(crate) fn write_new(dir: &Path, path: &Path, text: &[u8]) -> io::Result<()> {
    let _ = (dir, path, text);
    Err(unsupported_on_this_platform())
}

/// Write `text` to `path` as a new `0600` file, refusing one that exists:
/// written to a temporary file in `dir`, then hard-linked into place, which
/// fails when `path` exists.
#[cfg(unix)]
pub(crate) fn write_new(dir: &Path, path: &Path, text: &[u8]) -> io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut nonce = [0u8; 8];
    getrandom::fill(&mut nonce).map_err(|error| io::Error::other(error.to_string()))?;
    let temp = dir.join(format!(".new-{}", hex::encode(nonce)));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(text)?;
        file.sync_all()?;
        std::fs::hard_link(&temp, path)
    })();
    let _ = std::fs::remove_file(&temp);
    result
}

/// Whether `name` is a plain front-end name, as the server's: 1..=64 ASCII
/// letters, digits, `-`, `_` or `.`, and not `.` or `..`, so it names a file
/// in a key directory and nothing outside it.
pub fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_LEN
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// Whether a request is one of the decision service's.
pub fn is_decision_request(request: &Request) -> bool {
    matches!(
        request,
        Request::DecisionCreate { .. }
            | Request::DecisionSign { .. }
            | Request::DecisionDelete { .. }
    )
}

/// The refusal a custodian without a decision service answers a decision
/// request with.
pub fn no_decision_service() -> Response {
    Response::Refused(Refusal::new(
        RefusalCode::NoTpm,
        "this custodian holds no decision keys (APR-AREQ14)",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A TPM and a polkit that are never reached: the service refuses
    /// before it would use either.
    struct Unreached;

    impl DecisionTpm for Unreached {
        fn create(&self) -> Result<StoredDecisionKey, Refusal> {
            unreachable!("the decision key store refused to start")
        }
        fn sign(&self, _: &StoredDecisionKey, _: &[u8; 32]) -> Result<[u8; 64], Refusal> {
            unreachable!("the decision key store refused to start")
        }
    }

    impl PersonCheck for Unreached {
        fn confirm(&self, _: i32, _: &str) -> Result<(), Refusal> {
            unreachable!("the decision key store refused to start")
        }
    }

    /// On Windows the store refuses to start, by name, and creates no key
    /// directory or key file.
    #[cfg(windows)]
    #[test]
    fn the_decision_key_store_refuses_to_start_on_windows() {
        let parent = tempfile::tempdir().expect("tempdir");
        let dir = parent.path().join("decision-keys");
        let refused = DecisionService::new(&dir, Box::new(Unreached), Box::new(Unreached))
            .err()
            .expect("the store must refuse on Windows");
        assert_eq!(refused.kind(), io::ErrorKind::Unsupported);
        assert_eq!(refused.to_string(), UNSUPPORTED_ON_THIS_PLATFORM);
        assert!(
            !dir.exists(),
            "a refused store must create no key directory"
        );
        let written = write_new(parent.path(), &parent.path().join("key"), b"secret")
            .expect_err("no key file may be written on Windows");
        assert_eq!(written.kind(), io::ErrorKind::Unsupported);
        assert!(!parent.path().join("key").exists());
    }

    /// On Unix the store starts and keeps its key directory `0700`.
    #[cfg(unix)]
    #[test]
    fn the_decision_key_store_keeps_its_directory_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let parent = tempfile::tempdir().expect("tempdir");
        let dir = parent.path().join("decision-keys");
        DecisionService::new(&dir, Box::new(Unreached), Box::new(Unreached))
            .expect("the store starts");
        let mode = std::fs::metadata(&dir).expect("key directory").permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
}
