// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A model of the macOS login Keychain's per-application binding, for tests
//! on any host (`specs/Remote-LLM-Proxy-Trust.md` § Keychain access after an
//! upgrade, decision Q108).
//!
//! **Debug builds only.** The module is compiled only with
//! `debug_assertions`, like the other proxy-trust seams
//! ([`crate::TEST_KEY_IN_FILE_ENV`], `ah`'s `AH_TEST_PROXY_TRUST_FAKE_MACOS`),
//! so nothing can point a release build at it. With
//! [`SIMULATED_KEYCHAIN_ENV`] naming a state file, [`crate::os_store`]
//! returns a [`SimulatedKeychainCaKeyStore`] over that file instead of the
//! host's store, in every Agent Harbor process that inherits the variable.
//! Nothing reaches a real keychain or Secret Service.
//!
//! # What is modelled
//!
//! The legacy (file-based) keychain checks two things before it releases an
//! item's secret to a process, both taken from Apple's `securityd` sources:
//!
//! - **The access list** (`SecAccessCreate` with
//!   `SecTrustedApplicationCreateFromPath`): the applications it trusts are
//!   recorded by their code requirement. An ad-hoc-signed binary (every Nix
//!   build) has no team, so its designated requirement is its cdhash: a
//!   rebuilt binary is a new application whatever its path
//!   ([Encrypted-Chat-History-Database.md § Keystore prompts and updates](../../../specs/Encrypted-Chat-History-Database.md#keystore-prompts-and-updates)).
//! - **The partition list** (macOS 10.12 and later). Every new item key gets
//!   one entry, the partition of the process that created it
//!   (`LocalKey::setOwner` → `SecurityServerAcl::createClientPartitionID`,
//!   <https://github.com/apple-oss-distributions/Security/blob/main/securityd/src/localkey.cpp>).
//!   The partition of a binary signed by neither Apple nor a Developer ID /
//!   App Store team is `cdhash:<its cdhash>`
//!   (`ClientIdentification::partitionIdForProcess`,
//!   <https://github.com/apple-oss-distributions/Security/blob/main/securityd/src/clientid.cpp>).
//!   Every authorization is checked against it in addition to the access
//!   list (`SecurityServerAcl::validate` → `validatePartition`,
//!   <https://github.com/apple-oss-distributions/Security/blob/main/securityd/src/acls.cpp>):
//!   a process outside it is refused, and only a *read* with the user
//!   interface allowed may ask the user to extend it. Changing the partition
//!   list otherwise needs the keychain's password (`changeAcl`).
//!
//! So, as modelled here:
//!
//! - **read** succeeds when the caller's code identity is on the access
//!   list and its partition is in the partition list. Otherwise, with
//!   [`KeystoreInteraction::NotAllowed`] it is refused at once and no dialog
//!   is recorded (`errSecAuthFailed`, as the real keychain answers a read
//!   that may not prompt); with [`KeystoreInteraction::Allowed`] a dialog is
//!   recorded and answered by the state file's `approval`: `approve` stands
//!   for "Always Allow", which adds the caller to both lists.
//! - **create** records the trusted applications' identities and a
//!   partition list of the creator alone.
//! - **delete** needs the caller in the partition list, and never asks.
//! - **reading the access list** checks nothing (it decrypts nothing).
//!
//! The [`CaKeyStore`] operations on top follow
//! `macos::MacKeychainCaKeyStore`'s: a replace stages a copy under
//! a second account ([`crate::STAGED_ACCOUNT_SUFFIX`]) before it deletes and
//! re-adds the item, and a read falls back to that copy when the item is
//! missing. [`State::interrupt_create_of`] fails one create, to test an
//! interruption in between.
//!
//! A real "Always Allow" may take two dialogs (the access list's, then the
//! partition's, which asks for the keychain password); the model records one
//! approval for both.
//!
//! **Code identity.** A binary's identity here is a digest of its size and
//! its first and last 64 KiB ([`code_identity`]): it differs between two
//! builds as a cdhash does, and it does not depend on the path. It is a
//! stand-in, cheap enough for a 600 MB debug `ah`; the real cdhash covers
//! every page of the binary.
//!
//! **Team signing** (decision Q108's signing follow-up). A binary that ends
//! with [`simulated_team_signature`] stands for one signed with an Apple
//! development or Developer ID identity: its access-list identity is its
//! team and signing identifier (the designated requirement such a signature
//! has), and its partition is `teamid:<team>`, as
//! `ClientIdentification::partitionIdForProcess` gives it. So every build
//! signed by the team matches an item that one of them created, at any
//! path, and an item that an ad-hoc build created still refuses it until
//! the item is approved or re-created. [`CaKeyStore::build_partition`]
//! reports the caller's.
//!
//! The state file holds the secrets in clear: it is a test fixture, never
//! written by a release build.

use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use crate::{
    BuildPartition, CaKeyStore, CaKeyStoreError, FIX_PROXY_TRUST_COMMAND, KeyAccess,
    KeystoreInteraction, ListedApplication, canonical,
};

