// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The host-only secret store of a login-session desktop session (SEC-828,
//! `specs/Computer-Use/Login-Session-Gate.md` § "Secret store").
//!
//! A macOS `local` desktop session is reachable only through its gate
//! ([`super::gate`]), which admits a request only when it carries the
//! session's client token and asks for a path under the session's gate base
//! path. Those two values ([`GateSecret`]) and the WebDriverAgent token live
//! in the host's memory and here, in `<state root>/desktop-sessions/<id>/`:
//!
//! - `<state root>` is Agent Harbor's state root
//!   ([`ah_domain_types::ah_state_base_dir`]); `desktop-sessions`
//!   ([`DESKTOP_SESSIONS_DIR_NAME`]) is one of the sensitive state entries
//!   every sandbox profile hides, whether or not it exists yet.
//! - `desktop-sessions` and each session directory are `0700` directories of
//!   this user; one with another owner, wider permissions, or that is a
//!   symbolic link is refused rather than used, never changed.
//! - The files are `0600`, created exclusively without following a symbolic
//!   link (`O_CREAT|O_EXCL|O_NOFOLLOW`). A reader refuses a symbolic link, a
//!   file that is not a regular file, one owned by another user or open to
//!   any other user, and one longer than [`MAX_SECRET_FILE_BYTES`].
//!
//! Every secret is 256 bits from the operating system's CSPRNG
//! (`getrandom(2)` / `getentropy(3)` through [`rand_core::OsRng`]); if it
//! fails, generation fails instead of falling back. Values carrying a secret
//! redact it in their `Debug` output, and no error message names a secret.

use std::fmt;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use ah_domain_types::agent_harbor_state::DESKTOP_SESSIONS_DIR_NAME;
use ah_domain_types::private_dir::{
    check_private_dir, effective_uid, ensure_private_dir, is_single_component, open_owned_file,
    replace_private_file, write_new_private_file,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

/// The file holding the gate's origin, base path and client token, and the
/// lifecycle host's identity. Written once per session.
pub const GATE_FILE_NAME: &str = "gate.json";

/// The file holding the current WebDriverAgent token; replaced at each
/// Appium start.
pub const WDA_TOKEN_FILE_NAME: &str = "wda.token";

/// The longest secret-store file a reader accepts.
pub const MAX_SECRET_FILE_BYTES: u64 = 4096;

/// Random bytes in each secret (256 bits).
pub const SECRET_BYTES: usize = 32;

/// The prefix of a base path; 64 lowercase hex digits follow it.
pub const BASE_PATH_PREFIX: &str = "/ah-";

/// The version of `gate.json` this code writes and reads.
const GATE_FILE_VERSION: u32 = 1;

/// The longest session id accepted as a store directory name.
const MAX_SESSION_ID_LEN: usize = 128;

/// What a refused store answers: the path and the reason, never a secret.
fn refused(path: &Path, why: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("{} {why}", path.display()),
    )
}

fn invalid(path: &Path, why: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{} {why}", path.display()),
    )
}

