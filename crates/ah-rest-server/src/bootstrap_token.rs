// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The one-time initial-admin bootstrap token of a self-hosted OSS hub
//! (`specs/One-Click-Cloud-Launchers.md` § "Initial Admin Bootstrap Token &
//! `ah login --server` Onboarding").
//!
//! A freshly booted cloud appliance has no credential at all, and the first
//! party to present one must not be whoever finds the open port first. So
//! first boot ([`BootstrapState::init`], run by `ah server bootstrap-token
//! --init`) generates a 256-bit single-use secret, and the operator carries it
//! to their workstation over a channel they already trust (SSH). `ah login
//! --server <url> --bootstrap-token <token>` then redeems it
//! ([`BootstrapState::redeem`], served at `POST
//! /api/v1/auth/bootstrap-token/redeem`) for the owner's durable API key.
//!
//! # On-disk layout (all under the hub state directory, `/var/lib/ah`)
//!
//! ```text
//! bootstrap/bootstrap-token.hash   SHA-256 of the unredeemed secret   0600
//! bootstrap/redeemed.marker        written when the owner claimed it  0600
//! api-keys/owner.hash              SHA-256 of the owner's API key     0600
//! ```
//!
//! plus, outside the persistent volume, `<runtime dir>/initial-token`
//! (`/run/ah-bootstrap/initial-token`, tmpfs, `0600`): the plaintext token, so
//! `sudo ah server bootstrap-token` can show it. It lives on tmpfs so it never
//! reaches the data volume or a snapshot of it, and it is unlinked in the same
//! transaction that consumes the token.
//!
//! Only SHA-256 verifiers are ever persisted. SHA-256 rather than a password
//! hash is deliberate: both secrets are 256 bits of CSPRNG output, so there is
//! nothing to brute-force and a memory-hard KDF would only add latency to every
//! authenticated request (the owner key is verified on each one).
//!
//! # Redemption is a transaction
//!
//! [`BootstrapState::redeem`] must be atomic against a second, concurrent
//! caller holding the same (leaked) token: exactly one wins, every other gets
//! [`RedeemError::Gone`]. Within the process a mutex serialises callers; the
//! claim itself is a `rename(2)` of the hash file, which also arbitrates
//! between processes. The owner hash is written (temp file, fsync, rename)
//! before anything is destroyed, and every failure after the claim restores
//! the unredeemed state, so a full disk cannot burn the token without minting
//! the key.
//!
//! References: <https://www.rfc-editor.org/rfc/rfc6234> (SHA-256),
//! <https://man7.org/linux/man-pages/man2/rename.2.html> (atomic replace).

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};

use rand::RngCore as _;
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

/// Prefix of every bootstrap token (`bootstrap_v1_<base62 secret>`).
pub const TOKEN_PREFIX: &str = "bootstrap_v1_";

/// Separator before the optional TLS pin: `bootstrap_v1_<secret>_fp_<sha256>`.
/// Base62 contains no underscore, so the split is unambiguous.
pub const FINGERPRINT_SEPARATOR: &str = "_fp_";

/// Prefix of the owner's durable API key.
pub const OWNER_KEY_PREFIX: &str = "ahk_";

/// Characters of base62 in a secret: `62^43 > 2^256`.
const SECRET_CHARS: usize = 43;

/// Length of the hex SHA-256 TLS fingerprint a token may carry.
const FINGERPRINT_HEX_LEN: usize = 64;

/// Default hub state directory of an appliance (`specs/One-Click-Cloud-Launchers.md`).
pub const DEFAULT_STATE_DIR: &str = "/var/lib/ah";

/// Default tmpfs directory holding the plaintext token.
pub const DEFAULT_RUNTIME_DIR: &str = "/run/ah-bootstrap";

/// Environment variable naming the hub state directory.
pub const STATE_DIR_ENV: &str = "AH_HUB_STATE_DIR";