pub use crate::SIMULATED_KEYCHAIN_ENV;

/// The store's name in diagnostics.
pub const SIMULATED_STORE: &str = "the macOS login Keychain (simulated)";

/// How many bytes of each end of a binary [`code_identity`] digests.
const IDENTITY_SAMPLE: u64 = 64 * 1024;

/// What the person at the screen answers when a dialog is allowed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Approval {
    /// "Always Allow".
    Approve,
    /// "Deny".
    #[default]
    Deny,
}

/// A trusted application on an item's access list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustedApp {
    /// The path recorded with it (what Keychain Access shows).
    pub path: PathBuf,
    /// Its code identity when the item was created or approved.
    pub identity: String,
}

/// One generic-password item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    /// The secret (test material only).
    pub secret: String,
    /// The access list.
    pub trusted: Vec<TrustedApp>,
    /// The partition list: code identities.
    pub partitions: Vec<String>,
}

/// What became of one operation, for the tests' assertions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    /// Done without a dialog.
    Granted,
    /// Done after the person approved a dialog.
    GrantedAfterDialog,
    /// Refused at once: no dialog could be shown.
    RefusedWithoutDialog,
    /// Refused: the person denied the dialog.
    RefusedAtDialog,
    /// Refused: the operation never asks (a delete outside the partition).
    Refused,
}

/// One operation on an item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    /// The calling binary.
    pub caller: PathBuf,
    /// Its code identity.
    pub identity: String,
    /// `read`, `create` or `delete`.
    pub operation: String,
    /// The item's account (the CA fingerprint).
    pub fingerprint: String,
    /// What became of it.
    pub outcome: Outcome,
}

/// The state file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    /// The answer to every dialog.
    #[serde(default)]
    pub approval: Approval,
    /// Items by account (CA fingerprint).
    #[serde(default)]
    pub items: std::collections::BTreeMap<String, Item>,
    /// Every read, create and delete, in order.
    #[serde(default)]
    pub events: Vec<Event>,
    /// A fault for tests: the next create of this account fails, as if the
    /// process were interrupted right before it (cleared when it fires).
    #[serde(default)]
    pub interrupt_create_of: Option<String>,
}

impl State {
    /// Read the state file; a missing file is an empty keychain.
    pub fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).map_err(|error| {
                format!("parse the simulated keychain {}: {error}", path.display())
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(format!(
                "read the simulated keychain {}: {error}",
                path.display()
            )),
        }
    }

    /// Write the state file (replacing it atomically).
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self)
            .map_err(|error| format!("render the simulated keychain: {error}"))?;
        let temporary = path.with_extension("tmp");
        std::fs::write(&temporary, text)
            .and_then(|()| std::fs::rename(&temporary, path))
            .map_err(|error| format!("write the simulated keychain {}: {error}", path.display()))
    }

    /// The events of `caller` (canonical path).
    pub fn events_of(&self, caller: &Path) -> Vec<&Event> {
        let caller = canonical(caller);
        self.events.iter().filter(|event| event.caller == caller).collect()
    }

    /// How many dialogs were shown.
    pub fn dialogs(&self) -> usize {
        self.events
            .iter()
            .filter(|event| {
                matches!(
                    event.outcome,
                    Outcome::GrantedAfterDialog | Outcome::RefusedAtDialog
                )
            })
            .count()
    }
}

/// The start of a modelled team signature
/// ([`simulated_team_signature`]).
const SIGNATURE_MARKER: &[u8] = b"\nAH-SIMULATED-TEAM-SIGNATURE team=";

/// How many bytes at the end of a binary are searched for a modelled team
/// signature.
const SIGNATURE_SEARCH: u64 = 4096;

/// The bytes to append to a binary to model its signing with an Apple
/// development or Developer ID identity of `team`, under the signing
/// identifier `identifier` (`codesign --identifier`).
///
/// A binary carrying it has the modelled designated requirement
/// `team + identifier`, which does not depend on its contents, and the
/// partition `teamid:<team>` (`ClientIdentification::partitionIdForProcess`,
/// the `developmentOrDevIDReq` branch): every build so signed reads what an
/// earlier one created, without a dialog, as on macOS. A binary without it
/// is ad-hoc signed: its requirement and its partition are its cdhash.
pub fn simulated_team_signature(team: &str, identifier: &str) -> Vec<u8> {
    let mut bytes = SIGNATURE_MARKER.to_vec();
    bytes.extend_from_slice(format!("{team} identifier={identifier}\n").as_bytes());
    bytes
}