/// 64 lowercase hex digits of 256 fresh bits from the OS CSPRNG.
pub fn random_hex_secret() -> io::Result<Zeroizing<String>> {
    use rand_core::RngCore;
    let mut bytes = Zeroizing::new([0u8; SECRET_BYTES]);
    rand_core::OsRng.try_fill_bytes(&mut bytes[..]).map_err(|error| {
        io::Error::other(format!(
            "the operating system's random source failed: {error}"
        ))
    })?;
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut hex = Zeroizing::new(String::with_capacity(SECRET_BYTES * 2));
    for byte in bytes.iter() {
        hex.push(char::from(DIGITS[usize::from(byte >> 4)]));
        hex.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    Ok(hex)
}

/// Whether `value` is exactly 64 lowercase hex digits.
pub fn is_hex_secret(value: &str) -> bool {
    value.len() == SECRET_BYTES * 2
        && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Whether `value` is a base path: [`BASE_PATH_PREFIX`] and 64 lowercase hex
/// digits.
pub fn is_base_path(value: &str) -> bool {
    value.strip_prefix(BASE_PATH_PREFIX).is_some_and(is_hex_secret)
}

/// A session's client token and gate base path. `Debug` shows neither.
#[derive(Clone)]
pub struct GateSecret {
    token: Zeroizing<String>,
    base_path: Zeroizing<String>,
}

impl GateSecret {
    /// A fresh client token and gate base path, each 256 CSPRNG bits.
    pub fn generate() -> io::Result<Self> {
        let token = random_hex_secret()?;
        let hex = random_hex_secret()?;
        let mut base_path =
            Zeroizing::new(String::with_capacity(BASE_PATH_PREFIX.len() + hex.len()));
        base_path.push_str(BASE_PATH_PREFIX);
        base_path.push_str(&hex);
        Ok(Self { token, base_path })
    }

    /// A secret from stored values; `None` unless the token is 64 lowercase
    /// hex digits and the base path is `/ah-` and 64 of them.
    pub fn from_parts(token: Zeroizing<String>, base_path: Zeroizing<String>) -> Option<Self> {
        (is_hex_secret(&token) && is_base_path(&base_path)).then_some(Self { token, base_path })
    }

    /// The client token (`X-AH-Desktop-Token`).
    pub fn token(&self) -> &str {
        &self.token
    }

    /// The gate base path (`/ah-<64 hex>`).
    pub fn base_path(&self) -> &str {
        &self.base_path
    }
}

impl fmt::Debug for GateSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GateSecret")
            .field("token", &"<redacted>")
            .field("base_path", &"<redacted>")
            .finish()
    }
}

/// The content of `gate.json`: the gate's origin (`http://127.0.0.1:<port>`,
/// not a secret), its secret, and the lifecycle host that runs it (pid and
/// start time, so a recycled pid is not mistaken for it).
#[derive(Clone)]
pub struct GateRecord {
    pub origin: String,
    pub secret: GateSecret,
    pub host_pid: u32,
    pub host_start_time: u64,
}

impl GateRecord {
    /// The gate's port, from its origin.
    pub fn port(&self) -> Option<u16> {
        gate_origin_port(&self.origin)
    }
}

impl fmt::Debug for GateRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GateRecord")
            .field("origin", &self.origin)
            .field("secret", &self.secret)
            .field("host_pid", &self.host_pid)
            .field("host_start_time", &self.host_start_time)
            .finish()
    }
}

/// The port of a gate origin, `http://127.0.0.1:<port>` exactly.
pub fn gate_origin_port(origin: &str) -> Option<u16> {
    let port = origin.strip_prefix("http://127.0.0.1:")?;
    if port.is_empty() || port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    port.parse::<u16>().ok().filter(|port| *port != 0)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct GateFile {
    version: u32,
    origin: String,
    base_path: String,
    token: String,
    host_pid: u32,
    host_start_time: u64,
}

/// The secret stores of one state root: `<state root>/desktop-sessions/`.
#[derive(Debug, Clone)]
pub struct SecretStore {
    sessions_dir: PathBuf,
}

impl SecretStore {
    /// The stores under `state_root`.
    pub fn under_state_root(state_root: &Path) -> Self {
        Self {
            sessions_dir: state_root.join(DESKTOP_SESSIONS_DIR_NAME),
        }
    }

    /// The stores under this process's state root
    /// ([`ah_domain_types::ah_state_base_dir`]), which must be absolute.
    pub fn for_this_user() -> io::Result<Self> {
        let root = ah_domain_types::ah_state_base_dir().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Agent Harbor's state directory cannot be determined (no HOME or AH_HOME)",
            )
        })?;
        Self::under_absolute_state_root(&root)
    }

    /// The stores under `state_root`, which must be absolute: a relative root
    /// (a relative `AH_HOME`) would put the store wherever the process
    /// happens to run.
    pub fn under_absolute_state_root(state_root: &Path) -> io::Result<Self> {
        if !state_root.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "Agent Harbor's state directory {} is not an absolute path",
                    state_root.display()
                ),
            ));
        }
        Ok(Self::under_state_root(state_root))
    }

    /// `<state root>/desktop-sessions`.
    pub fn sessions_dir(&self) -> &Path {
        &self.sessions_dir
    }

    fn session_path(&self, session_id: &str) -> io::Result<PathBuf> {
        let plain = session_id.len() <= MAX_SESSION_ID_LEN
            && is_single_component(session_id)
            && session_id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
        if !plain {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{session_id:?} is not a desktop session id"),
            ));
        }
        Ok(self.sessions_dir.join(session_id))
    }

    /// Create the store of a new session: `desktop-sessions` is created
    /// `0700` or verified private, and the session's directory is created
    /// `0700` and must not exist yet (a store is never reused).
    pub fn create_session(&self, session_id: &str) -> io::Result<SessionSecrets> {
        let dir = self.session_path(session_id)?;
        if let Some(root) = self.sessions_dir.parent() {
            if std::fs::symlink_metadata(root).is_err() {
                let mut builder = std::fs::DirBuilder::new();
                builder.recursive(true);
                std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
                builder.create(root)?;
            }
        }
        ensure_private_dir(&self.sessions_dir)?;
        let mut builder = std::fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&dir).map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                refused(
                    &dir,
                    "already exists; a desktop session's secret store is never reused",
                )
            } else {
                error
            }
        })?;
        check_private_dir(&dir)?;
        Ok(SessionSecrets { dir })
    }

    /// Open an existing session's store; both directories must be private.
    pub fn open_session(&self, session_id: &str) -> io::Result<SessionSecrets> {
        let dir = self.session_path(session_id)?;
        check_private_dir(&self.sessions_dir)?;
        check_private_dir(&dir)?;
        Ok(SessionSecrets { dir })
    }

    /// Remove a session's store. A missing store is not an error; one that
    /// is not a private directory is refused and left as it is.
    pub fn remove_session(&self, session_id: &str) -> io::Result<()> {
        let dir = self.session_path(session_id)?;
        match std::fs::symlink_metadata(&dir) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
            Ok(_) => {}
        }
        check_private_dir(&self.sessions_dir)?;
        check_private_dir(&dir)?;
        std::fs::remove_dir_all(&dir)
    }
}