/// Environment variable naming the tmpfs directory of the plaintext token.
pub const RUNTIME_DIR_ENV: &str = "AH_BOOTSTRAP_RUNTIME_DIR";

const HASH_FILE: &str = "bootstrap-token.hash";
/// The hash file while a redemption holds it (see the module docs).
const CLAIMED_FILE: &str = "bootstrap-token.hash.redeeming";
const MARKER_FILE: &str = "redeemed.marker";
const OWNER_HASH_FILE: &str = "owner.hash";
const PLAINTEXT_FILE: &str = "initial-token";

/// Why a bootstrap operation failed.
#[derive(Debug, thiserror::Error)]
pub enum BootstrapError {
    /// The hub was already claimed; there is nothing left to initialise or
    /// redeem. The operator's recourse is deliberate: delete
    /// `bootstrap/redeemed.marker` and `api-keys/owner.hash`.
    #[error(
        "this hub was already claimed by its owner (found {0}); to start over, \
         remove bootstrap/redeemed.marker and api-keys/owner.hash from the state directory"
    )]
    AlreadyClaimed(PathBuf),
    /// No unredeemed token is available to show.
    #[error("no bootstrap token is pending: run `ah server bootstrap-token --init` first")]
    NotInitialized,
    /// The TLS fingerprint handed to `init` is not 64 hex characters.
    #[error("the TLS CA fingerprint must be 64 hexadecimal characters (a SHA-256)")]
    InvalidFingerprint,
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
}

/// Why a redemption was refused.
#[derive(Debug, thiserror::Error)]
pub enum RedeemError {
    /// The token was already redeemed (HTTP 410).
    #[error("the bootstrap token has already been redeemed")]
    Gone,
    /// The hub never ran `ah server bootstrap-token --init` (HTTP 404).
    #[error("this hub has no bootstrap token")]
    NotInitialized,
    /// The presented token is malformed or wrong (HTTP 401).
    #[error("the bootstrap token was not recognized")]
    Invalid,
    /// The state directory could not be updated; the token is still
    /// redeemable (HTTP 500).
    #[error(transparent)]
    Storage(#[from] BootstrapError),
}

/// The result of [`BootstrapState::init`].
#[derive(Debug, PartialEq, Eq)]
pub enum InitOutcome {
    /// A new token was generated; its plaintext is in the tmpfs file.
    Generated,
    /// An unredeemed token already exists (an idempotent re-run of first boot);
    /// nothing was changed.
    AlreadyPending,
}

/// The hub's claim state, as reported by [`BootstrapState::status`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimStatus {
    /// No token was ever generated.
    Uninitialized,
    /// A token is pending.
    Pending,
    /// The owner has redeemed it.
    Redeemed,
}

/// The owner's freshly minted durable API key. Zeroized on drop; shown to the
/// caller exactly once.
pub struct OwnerKey(Zeroizing<String>);

impl OwnerKey {
    /// The key, for the single response that delivers it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for OwnerKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OwnerKey([REDACTED])")
    }
}

/// The bootstrap and owner-key state of one hub. Cheap to share behind an
/// `Arc`; every method takes `&self`.
pub struct BootstrapState {
    state_dir: PathBuf,
    runtime_dir: PathBuf,
    /// Serialises in-process redemptions (the rename arbitrates across
    /// processes).
    redeem_lock: Mutex<()>,
    /// SHA-256 of the owner's API key, loaded when opened and set by a
    /// redemption, so verifying a request needs no file read. Removing
    /// `owner.hash` revokes the key at the next hub start, like every other
    /// key source (Self-Hosted-Fleet.md §3.3: no live reload).
    owner_key_hash: RwLock<Option<[u8; 32]>>,
}

impl std::fmt::Debug for BootstrapState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BootstrapState")
            .field("state_dir", &self.state_dir)
            .field("runtime_dir", &self.runtime_dir)
            .finish_non_exhaustive()
    }
}