/// The modelled team signature of the binary at `path`: `(team,
/// identifier)`, or `None` for an ad-hoc-signed binary.
pub fn simulated_signature(path: &Path) -> Result<Option<(String, String)>, String> {
    use std::io::Seek as _;
    let describe = |error: std::io::Error| format!("read {}: {error}", path.display());
    let mut file = File::open(path).map_err(describe)?;
    let size = file.metadata().map_err(describe)?.len();
    let tail = SIGNATURE_SEARCH.min(size);
    file.seek(std::io::SeekFrom::Start(size - tail)).map_err(describe)?;
    let mut bytes = vec![0_u8; usize::try_from(tail).unwrap_or(0)];
    file.read_exact(&mut bytes).map_err(describe)?;
    let Some(start) = bytes
        .windows(SIGNATURE_MARKER.len())
        .rposition(|window| window == SIGNATURE_MARKER)
    else {
        return Ok(None);
    };
    let rest = &bytes[start + SIGNATURE_MARKER.len()..];
    let line = rest.split(|byte| *byte == b'\n').next().unwrap_or_default();
    let line = std::str::from_utf8(line)
        .map_err(|_| format!("{}: a malformed simulated signature", path.display()))?;
    match line.split_once(" identifier=") {
        Some((team, identifier)) if !team.is_empty() && !identifier.is_empty() => {
            Ok(Some((team.to_string(), identifier.to_string())))
        }
        _ => Err(format!(
            "{}: a malformed simulated signature",
            path.display()
        )),
    }
}

/// The modelled Keychain partition of the binary at `path`: `teamid:<team>`
/// for a team-signed binary, else its code identity (standing for
/// `cdhash:<cdhash>`).
pub fn partition_identity(path: &Path) -> Result<String, String> {
    match simulated_signature(path)? {
        Some((team, _)) => Ok(format!("teamid:{team}")),
        None => code_identity(path),
    }
}

/// The modelled code identity of the binary at `path`, what an access-list
/// entry records (its designated requirement; see the module
/// documentation): for an ad-hoc-signed binary it changes with the
/// binary's contents, not with its path; for a team-signed one it is the
/// team and the signing identifier.
pub fn code_identity(path: &Path) -> Result<String, String> {
    if let Some((team, identifier)) = simulated_signature(path)? {
        return Ok(format!(
            "requirement-model:team={team};identifier={identifier}"
        ));
    }
    let describe = |error: std::io::Error| format!("read {}: {error}", path.display());
    let mut file = File::open(path).map_err(describe)?;
    let size = file.metadata().map_err(describe)?.len();
    let mut digest = Sha256::new();
    digest.update(size.to_le_bytes());
    let mut sample = vec![0_u8; usize::try_from(IDENTITY_SAMPLE.min(size)).unwrap_or(0)];
    file.read_exact(&mut sample).map_err(describe)?;
    digest.update(&sample);
    if size > IDENTITY_SAMPLE {
        use std::io::Seek as _;
        let tail = IDENTITY_SAMPLE.min(size - IDENTITY_SAMPLE);
        file.seek(std::io::SeekFrom::End(-(tail as i64))).map_err(describe)?;
        let mut sample = vec![0_u8; usize::try_from(tail).unwrap_or(0)];
        file.read_exact(&mut sample).map_err(describe)?;
        digest.update(&sample);
    }
    Ok(format!("cdhash-model:{}", hex::encode(digest.finalize())))
}

/// A [`CaKeyStore`] over the simulated Keychain in a state file, acting as
/// the binary `caller`.
#[derive(Debug, Clone)]
pub struct SimulatedKeychainCaKeyStore {
    state_file: PathBuf,
    caller: PathBuf,
    trusted_apps: Vec<PathBuf>,
    interaction: KeystoreInteraction,
}

impl SimulatedKeychainCaKeyStore {
    /// The store over `state_file` as `caller` (canonicalized), creating
    /// items trusted for `trusted_apps`, with `interaction`.
    pub fn new(
        state_file: impl Into<PathBuf>,
        caller: &Path,
        trusted_apps: Vec<PathBuf>,
        interaction: KeystoreInteraction,
    ) -> Self {
        Self {
            state_file: state_file.into(),
            caller: canonical(caller),
            trusted_apps,
            interaction,
        }
    }

    /// The store named by [`SIMULATED_KEYCHAIN_ENV`], as the running
    /// executable, or `None` when the variable is not set.
    pub fn from_env(
        trusted_apps: &[PathBuf],
        interaction: KeystoreInteraction,
    ) -> Option<Arc<dyn CaKeyStore>> {
        let state_file = std::env::var_os(SIMULATED_KEYCHAIN_ENV)?;
        let caller = std::env::current_exe().unwrap_or_default();
        Some(Arc::new(Self::new(
            PathBuf::from(state_file),
            &caller,
            trusted_apps.to_vec(),
            interaction,
        )))
    }

    fn failed(reason: String) -> CaKeyStoreError {
        CaKeyStoreError::Failed {
            store: SIMULATED_STORE,
            reason,
        }
    }