/// One session's store directory.
#[derive(Debug, Clone)]
pub struct SessionSecrets {
    dir: PathBuf,
}

impl SessionSecrets {
    /// The session's store directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The path of `wda.token`: the only value that travels in an environment
    /// (`AH_WDA_TOKEN_FILE`), never the token itself.
    pub fn wda_token_path(&self) -> PathBuf {
        self.dir.join(WDA_TOKEN_FILE_NAME)
    }

    /// Write `gate.json`, exclusively: a session's gate record is written
    /// once and never replaced.
    pub fn write_gate(&self, record: &GateRecord) -> io::Result<()> {
        if gate_origin_port(&record.origin).is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a gate origin is http://127.0.0.1:<port>",
            ));
        }
        let file = GateFile {
            version: GATE_FILE_VERSION,
            origin: record.origin.clone(),
            base_path: record.secret.base_path().to_string(),
            token: record.secret.token().to_string(),
            host_pid: record.host_pid,
            host_start_time: record.host_start_time,
        };
        let bytes = serde_json::to_vec(&file).map(Zeroizing::new);
        // The copies in `file` are wiped before it is dropped.
        let GateFile {
            base_path, token, ..
        } = file;
        drop(Zeroizing::new(base_path));
        drop(Zeroizing::new(token));
        let bytes = bytes.map_err(io::Error::other)?;
        write_new_private_file(&self.dir.join(GATE_FILE_NAME), &bytes)
    }

    /// Read and validate `gate.json`.
    pub fn read_gate(&self) -> io::Result<GateRecord> {
        let path = self.dir.join(GATE_FILE_NAME);
        let bytes = read_secret_file(&path)?;
        let file: GateFile = serde_json::from_slice(&bytes)
            .map_err(|_| invalid(&path, "is not a desktop session gate record"))?;
        let GateFile {
            version,
            origin,
            base_path,
            token,
            host_pid,
            host_start_time,
        } = file;
        let secret = GateSecret::from_parts(Zeroizing::new(token), Zeroizing::new(base_path))
            .ok_or_else(|| invalid(&path, "holds a malformed token or base path"))?;
        if version != GATE_FILE_VERSION || gate_origin_port(&origin).is_none() || host_pid == 0 {
            return Err(invalid(&path, "is not a desktop session gate record"));
        }
        Ok(GateRecord {
            origin,
            secret,
            host_pid,
            host_start_time,
        })
    }

    /// Write `wda.token` (replacing an earlier one) with a fresh token, and
    /// return the token.
    pub fn renew_wda_token(&self) -> io::Result<Zeroizing<String>> {
        let token = random_hex_secret()?;
        replace_private_file(&self.wda_token_path(), token.as_bytes())?;
        Ok(token)
    }

    /// Read and validate `wda.token`.
    pub fn read_wda_token(&self) -> io::Result<Zeroizing<String>> {
        let path = self.wda_token_path();
        let bytes = read_secret_file(&path)?;
        let token = std::str::from_utf8(&bytes)
            .ok()
            .filter(|token| is_hex_secret(token))
            .ok_or_else(|| invalid(&path, "is not a WebDriverAgent token"))?;
        Ok(Zeroizing::new(token.to_string()))
    }
}