fn io_error(context: impl Into<String>) -> impl FnOnce(std::io::Error) -> BootstrapError {
    let context = context.into();
    move |source| BootstrapError::Io { context, source }
}

impl BootstrapState {
    /// Open the state rooted at `state_dir`, with the plaintext token (when
    /// pending) under `runtime_dir`. Nothing is created; an existing owner
    /// hash is loaded, and a malformed one is an error rather than a silent
    /// "no owner" (which would lock the owner out without a word).
    pub fn open(
        state_dir: impl Into<PathBuf>,
        runtime_dir: impl Into<PathBuf>,
    ) -> Result<Self, BootstrapError> {
        let state = Self {
            state_dir: state_dir.into(),
            runtime_dir: runtime_dir.into(),
            redeem_lock: Mutex::new(()),
            owner_key_hash: RwLock::new(None),
        };
        let owner_hash_path = state.owner_hash_path();
        if let Some(hash) = read_hash_file(&owner_hash_path)? {
            *state.owner_key_hash.write().unwrap_or_else(|e| e.into_inner()) = Some(hash);
        }
        Ok(state)
    }

    /// [`Self::open`] over `AH_HUB_STATE_DIR` and `AH_BOOTSTRAP_RUNTIME_DIR`:
    /// `None` when the hub state directory is not configured (the hub is then
    /// not a bootstrap-token hub).
    pub fn from_process_env() -> Result<Option<Self>, BootstrapError> {
        let nonempty = |name: &str| {
            ah_proc_contain::server_secrets::var(name).ok().filter(|v| !v.trim().is_empty())
        };
        let Some(state_dir) = nonempty(STATE_DIR_ENV) else {
            return Ok(None);
        };
        let runtime_dir = nonempty(RUNTIME_DIR_ENV).unwrap_or_else(|| DEFAULT_RUNTIME_DIR.into());
        Self::open(state_dir, runtime_dir).map(Some)
    }

    /// The hub state directory.
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    fn bootstrap_dir(&self) -> PathBuf {
        self.state_dir.join("bootstrap")
    }

    fn api_keys_dir(&self) -> PathBuf {
        self.state_dir.join("api-keys")
    }

    fn hash_path(&self) -> PathBuf {
        self.bootstrap_dir().join(HASH_FILE)
    }

    fn marker_path(&self) -> PathBuf {
        self.bootstrap_dir().join(MARKER_FILE)
    }

    fn owner_hash_path(&self) -> PathBuf {
        self.api_keys_dir().join(OWNER_HASH_FILE)
    }

    fn plaintext_path(&self) -> PathBuf {
        self.runtime_dir.join(PLAINTEXT_FILE)
    }