    fn not_authorized(&self, doing: &str, asked: bool) -> CaKeyStoreError {
        // The wording of `macos::map_error` for the same refusal.
        let status = if asked { -128 } else { -25293 };
        CaKeyStoreError::NotAuthorized {
            store: SIMULATED_STORE,
            reason: format!(
                "the Keychain did not grant this binary access ({doing}, OSStatus {status}): it \
                 is not on the item's access list and no approval was given, or the keychain is \
                 locked. Run `{FIX_PROXY_TRUST_COMMAND}` in a terminal of the logged-in session \
                 to restore the key's access list"
            ),
        }
    }

    /// The modelled code signature of this store's caller.
    fn caller_identity(&self) -> Result<Caller, CaKeyStoreError> {
        Ok(Caller {
            requirement: code_identity(&self.caller).map_err(Self::failed)?,
            partition: partition_identity(&self.caller).map_err(Self::failed)?,
        })
    }

    /// Run `change` on the state under an exclusive lock, saving it after.
    fn with_state<T>(
        &self,
        change: impl FnOnce(&mut State, &Caller) -> T,
    ) -> Result<T, CaKeyStoreError> {
        let lock_path = self.state_file.with_extension("lock");
        let lock = File::create(&lock_path)
            .map_err(|error| Self::failed(format!("lock {}: {error}", lock_path.display())))?;
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd as _;
            // SAFETY: `flock` on a descriptor this function owns; released
            // when `lock` is closed.
            if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
                return Err(Self::failed(format!(
                    "lock {}: {}",
                    lock_path.display(),
                    std::io::Error::last_os_error()
                )));
            }
        }
        let caller = self.caller_identity()?;
        let mut state = State::load(&self.state_file).map_err(Self::failed)?;
        let result = change(&mut state, &caller);
        state.save(&self.state_file).map_err(Self::failed)?;
        drop(lock);
        Ok(result)
    }

    fn event(
        &self,
        caller: &Caller,
        operation: &str,
        fingerprint: &str,
        outcome: Outcome,
    ) -> Event {
        Event {
            caller: self.caller.clone(),
            identity: caller.requirement.clone(),
            operation: operation.to_string(),
            fingerprint: fingerprint.to_string(),
            outcome,
        }
    }

    /// A read of `fingerprint`'s secret, with the access-list and partition
    /// checks (and the dialog, when allowed).
    fn read(&self, fingerprint: &str) -> Result<Option<Zeroizing<String>>, CaKeyStoreError> {
        self.with_state(|state, caller| {
            let approval = state.approval;
            let Some(item) = state.items.get_mut(fingerprint) else {
                return Ok(None);
            };
            let listed = item.trusted.iter().any(|app| app.identity == caller.requirement);
            let in_partition = item.partitions.contains(&caller.partition);
            let outcome = if listed && in_partition {
                Outcome::Granted
            } else if self.interaction == KeystoreInteraction::NotAllowed {
                Outcome::RefusedWithoutDialog
            } else if approval == Approval::Approve {
                if !listed {
                    item.trusted.push(TrustedApp {
                        path: self.caller.clone(),
                        identity: caller.requirement.clone(),
                    });
                }
                if !in_partition {
                    item.partitions.push(caller.partition.clone());
                }
                Outcome::GrantedAfterDialog
            } else {
                Outcome::RefusedAtDialog
            };
            let secret = Zeroizing::new(item.secret.clone());
            state.events.push(self.event(caller, "read", fingerprint, outcome));
            match outcome {
                Outcome::Granted | Outcome::GrantedAfterDialog => Ok(Some(secret)),
                Outcome::RefusedAtDialog => Err(self.not_authorized("read the item", true)),
                _ => Err(self.not_authorized("read the item", false)),
            }
        })?
    }

    /// Delete `fingerprint`'s item: only from inside its partition.
    fn delete(&self, fingerprint: &str) -> Result<bool, CaKeyStoreError> {
        self.with_state(|state, caller| {
            let Some(item) = state.items.get(fingerprint) else {
                return Ok(false);
            };
            if !item.partitions.contains(&caller.partition) {
                state.events.push(self.event(caller, "delete", fingerprint, Outcome::Refused));
                return Err(self.not_authorized("delete the item", false));
            }
            state.items.remove(fingerprint);
            state.events.push(self.event(caller, "delete", fingerprint, Outcome::Granted));
            Ok(true)
        })?
    }

    /// Create `fingerprint`'s item, trusted for this store's applications,
    /// in the creator's partition (`LocalKey::setOwner` →
    /// `createClientPartitionID`: `teamid:<team>` for a team-signed creator,
    /// automatically).
    fn create(&self, fingerprint: &str, secret: &str) -> Result<(), CaKeyStoreError> {
        let mut trusted = Vec::new();
        for path in &self.trusted_apps {
            let identity = code_identity(path).map_err(Self::failed)?;
            trusted.push(TrustedApp {
                path: canonical(path),
                identity,
            });
        }
        if trusted.is_empty() {
            return Err(Self::failed(
                "an access list needs at least one trusted application".to_string(),
            ));
        }
        self.with_state(|state, caller| {
            if state.interrupt_create_of.as_deref() == Some(fingerprint) {
                state.interrupt_create_of = None;
                return Err(Self::failed(
                    "interrupted before the item was added".to_string(),
                ));
            }
            if state.items.contains_key(fingerprint) {
                return Err(Self::failed(
                    "the Keychain already holds an item for this service and account".to_string(),
                ));
            }
            state.items.insert(
                fingerprint.to_string(),
                Item {
                    secret: secret.to_string(),
                    trusted,
                    partitions: vec![caller.partition.clone()],
                },
            );
            state.events.push(self.event(caller, "create", fingerprint, Outcome::Granted));
            Ok(())
        })?
    }
}