/// Read a secret-store file: an owned regular file, not a symbolic link
/// ([`open_owned_file`], checked on the opened descriptor), with no group or
/// other permission bits, at most [`MAX_SECRET_FILE_BYTES`] long.
fn read_secret_file(path: &Path) -> io::Result<Zeroizing<Vec<u8>>> {
    use std::os::unix::fs::MetadataExt;
    let file = open_owned_file(path)?;
    let metadata = file.metadata()?;
    if metadata.uid() != effective_uid() {
        return Err(refused(path, "is not owned by this user"));
    }
    if metadata.mode() & 0o077 != 0 {
        return Err(refused(
            path,
            &format!(
                "is open to other users (mode {:o}; it must be 0600)",
                metadata.mode() & 0o7777
            ),
        ));
    }
    if metadata.len() > MAX_SECRET_FILE_BYTES {
        return Err(invalid(path, "is too long"));
    }
    let mut contents = Zeroizing::new(Vec::new());
    file.take(MAX_SECRET_FILE_BYTES + 1).read_to_end(&mut contents)?;
    if contents.len() as u64 > MAX_SECRET_FILE_BYTES {
        return Err(invalid(path, "is too long"));
    }
    Ok(contents)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
    }

    fn record(secret: GateSecret) -> GateRecord {
        GateRecord {
            origin: "http://127.0.0.1:47231".to_string(),
            secret,
            host_pid: 4242,
            host_start_time: 17,
        }
    }

    fn fresh() -> (tempfile::TempDir, SecretStore) {
        let temp = tempfile::tempdir().unwrap();
        let store = SecretStore::under_state_root(&temp.path().join("agent-harbor"));
        (temp, store)
    }

    /// A store is `desktop-sessions/<id>/`, both `0700`; its files are `0600`
    /// and read back as written; `gate.json` is written once, `wda.token` is
    /// replaced.
    #[test]
    fn a_store_is_owner_only_and_round_trips() {
        let (_temp, store) = fresh();
        assert!(store.sessions_dir().ends_with("agent-harbor/desktop-sessions"));
        let session = store.create_session("s-1").unwrap();
        assert_eq!(mode(store.sessions_dir()), 0o700);
        assert_eq!(mode(session.dir()), 0o700);

        let secret = GateSecret::generate().unwrap();
        session.write_gate(&record(secret.clone())).unwrap();
        let gate = session.dir().join(GATE_FILE_NAME);
        assert_eq!(mode(&gate), 0o600);
        assert!(
            session.write_gate(&record(secret.clone())).is_err(),
            "gate.json is created exclusively"
        );
        let read = store.open_session("s-1").unwrap().read_gate().unwrap();
        assert_eq!(read.secret.token(), secret.token());
        assert_eq!(read.secret.base_path(), secret.base_path());
        assert_eq!(read.origin, "http://127.0.0.1:47231");
        assert_eq!(read.port(), Some(47231));
        assert_eq!((read.host_pid, read.host_start_time), (4242, 17));

        let first = session.renew_wda_token().unwrap();
        assert_eq!(mode(&session.wda_token_path()), 0o600);
        let second = session.renew_wda_token().unwrap();
        assert_ne!(*first, *second);
        assert_eq!(*session.read_wda_token().unwrap(), *second);
        assert_eq!(mode(&session.wda_token_path()), 0o600);

        assert!(
            store.create_session("s-1").is_err(),
            "a session's store is never reused"
        );
        store.remove_session("s-1").unwrap();
        assert!(!session.dir().exists());
        store.remove_session("s-1").expect("removing a missing store");
    }

    /// Secrets are 64 lowercase hex digits (base paths `/ah-` and 64), and
    /// every generation differs: from each other and from the base path.
    #[test]
    fn two_generated_secrets_differ() {
        let a = GateSecret::generate().unwrap();
        let b = GateSecret::generate().unwrap();
        for secret in [&a, &b] {
            assert!(is_hex_secret(secret.token()), "{secret:?}");
            assert!(is_base_path(secret.base_path()), "{secret:?}");
            assert_ne!(
                &secret.base_path()[BASE_PATH_PREFIX.len()..],
                secret.token()
            );
        }
        assert_ne!(a.token(), b.token());
        assert_ne!(a.base_path(), b.base_path());

        let (_temp, store) = fresh();
        let one = store.create_session("one").unwrap();
        let two = store.create_session("two").unwrap();
        one.write_gate(&record(GateSecret::generate().unwrap())).unwrap();
        two.write_gate(&record(GateSecret::generate().unwrap())).unwrap();
        assert_ne!(
            one.read_gate().unwrap().secret.token(),
            two.read_gate().unwrap().secret.token(),
            "two stores hold different tokens"
        );
        assert_ne!(
            *one.renew_wda_token().unwrap(),
            *two.renew_wda_token().unwrap()
        );
    }

    /// The `Debug` of a secret, and of a record carrying one, shows no hex.
    #[test]
    fn debug_shows_no_secret() {
        let secret = GateSecret::generate().unwrap();
        let shown = format!("{secret:?} {:?} {secret:#?}", record(secret.clone()));
        assert!(!shown.contains(secret.token()), "{shown}");
        assert!(
            !shown.contains(&secret.base_path()[BASE_PATH_PREFIX.len()..]),
            "{shown}"
        );
        assert!(!shown.contains(&secret.token()[..8]), "{shown}");
        assert!(shown.contains("<redacted>"), "{shown}");
        assert!(
            shown.contains("47231"),
            "the origin is not a secret: {shown}"
        );
    }

    /// A `desktop-sessions` or session directory open to others (`0755`) is
    /// refused, never used or changed.
    #[test]
    fn an_open_directory_is_refused() {
        let (_temp, store) = fresh();
        store.create_session("s").unwrap();
        std::fs::set_permissions(store.sessions_dir(), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let err = store.open_session("s").expect_err("an open desktop-sessions");
        assert!(err.to_string().contains("open to other users"), "{err}");
        assert!(store.create_session("t").is_err());
        assert_eq!(mode(store.sessions_dir()), 0o755, "left as it was");
        std::fs::set_permissions(store.sessions_dir(), std::fs::Permissions::from_mode(0o700))
            .unwrap();

        let dir = store.sessions_dir().join("s");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            store.open_session("s").is_err(),
            "an open session directory"
        );
        assert!(store.remove_session("s").is_err());
        assert!(dir.exists());
    }

    /// A directory or file of another user is refused. Root owns `/` and
    /// `/etc/passwd`, so they stand for another user's, unless the test runs
    /// as root.
    #[test]
    fn another_users_directory_or_file_is_refused() {
        if effective_uid() == 0 {
            return;
        }
        let store = SecretStore {
            sessions_dir: PathBuf::from("/"),
        };
        let err = store.open_session("tmp").expect_err("root's directory");
        assert!(err.to_string().contains("not by this user"), "{err}");
        let passwd = Path::new("/etc/passwd");
        if passwd.exists() {
            assert!(read_secret_file(passwd).is_err());
        }
    }

    /// A symbolic link is never followed: not as `gate.json` (pointing at a
    /// valid record this user owns), not as `wda.token`, not as the session
    /// directory.
    #[test]
    fn a_symlinked_store_entry_is_refused() {
        let (temp, store) = fresh();
        let session = store.create_session("s").unwrap();
        let elsewhere = temp.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o700)).unwrap();
        let other = SessionSecrets {
            dir: elsewhere.clone(),
        };
        other.write_gate(&record(GateSecret::generate().unwrap())).unwrap();
        other.renew_wda_token().unwrap();
        assert!(other.read_gate().is_ok(), "the target itself is readable");

        std::os::unix::fs::symlink(
            elsewhere.join(GATE_FILE_NAME),
            session.dir().join(GATE_FILE_NAME),
        )
        .unwrap();
        assert!(session.read_gate().is_err(), "a symlinked gate.json");
        std::os::unix::fs::symlink(
            elsewhere.join(WDA_TOKEN_FILE_NAME),
            session.wda_token_path(),
        )
        .unwrap();
        assert!(session.read_wda_token().is_err(), "a symlinked wda.token");
        assert!(
            session.write_gate(&record(GateSecret::generate().unwrap())).is_err(),
            "gate.json is not written through a link"
        );

        std::os::unix::fs::symlink(&elsewhere, store.sessions_dir().join("linked")).unwrap();
        assert!(
            store.open_session("linked").is_err(),
            "a symlinked session directory"
        );
    }

    /// A store file open to others, too long, or malformed is refused.
    #[test]
    fn an_open_long_or_malformed_file_is_refused() {
        let (_temp, store) = fresh();
        let session = store.create_session("s").unwrap();
        session.write_gate(&record(GateSecret::generate().unwrap())).unwrap();
        let gate = session.dir().join(GATE_FILE_NAME);
        std::fs::set_permissions(&gate, std::fs::Permissions::from_mode(0o644)).unwrap();
        let err = session.read_gate().expect_err("a 0644 gate.json");
        assert!(err.to_string().contains("open to other users"), "{err}");
        std::fs::set_permissions(&gate, std::fs::Permissions::from_mode(0o600)).unwrap();
        session.read_gate().expect("the control: 0600 is read");

        let token = session.wda_token_path();
        for bad in [
            vec![b'a'; (MAX_SECRET_FILE_BYTES + 1) as usize],
            b"0123".to_vec(),
            vec![b'A'; 64],
            [vec![b'a'; 64], b"\n".to_vec()].concat(),
        ] {
            replace_private_file(&token, &bad).unwrap();
            assert!(
                session.read_wda_token().is_err(),
                "{:?}",
                String::from_utf8_lossy(&bad[..bad.len().min(8)])
            );
        }
        replace_private_file(&token, &[b'a'; 64]).unwrap();
        session.read_wda_token().expect("the control: 64 hex digits");

        let valid = GateSecret::generate().unwrap();
        for bad in [
            serde_json::json!({"version": 1, "origin": "http://127.0.0.1:47231", "basePath": valid.base_path(), "token": "abc", "hostPid": 1, "hostStartTime": 1}),
            serde_json::json!({"version": 1, "origin": "http://127.0.0.1:47231", "basePath": "/x", "token": valid.token(), "hostPid": 1, "hostStartTime": 1}),
            serde_json::json!({"version": 1, "origin": "http://example.com:47231", "basePath": valid.base_path(), "token": valid.token(), "hostPid": 1, "hostStartTime": 1}),
            serde_json::json!({"version": 2, "origin": "http://127.0.0.1:47231", "basePath": valid.base_path(), "token": valid.token(), "hostPid": 1, "hostStartTime": 1}),
            serde_json::json!({"version": 1, "origin": "http://127.0.0.1:47231", "basePath": valid.base_path(), "token": valid.token(), "hostPid": 1, "hostStartTime": 1, "extra": 1}),
        ] {
            replace_private_file(&gate, &serde_json::to_vec(&bad).unwrap()).unwrap();
            let err = session.read_gate().expect_err("malformed");
            assert!(!err.to_string().contains(valid.token()), "{err}");
        }
    }

    /// A relative state root is refused.
    #[test]
    fn a_relative_state_root_is_refused() {
        assert!(SecretStore::under_absolute_state_root(Path::new("ah-home")).is_err());
        assert!(SecretStore::under_absolute_state_root(Path::new("./x/agent-harbor")).is_err());
        let store = SecretStore::under_absolute_state_root(Path::new("/srv/ah")).unwrap();
        assert_eq!(store.sessions_dir(), Path::new("/srv/ah/desktop-sessions"));
    }

    /// Session ids are plain single path components.
    #[test]
    fn session_ids_are_plain_components() {
        let (_temp, store) = fresh();
        let long = "x".repeat(MAX_SESSION_ID_LEN + 1);
        for bad in ["", ".", "..", "a/b", "a\\b", "a b", long.as_str()] {
            assert!(store.create_session(bad).is_err(), "{bad:?}");
            assert!(store.open_session(bad).is_err(), "{bad:?}");
        }
        store.create_session("ah-desktop_1.2").unwrap();
    }
}