    fn owner_key_is_set(&self) -> bool {
        self.owner_key_hash.read().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    /// Where the hub is in its claim lifecycle.
    pub fn status(&self) -> ClaimStatus {
        if self.owner_key_is_set() || self.marker_path().exists() || self.owner_hash_path().exists()
        {
            ClaimStatus::Redeemed
        } else if self.hash_path().exists() {
            ClaimStatus::Pending
        } else {
            ClaimStatus::Uninitialized
        }
    }

    /// First-boot generation: a fresh single-use token, its verifier persisted
    /// and its plaintext staged on tmpfs. `tls_ca_fingerprint` (hex SHA-256 of
    /// the internal TLS root, `internal-ca` mode) is appended to the token so
    /// the client can pin the hub's certificate on first contact.
    ///
    /// Idempotent: while a token is pending, a re-run (the unit restarting
    /// after a reboot) changes nothing and reports
    /// [`InitOutcome::AlreadyPending`]. If the plaintext is gone, as it is
    /// after a reboot (tmpfs), it is regenerated: the verifier is replaced by
    /// a new token's, since the hub never kept the plaintext anywhere else.
    /// A claimed hub refuses with [`BootstrapError::AlreadyClaimed`].
    pub fn init(&self, tls_ca_fingerprint: Option<&str>) -> Result<InitOutcome, BootstrapError> {
        let fingerprint = tls_ca_fingerprint
            .map(|raw| {
                let fp = raw.trim().to_ascii_lowercase();
                (fp.len() == FINGERPRINT_HEX_LEN && fp.bytes().all(|b| b.is_ascii_hexdigit()))
                    .then_some(fp)
                    .ok_or(BootstrapError::InvalidFingerprint)
            })
            .transpose()?;

        // Serialised with redemption: re-initialising while one runs would
        // race the claim rename.
        let _guard = self.redeem_lock.lock().unwrap_or_else(|e| e.into_inner());
        for claimed in [self.marker_path(), self.owner_hash_path()] {
            if claimed.exists() {
                return Err(BootstrapError::AlreadyClaimed(claimed));
            }
        }
        if self.hash_path().exists() && self.plaintext_path().exists() {
            return Ok(InitOutcome::AlreadyPending);
        }

        create_private_dir(&self.bootstrap_dir())?;
        create_private_dir(&self.api_keys_dir())?;
        create_private_dir(&self.runtime_dir)?;
        // A crash mid-redemption leaves a claimed hash and no owner key; the
        // token is spent either way, so the stale claim is discarded.
        remove_if_present(&self.bootstrap_dir().join(CLAIMED_FILE))?;

        let secret = Zeroizing::new(random_base62(SECRET_CHARS));
        let mut token = Zeroizing::new(format!("{TOKEN_PREFIX}{}", secret.as_str()));
        if let Some(fingerprint) = fingerprint {
            token.push_str(FINGERPRINT_SEPARATOR);
            token.push_str(&fingerprint);
        }
        // Verifier first, plaintext second: a crash between them leaves a
        // hash with no way to show its token, which the next `init` repairs
        // (the plaintext is absent), rather than a shown token nothing accepts.
        write_private_atomically(
            &self.hash_path(),
            format!("{}\n", hex::encode(sha256(secret.as_bytes()))).as_bytes(),
        )?;
        write_private_atomically(
            &self.plaintext_path(),
            format!("{}\n", token.as_str()).as_bytes(),
        )?;
        Ok(InitOutcome::Generated)
    }

    /// The pending token's plaintext, for `sudo ah server bootstrap-token`.
    pub fn show(&self) -> Result<Zeroizing<String>, BootstrapError> {
        match self.status() {
            ClaimStatus::Redeemed => Err(BootstrapError::AlreadyClaimed(self.marker_path())),
            ClaimStatus::Uninitialized => Err(BootstrapError::NotInitialized),
            ClaimStatus::Pending => match fs::read_to_string(self.plaintext_path()) {
                Ok(raw) => Ok(Zeroizing::new(raw.trim().to_string())),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    Err(BootstrapError::NotInitialized)
                }
                Err(error) => Err(io_error(format!(
                    "read {} (is it readable by this user? try sudo)",
                    self.plaintext_path().display()
                ))(error)),
            },
        }
    }