/// The modelled code signature of a calling binary.
struct Caller {
    /// What an access-list entry records and matches ([`code_identity`]).
    requirement: String,
    /// Its partition ([`partition_identity`]).
    partition: String,
}

impl CaKeyStore for SimulatedKeychainCaKeyStore {
    fn store_name(&self) -> &'static str {
        SIMULATED_STORE
    }

    fn get(&self, fingerprint: &str) -> Result<Option<Zeroizing<String>>, CaKeyStoreError> {
        // As `macos::MacKeychainCaKeyStore::get`: the item, or the staged
        // copy an interrupted replace left as the only one.
        match self.read(fingerprint)? {
            Some(key) => Ok(Some(key)),
            None => self.read(&staged_account(fingerprint)),
        }
    }

    fn contains(&self, fingerprint: &str) -> Result<bool, CaKeyStoreError> {
        let state = State::load(&self.state_file).map_err(Self::failed)?;
        Ok(state.items.contains_key(fingerprint)
            || state.items.contains_key(&staged_account(fingerprint)))
    }

    fn put(&self, fingerprint: &str, key_pem: &str) -> Result<(), CaKeyStoreError> {
        // As `macos::MacKeychainCaKeyStore::put`: stage a copy, replace,
        // read back, and drop the copy once the item is there.
        let staged = staged_account(fingerprint);
        self.delete(&staged)?;
        self.create(&staged, key_pem)?;
        crate::confirm_read_back(SIMULATED_STORE, self.read(&staged)?, key_pem)?;
        let replaced = self
            .delete(fingerprint)
            .and_then(|_| self.create(fingerprint, key_pem))
            .and_then(|()| {
                crate::confirm_read_back(SIMULATED_STORE, self.read(fingerprint)?, key_pem)
            });
        let item_there = replaced.is_ok()
            || State::load(&self.state_file)
                .is_ok_and(|state| state.items.contains_key(fingerprint));
        if item_there {
            let _ = self.delete(&staged);
        }
        replaced
    }

    fn remove(&self, fingerprint: &str) -> Result<bool, CaKeyStoreError> {
        let removed = self.delete(fingerprint)?;
        Ok(self.delete(&staged_account(fingerprint))? || removed)
    }

    fn access(&self, fingerprint: &str) -> Result<KeyAccess, CaKeyStoreError> {
        let state = State::load(&self.state_file).map_err(Self::failed)?;
        let item = state
            .items
            .get(fingerprint)
            .or_else(|| state.items.get(&staged_account(fingerprint)));
        Ok(match item {
            None => KeyAccess::Restricted,
            Some(item) => {
                // As the Keychain matches an entry: by its recorded code
                // requirement, which a team-signed build's later builds
                // satisfy at their own paths.
                let mut listed = Vec::new();
                for app in &item.trusted {
                    let mut admits = Vec::new();
                    for expected in &self.trusted_apps {
                        if code_identity(expected).map_err(Self::failed)? == app.identity {
                            admits.push(expected.clone());
                        }
                    }
                    listed.push(ListedApplication {
                        path: app.path.clone(),
                        admits,
                    });
                }
                KeyAccess::compare_listed(&self.trusted_apps, &listed)
            }
        })
    }

    fn build_partition(&self) -> BuildPartition {
        match simulated_signature(&self.caller) {
            Ok(Some((team, _))) => BuildPartition::Team(team),
            Ok(None) => BuildPartition::ThisBuildOnly,
            Err(error) => BuildPartition::Unknown(error),
        }
    }
}

/// The account of `fingerprint`'s staged copy ([`crate::STAGED_ACCOUNT_SUFFIX`]).
fn staged_account(fingerprint: &str) -> String {
    format!("{fingerprint}{}", crate::STAGED_ACCOUNT_SUFFIX)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two "builds" of a binary: files at two store-like paths whose
    /// contents differ, as two Nix builds of `ah` do.
    struct Fixture {
        dir: tempfile::TempDir,
        state: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let state = dir.path().join("keychain.json");
            Self { dir, state }
        }

        fn binary(&self, store_path: &str, contents: &[u8]) -> PathBuf {
            let path = self.dir.path().join(store_path);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(&path, contents).expect("write");
            path
        }

        fn store(
            &self,
            caller: &Path,
            trusted: &[&Path],
            interaction: KeystoreInteraction,
        ) -> SimulatedKeychainCaKeyStore {
            SimulatedKeychainCaKeyStore::new(
                &self.state,
                caller,
                trusted.iter().map(|path| path.to_path_buf()).collect(),
                interaction,
            )
        }

        fn approve(&self, approval: Approval) {
            let mut state = State::load(&self.state).expect("load");
            state.approval = approval;
            state.save(&self.state).expect("save");
        }

        fn state(&self) -> State {
            State::load(&self.state).expect("load")
        }
    }

    const FP: &str = "aa";

    #[test]
    fn the_identity_follows_the_contents_not_the_path() {
        let fixture = Fixture::new();
        let a = fixture.binary(
            "nix/store/aaa-agent-harbor-cli-0.6.15/bin/.ah-wrapped",
            b"build A",
        );
        let a_copy = fixture.binary("elsewhere/ah", b"build A");
        let b = fixture.binary(
            "nix/store/bbb-agent-harbor-cli-0.6.16/bin/.ah-wrapped",
            b"build B",
        );
        let identity = |path: &Path| code_identity(path).expect("identity");
        assert_eq!(identity(&a), identity(&a_copy));
        assert_ne!(identity(&a), identity(&b));
        // Large binaries: a change at the end (as an appended byte) counts.
        let mut big = vec![7_u8; 300 * 1024];
        let big_a = fixture.binary("big-a", &big);
        big.push(1);
        let big_b = fixture.binary("big-b", &big);
        assert_ne!(identity(&big_a), identity(&big_b));
    }

    /// The upgrade defect, as modelled: an item created by build A at one
    /// store path cannot be read by build B at another without a dialog,
    /// and a launch (no dialog) is refused at once, without one.
    #[test]
    fn a_new_build_at_a_new_store_path_is_refused_without_a_dialog() {
        let fixture = Fixture::new();
        let a = fixture.binary(
            "nix/store/aaa-agent-harbor-cli-0.6.15/bin/.ah-wrapped",
            b"A",
        );
        let b = fixture.binary(
            "nix/store/bbb-agent-harbor-cli-0.6.16/bin/.ah-wrapped",
            b"B",
        );
        fixture
            .store(&a, &[&a], KeystoreInteraction::Allowed)
            .put(FP, "KEY")
            .expect("A creates the item");
        assert_eq!(
            fixture
                .store(&a, &[&a], KeystoreInteraction::NotAllowed)
                .get(FP)
                .expect("A reads")
                .expect("present")
                .as_str(),
            "KEY"
        );
        let launch_b = fixture.store(&b, &[&b], KeystoreInteraction::NotAllowed);
        let refused = launch_b.get(FP).expect_err("B is a new application");
        assert!(
            matches!(refused, CaKeyStoreError::NotAuthorized { .. }),
            "{refused}"
        );
        assert!(
            refused.to_string().contains(FIX_PROXY_TRUST_COMMAND),
            "{refused}"
        );
        assert_eq!(
            fixture.state().dialogs(),
            0,
            "a launch never shows a dialog"
        );
        // `ah health` sees the access list names A, not B.
        assert!(launch_b.access(FP).expect("access").problem().is_some());
        // B cannot delete A's item either, even when it may ask.
        let removing = fixture.store(&b, &[&b], KeystoreInteraction::Allowed).remove(FP);
        assert!(matches!(
            removing,
            Err(CaKeyStoreError::NotAuthorized { .. })
        ));
    }

    /// The repair, as modelled: one approved dialog for build B (read), then
    /// the item is re-created as B's; from then on B reads without a dialog.
    #[test]
    fn one_approval_rebinds_the_item_to_the_new_build() {
        let fixture = Fixture::new();
        let a = fixture.binary("store-a/ah", b"A");
        let b = fixture.binary("store-b/ah", b"B");
        fixture
            .store(&a, &[&a], KeystoreInteraction::Allowed)
            .put(FP, "KEY")
            .expect("create");

        // Denied: nothing changes.
        let repair = fixture.store(&b, &[&b], KeystoreInteraction::Allowed);
        assert!(repair.get(FP).is_err());
        assert_eq!(fixture.state().dialogs(), 1);

        fixture.approve(Approval::Approve);
        let key = repair.get(FP).expect("approved").expect("present");
        repair.put(FP, &key).expect("re-create as B's");
        assert_eq!(fixture.state().dialogs(), 2);
        assert_eq!(repair.access(FP).expect("access"), KeyAccess::Restricted);
        let item = fixture.state().items.get(FP).cloned().expect("item");
        assert_eq!(item.partitions, vec![code_identity(&b).expect("identity")]);

        let launch_b = fixture.store(&b, &[&b], KeystoreInteraction::NotAllowed);
        for _ in 0..3 {
            assert_eq!(
                launch_b.get(FP).expect("B reads").expect("present").as_str(),
                "KEY"
            );
        }
        assert_eq!(fixture.state().dialogs(), 2, "no further dialog");
        // A, no longer on the list, is now the one refused.
        assert!(fixture.store(&a, &[&a], KeystoreInteraction::NotAllowed).get(FP).is_err());
    }

    /// Why the proxy no longer reads the device CA key itself: an access
    /// list naming two binaries does not let the one that did not create the
    /// item read it, because the partition list holds the creator only.
    #[test]
    fn a_second_binary_on_the_access_list_is_outside_the_partition() {
        let fixture = Fixture::new();
        let ah = fixture.binary("store/bin/ah", b"ah");
        let proxy = fixture.binary("store/bin/llm-api-proxy", b"llm-api-proxy");
        fixture
            .store(&ah, &[&ah, &proxy], KeystoreInteraction::Allowed)
            .put(FP, "KEY")
            .expect("ah creates the item for both");
        let proxy_store = fixture.store(&proxy, &[&ah, &proxy], KeystoreInteraction::NotAllowed);
        assert_eq!(
            proxy_store.access(FP).expect("access"),
            KeyAccess::Restricted
        );
        let refused = proxy_store.get(FP).expect_err("outside the partition");
        assert!(
            matches!(refused, CaKeyStoreError::NotAuthorized { .. }),
            "{refused}"
        );
        assert!(
            fixture
                .store(&ah, &[&ah, &proxy], KeystoreInteraction::NotAllowed)
                .get(FP)
                .expect("the creator reads")
                .is_some()
        );
    }

    /// A made-up team identifier: ten upper-case letters and digits, as
    /// Apple's are, naming no real team.
    const TEAM: &str = "TEAM000001";

    /// A build signed by `team` (modelled): `contents` and the signature.
    fn signed(contents: &[u8], team: &str) -> Vec<u8> {
        let mut bytes = contents.to_vec();
        bytes.extend_from_slice(&simulated_team_signature(team, "com.agentharbor.ah"));
        bytes
    }

    #[test]
    fn a_simulated_signature_is_read_back() {
        let fixture = Fixture::new();
        let ad_hoc = fixture.binary("ad-hoc/ah", b"A");
        let team = fixture.binary("team/ah", &signed(&[7; 300 * 1024], TEAM));
        assert_eq!(simulated_signature(&ad_hoc).expect("read"), None);
        assert_eq!(
            simulated_signature(&team).expect("read"),
            Some((TEAM.to_string(), "com.agentharbor.ah".to_string()))
        );
        assert_eq!(
            partition_identity(&team).expect("partition"),
            format!("teamid:{TEAM}")
        );
        assert_eq!(
            partition_identity(&ad_hoc).expect("partition"),
            code_identity(&ad_hoc).expect("identity")
        );
        let mut malformed = b"x".to_vec();
        malformed.extend_from_slice(SIGNATURE_MARKER);
        malformed.extend_from_slice(b"\n");
        let malformed = fixture.binary("malformed/ah", &malformed);
        assert!(simulated_signature(&malformed).is_err());
    }

    /// Decision Q108's signing follow-up: builds signed by one Apple team
    /// share the partition (`teamid:`) and the access-list identity (team
    /// and signing identifier) of an item one of them created, so a later
    /// build at a new store path reads it without a dialog. An ad-hoc build
    /// and a build of another team are still refused.
    #[test]
    fn team_signed_builds_read_an_item_another_build_of_the_team_created() {
        let fixture = Fixture::new();
        let a = fixture.binary(
            "nix/store/aaa-agent-harbor-cli-0.6.16/bin/.ah-wrapped",
            &signed(b"build A", TEAM),
        );
        let b = fixture.binary(
            "nix/store/bbb-agent-harbor-cli-0.6.17/bin/.ah-wrapped",
            &signed(b"build B", TEAM),
        );
        let ad_hoc = fixture.binary("nix/store/ccc/bin/.ah-wrapped", b"build C");
        let other_team = fixture.binary(
            "nix/store/ddd/bin/.ah-wrapped",
            &signed(b"build D", "TEAM000002"),
        );
        assert_ne!(code_identity(&a).ok(), code_identity(&ad_hoc).ok());
        fixture
            .store(&a, &[&a], KeystoreInteraction::NotAllowed)
            .put(FP, "KEY")
            .expect("A creates the item");
        let item = fixture.state().items.get(FP).cloned().expect("item");
        assert_eq!(
            item.partitions,
            vec![format!("teamid:{TEAM}")],
            "created in the team's partition, with no explicit step"
        );
        let launch_b = fixture.store(&b, &[&b], KeystoreInteraction::NotAllowed);
        assert_eq!(
            launch_b.get(FP).expect("B reads").expect("present").as_str(),
            "KEY"
        );
        assert_eq!(
            launch_b.access(FP).expect("access"),
            KeyAccess::Restricted,
            "A's entry admits B by its requirement"
        );
        assert_eq!(
            launch_b.build_partition(),
            BuildPartition::Team(TEAM.into())
        );
        for refused in [&ad_hoc, &other_team] {
            let error = fixture
                .store(refused, &[refused], KeystoreInteraction::NotAllowed)
                .get(FP)
                .expect_err("outside the team");
            assert!(
                matches!(error, CaKeyStoreError::NotAuthorized { .. }),
                "{error}"
            );
        }
        assert_eq!(
            fixture
                .store(&ad_hoc, &[&ad_hoc], KeystoreInteraction::NotAllowed)
                .build_partition(),
            BuildPartition::ThisBuildOnly
        );
        assert_eq!(fixture.state().dialogs(), 0);
    }

    /// The migration: an item an ad-hoc build created is in that build's
    /// partition, so the first team-signed build is refused without a
    /// dialog; one approval and the re-creation put the item in the team's
    /// partition, and the next team-signed build needs nothing.
    #[test]
    fn one_recreation_moves_an_ad_hoc_item_into_the_teams_partition() {
        let fixture = Fixture::new();
        let ad_hoc = fixture.binary("store-a/ah", b"A");
        let b = fixture.binary("store-b/ah", &signed(b"B", TEAM));
        let c = fixture.binary("store-c/ah", &signed(b"C", TEAM));
        fixture
            .store(&ad_hoc, &[&ad_hoc], KeystoreInteraction::Allowed)
            .put(FP, "KEY")
            .expect("the ad-hoc build creates the item");
        let launch_b = fixture.store(&b, &[&b], KeystoreInteraction::NotAllowed);
        assert!(matches!(
            launch_b.get(FP),
            Err(CaKeyStoreError::NotAuthorized { .. })
        ));
        assert_eq!(fixture.state().dialogs(), 0);

        fixture.approve(Approval::Approve);
        let repair_b = fixture.store(&b, &[&b], KeystoreInteraction::Allowed);
        let key = repair_b.get(FP).expect("approved").expect("present");
        repair_b.put(FP, &key).expect("re-created as the team's");
        assert_eq!(fixture.state().dialogs(), 1);
        let item = fixture.state().items.get(FP).cloned().expect("item");
        assert_eq!(item.partitions, vec![format!("teamid:{TEAM}")]);

        fixture.approve(Approval::Deny);
        let launch_c = fixture.store(&c, &[&c], KeystoreInteraction::NotAllowed);
        assert_eq!(
            launch_c.get(FP).expect("C reads").expect("present").as_str(),
            "KEY"
        );
        assert_eq!(launch_c.access(FP).expect("access"), KeyAccess::Restricted);
        assert_eq!(fixture.state().dialogs(), 1, "no dialog for C");
        assert!(
            fixture
                .store(&ad_hoc, &[&ad_hoc], KeystoreInteraction::NotAllowed)
                .get(FP)
                .is_err(),
            "the ad-hoc build is outside the re-created item"
        );
    }

    /// The repair's re-creation deletes the item before it adds it again.
    /// Interrupted in between, the key must stay readable (from the staged
    /// copy) so the next run can finish, and a finished run leaves one item.
    #[test]
    fn a_replace_interrupted_after_the_delete_keeps_the_key_readable() {
        let fixture = Fixture::new();
        let a = fixture.binary("store-a/ah", b"A");
        let store = fixture.store(&a, &[&a], KeystoreInteraction::NotAllowed);
        store.put(FP, "KEY").expect("create");
        assert_eq!(
            fixture.state().items.keys().cloned().collect::<Vec<_>>(),
            vec![FP.to_string()],
            "a finished replace leaves no staged copy"
        );

        let mut state = fixture.state();
        state.interrupt_create_of = Some(FP.to_string());
        state.save(&fixture.state).expect("save");
        store.put(FP, "KEY").expect_err("interrupted after the delete");
        assert!(!fixture.state().items.contains_key(FP), "the item is gone");
        assert_eq!(
            store.get(FP).expect("read").expect("the staged copy").as_str(),
            "KEY"
        );
        assert!(store.contains(FP).expect("contains"));
        assert_eq!(store.access(FP).expect("access"), KeyAccess::Restricted);

        store.put(FP, "KEY").expect("the next run finishes");
        assert_eq!(
            fixture.state().items.keys().cloned().collect::<Vec<_>>(),
            vec![FP.to_string()]
        );
        assert!(store.remove(FP).expect("remove"));
        assert!(fixture.state().items.is_empty());
    }

    #[test]
    fn errors_never_echo_the_secret() {
        let fixture = Fixture::new();
        let a = fixture.binary("a", b"A");
        let b = fixture.binary("b", b"B");
        fixture
            .store(&a, &[&a], KeystoreInteraction::Allowed)
            .put(FP, "SECRET-KEY-MATERIAL")
            .expect("create");
        let error = fixture
            .store(&b, &[&b], KeystoreInteraction::NotAllowed)
            .get(FP)
            .expect_err("refused");
        assert!(!error.to_string().contains("SECRET-KEY-MATERIAL"));
        assert!(!format!("{error:?}").contains("SECRET-KEY-MATERIAL"));
    }
}