    /// Redeem `presented` for the owner's durable API key: the single-use
    /// transaction described in the module docs.
    ///
    /// A wrong token consumes nothing, so a typo never costs the operator
    /// their onboarding. There is deliberately no throttle: the secret is 256
    /// bits, so guessing is not a strategy worth slowing down.
    pub fn redeem(&self, presented: &str) -> Result<OwnerKey, RedeemError> {
        let _guard = self.redeem_lock.lock().unwrap_or_else(|e| e.into_inner());

        if self.owner_key_is_set() || self.marker_path().exists() || self.owner_hash_path().exists()
        {
            return Err(RedeemError::Gone);
        }
        let Some(stored) = read_hash_file(&self.hash_path())? else {
            return Err(RedeemError::NotInitialized);
        };
        let secret = parse_token_secret(presented).ok_or(RedeemError::Invalid)?;
        let presented_hash = sha256(secret.as_bytes());
        // Both sides are fixed-length digests; the constant-time compare keeps
        // the (already negligible) timing channel closed anyway.
        if !crate::auth::constant_time_compare(&presented_hash, &stored) {
            return Err(RedeemError::Invalid);
        }

        // 1. Claim. Whoever's rename succeeds owns the redemption.
        let claimed = self.bootstrap_dir().join(CLAIMED_FILE);
        match fs::rename(self.hash_path(), &claimed) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(RedeemError::Gone);
            }
            Err(error) => {
                return Err(io_error("claim the bootstrap token")(error).into());
            }
        }

        // 2. Mint and persist. Any failure from here restores the token.
        let key = Zeroizing::new(format!("{OWNER_KEY_PREFIX}{}", random_base62(SECRET_CHARS)));
        let key_hash = sha256(key.as_bytes());
        let persisted = write_private_atomically(
            &self.owner_hash_path(),
            format!("{}\n", hex::encode(key_hash)).as_bytes(),
        )
        .and_then(|()| {
            write_private_atomically(
                &self.marker_path(),
                format!("redeemed_at={}\n", chrono::Utc::now().to_rfc3339()).as_bytes(),
            )
        });
        if let Err(error) = persisted {
            // Roll back: the token must stay usable and the hub unclaimed.
            let _ = fs::remove_file(self.owner_hash_path());
            let _ = fs::remove_file(self.marker_path());
            let _ = fs::rename(&claimed, self.hash_path());
            return Err(error.into());
        }

        // 3. Commit: from here the hub is claimed, whatever else fails.
        *self.owner_key_hash.write().unwrap_or_else(|e| e.into_inner()) = Some(key_hash);
        for leftover in [claimed, self.plaintext_path()] {
            if let Err(error) = remove_if_present(&leftover) {
                // The hub is claimed and the verifier no longer redeems, so a
                // leftover is not a vulnerability, but the operator should
                // know the plaintext is still on tmpfs.
                tracing::warn!(error = %error, "could not remove a spent bootstrap artifact");
            }
        }
        Ok(OwnerKey(key))
    }

    /// Whether `provided` is the owner's durable API key. Constant time over
    /// the digest.
    pub fn verify_owner_key(&self, provided: &str) -> bool {
        let guard = self.owner_key_hash.read().unwrap_or_else(|e| e.into_inner());
        let Some(expected) = guard.as_ref() else {
            return false;
        };
        crate::auth::constant_time_compare(&sha256(provided.as_bytes()), expected)
    }
}

/// The secret of a presented token: the part after [`TOKEN_PREFIX`], before an
/// optional [`FINGERPRINT_SEPARATOR`] suffix, and only if it is a well-formed
/// base62 string of the expected length.
fn parse_token_secret(presented: &str) -> Option<&str> {
    let rest = presented.trim().strip_prefix(TOKEN_PREFIX)?;
    let secret = rest.split(FINGERPRINT_SEPARATOR).next()?;
    (secret.len() == SECRET_CHARS && secret.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then_some(secret)
}

/// The secret-free pieces of a token a client needs: its pinned TLS root
/// fingerprint, when it carries one. `None` for a token that is not a
/// bootstrap token at all.
pub fn token_fingerprint(token: &str) -> Option<Option<String>> {
    let rest = token.trim().strip_prefix(TOKEN_PREFIX)?;
    let mut parts = rest.splitn(2, FINGERPRINT_SEPARATOR);
    parts.next()?;
    Some(parts.next().map(str::to_ascii_lowercase))
}

fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// `len` uniformly random base62 characters from the OS CSPRNG. Rejection
/// sampling (248 = 4 * 62) keeps the distribution uniform.
fn random_base62(len: usize) -> String {
    const ALPHABET: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut out = String::with_capacity(len);
    let mut buf = [0u8; 64];
    while out.len() < len {
        rand::rngs::OsRng.fill_bytes(&mut buf);
        for &byte in buf.iter().filter(|&&b| b < 248) {
            if out.len() == len {
                break;
            }
            out.push(ALPHABET[(byte % 62) as usize] as char);
        }
    }
    out
}

/// Read a hex SHA-256 file; `None` when absent, an error when malformed.
fn read_hash_file(path: &Path) -> Result<Option<[u8; 32]>, BootstrapError> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error(format!("read {}", path.display()))(error)),
    };
    let mut hash = [0u8; 32];
    hex::decode_to_slice(raw.trim(), &mut hash).map_err(|_| BootstrapError::Io {
        context: format!("parse {}", path.display()),
        source: std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "expected a 64-character hex SHA-256",
        ),
    })?;
    Ok(Some(hash))
}

fn remove_if_present(path: &Path) -> Result<(), BootstrapError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error(format!("remove {}", path.display()))(error)),
    }
}

/// Create `dir` (and parents) with mode `0700`; an existing directory is left
/// as it is (the NixOS module and the mount own the top-level modes).
fn create_private_dir(dir: &Path) -> Result<(), BootstrapError> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(dir).map_err(io_error(format!("create {}", dir.display())))
}

/// Write `contents` to `path` as a `0600` file by temp-write, fsync and
/// rename, so a reader (or a crash) never sees a partial file, and fsync the
/// directory so the rename itself survives power loss.
fn write_private_atomically(path: &Path, contents: &[u8]) -> Result<(), BootstrapError> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let temp = dir.join(format!(".{file_name}.{}.tmp", std::process::id()));
    let write = || -> std::io::Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(contents)?;
        file.sync_all()?;
        fs::rename(&temp, path)?;
        // Directory fsync is how POSIX makes a rename durable; not every
        // filesystem allows opening a directory, so it is best-effort.
        if let Ok(dir_handle) = fs::File::open(dir) {
            let _ = dir_handle.sync_all();
        }
        Ok(())
    };
    write().map_err(|source| {
        let _ = fs::remove_file(&temp);
        BootstrapError::Io {
            context: format!("write {}", path.display()),
            source,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(dir: &Path) -> BootstrapState {
        BootstrapState::open(dir.join("state"), dir.join("run")).expect("open")
    }

    #[test]
    fn token_secret_parsing_accepts_only_well_formed_tokens() {
        let secret = "a".repeat(SECRET_CHARS);
        let plain = format!("{TOKEN_PREFIX}{secret}");
        assert_eq!(parse_token_secret(&plain), Some(secret.as_str()));
        let pinned = format!("{plain}{FINGERPRINT_SEPARATOR}{}", "f".repeat(64));
        assert_eq!(parse_token_secret(&pinned), Some(secret.as_str()));
        assert_eq!(
            parse_token_secret(&format!(" {plain}\n")),
            Some(secret.as_str())
        );
        for bad in [
            "",
            "bootstrap_v1_",
            "bootstrap_v2_aaaa",
            &format!("{TOKEN_PREFIX}{}", "a".repeat(SECRET_CHARS - 1)),
            &format!("{TOKEN_PREFIX}{}!", "a".repeat(SECRET_CHARS - 1)),
            &secret,
        ] {
            assert_eq!(parse_token_secret(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn token_fingerprint_reports_the_pin_or_its_absence() {
        let fp = "AB".repeat(32);
        assert_eq!(token_fingerprint("bootstrap_v1_xyz"), Some(None));
        assert_eq!(
            token_fingerprint(&format!("bootstrap_v1_xyz_fp_{fp}")),
            Some(Some(fp.to_ascii_lowercase()))
        );
        assert_eq!(token_fingerprint("eyJhbGciOi.payload.sig"), None);
    }

    #[test]
    fn random_base62_is_alphanumeric_and_distinct() {
        let a = random_base62(SECRET_CHARS);
        let b = random_base62(SECRET_CHARS);
        assert_eq!(a.len(), SECRET_CHARS);
        assert!(a.bytes().all(|c| c.is_ascii_alphanumeric()));
        assert_ne!(a, b);
    }

    #[test]
    fn init_show_redeem_roundtrip_leaves_only_verifiers() {
        let tmp = tempfile::tempdir().unwrap();
        let state = open(tmp.path());
        assert_eq!(state.status(), ClaimStatus::Uninitialized);
        assert!(matches!(state.show(), Err(BootstrapError::NotInitialized)));

        assert_eq!(state.init(None).unwrap(), InitOutcome::Generated);
        assert_eq!(state.status(), ClaimStatus::Pending);
        let token = state.show().unwrap();
        assert!(token.starts_with(TOKEN_PREFIX));

        // Only the verifier is on the data volume: the plaintext secret is
        // nowhere under the state directory.
        let secret = parse_token_secret(&token).unwrap().to_string();
        let on_disk = fs::read_to_string(state.hash_path()).unwrap();
        assert!(!on_disk.contains(&secret));
        assert_eq!(on_disk.trim(), hex::encode(sha256(secret.as_bytes())));

        let key = state.redeem(&token).unwrap();
        assert!(key.expose().starts_with(OWNER_KEY_PREFIX));
        assert_eq!(state.status(), ClaimStatus::Redeemed);
        assert!(state.verify_owner_key(key.expose()));
        assert!(!state.verify_owner_key("ahk_wrong"));

        // Everything that could redeem again is gone; the key is stored only
        // as a hash.
        assert!(!state.hash_path().exists());
        assert!(!state.plaintext_path().exists());
        assert!(!state.bootstrap_dir().join(CLAIMED_FILE).exists());
        assert!(state.marker_path().exists());
        let owner_hash = fs::read_to_string(state.owner_hash_path()).unwrap();
        assert!(!owner_hash.contains(key.expose()));
        assert!(matches!(state.redeem(&token), Err(RedeemError::Gone)));
        assert!(matches!(
            state.init(None),
            Err(BootstrapError::AlreadyClaimed(_))
        ));
    }

    #[test]
    fn a_wrong_token_consumes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let state = open(tmp.path());
        state.init(None).unwrap();
        let wrong = format!("{TOKEN_PREFIX}{}", "z".repeat(SECRET_CHARS));
        assert!(matches!(state.redeem(&wrong), Err(RedeemError::Invalid)));
        assert!(matches!(state.redeem("garbage"), Err(RedeemError::Invalid)));
        assert_eq!(state.status(), ClaimStatus::Pending);
        let token = state.show().unwrap();
        assert!(state.redeem(&token).is_ok(), "the real token still redeems");
    }

    #[test]
    fn redeeming_an_uninitialized_hub_is_not_found() {
        let tmp = tempfile::tempdir().unwrap();
        let state = open(tmp.path());
        let token = format!("{TOKEN_PREFIX}{}", "a".repeat(SECRET_CHARS));
        assert!(matches!(
            state.redeem(&token),
            Err(RedeemError::NotInitialized)
        ));
    }

    #[test]
    fn init_is_idempotent_while_pending_and_regenerates_after_a_reboot() {
        let tmp = tempfile::tempdir().unwrap();
        let state = open(tmp.path());
        state.init(None).unwrap();
        let first = state.show().unwrap().to_string();
        assert_eq!(state.init(None).unwrap(), InitOutcome::AlreadyPending);
        assert_eq!(state.show().unwrap().as_str(), first);

        // tmpfs is empty after a reboot: the plaintext is unrecoverable, so a
        // new token replaces the old verifier, and the old one stops working.
        fs::remove_file(state.plaintext_path()).unwrap();
        assert_eq!(state.init(None).unwrap(), InitOutcome::Generated);
        let second = state.show().unwrap().to_string();
        assert_ne!(first, second);
        assert!(matches!(state.redeem(&first), Err(RedeemError::Invalid)));
        assert!(state.redeem(&second).is_ok());
    }

    #[test]
    fn init_embeds_a_validated_tls_fingerprint() {
        let tmp = tempfile::tempdir().unwrap();
        let state = open(tmp.path());
        assert!(matches!(
            state.init(Some("not-hex")),
            Err(BootstrapError::InvalidFingerprint)
        ));
        let fp = "AB".repeat(32);
        state.init(Some(&fp)).unwrap();
        let token = state.show().unwrap();
        assert!(token.ends_with(&format!(
            "{FINGERPRINT_SEPARATOR}{}",
            fp.to_ascii_lowercase()
        )));
        // The pin is not part of the secret: the hub accepts the token with it.
        assert!(state.redeem(&token).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn files_are_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::tempdir().unwrap();
        let state = open(tmp.path());
        state.init(None).unwrap();
        let mode = |p: PathBuf| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(state.hash_path()), 0o600);
        assert_eq!(mode(state.plaintext_path()), 0o600);
        assert_eq!(mode(state.bootstrap_dir()), 0o700);
        assert_eq!(mode(state.runtime_dir.clone()), 0o700);
        let token = state.show().unwrap();
        state.redeem(&token).unwrap();
        assert_eq!(mode(state.owner_hash_path()), 0o600);
    }

    #[test]
    fn a_reopened_state_still_verifies_the_owner_key() {
        let tmp = tempfile::tempdir().unwrap();
        let state = open(tmp.path());
        state.init(None).unwrap();
        let token = state.show().unwrap();
        let key = state.redeem(&token).unwrap();
        let reopened = open(tmp.path());
        assert_eq!(reopened.status(), ClaimStatus::Redeemed);
        assert!(reopened.verify_owner_key(key.expose()));
        assert!(matches!(reopened.redeem(&token), Err(RedeemError::Gone)));
    }

    #[test]
    fn a_corrupt_owner_hash_is_an_error_not_an_unclaimed_hub() {
        let tmp = tempfile::tempdir().unwrap();
        let state = open(tmp.path());
        state.init(None).unwrap();
        fs::write(state.owner_hash_path(), "not a hash").unwrap();
        assert!(BootstrapState::open(tmp.path().join("state"), tmp.path().join("run")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_persist_restores_the_unredeemed_state() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::tempdir().unwrap();
        let state = open(tmp.path());
        state.init(None).unwrap();
        let token = state.show().unwrap();

        // A read-only api-keys directory makes the owner hash unwritable.
        let keys_dir = state.api_keys_dir();
        fs::set_permissions(&keys_dir, fs::Permissions::from_mode(0o500)).unwrap();
        if fs::File::create(keys_dir.join("probe")).is_ok() {
            // Running as root: permissions do not bind, so the failure
            // cannot be provoked this way.
            fs::set_permissions(&keys_dir, fs::Permissions::from_mode(0o700)).unwrap();
            return;
        }
        assert!(matches!(state.redeem(&token), Err(RedeemError::Storage(_))));
        fs::set_permissions(&keys_dir, fs::Permissions::from_mode(0o700)).unwrap();

        // The token was not burned: the hub is still unclaimed and the same
        // token still redeems.
        assert_eq!(state.status(), ClaimStatus::Pending);
        assert!(!state.verify_owner_key("anything"));
        assert!(state.redeem(&token).is_ok());
    }

    #[test]
    fn concurrent_redemptions_have_exactly_one_winner() {
        let tmp = tempfile::tempdir().unwrap();
        let state = std::sync::Arc::new(open(tmp.path()));
        state.init(None).unwrap();
        let token = state.show().unwrap().to_string();
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let state = state.clone();
                let token = token.clone();
                std::thread::spawn(move || state.redeem(&token).is_ok())
            })
            .collect();
        let winners = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .filter(|won| *won)
            .count();
        assert_eq!(winners, 1);
    }
}
