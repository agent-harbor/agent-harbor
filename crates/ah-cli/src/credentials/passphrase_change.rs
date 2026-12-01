// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials passphrase change`: change the passphrase that protects
//! this device's copy of the vault (CRED-AREQ12, CRED-AREQ11).
//!
//! The behaviour is `specs/CLI/credentials.md` § ah credentials passphrase
//! change; the procedure and its recovery are `specs/Credential-Automation.md`
//! § The Vault Passphrase on a Device → Changing the passphrase. In order:
//!
//! 1. Take the store's change lock without waiting
//!    (`passphrase_change_in_progress` when another change holds it), finish
//!    or roll back a change an earlier process left, and refuse a store with
//!    no vault or with a pending device enrollment.
//! 2. Obtain the current passphrase by steps 1, 2, 3 and 5 of the VAULT
//!    UNLOCK ORDER ([`resolve_current`]) and check it opens `vault/umk.json`
//!    (and `vault/this-device.json`), before the new passphrase is asked for.
//! 3. Obtain the new passphrase: a file, the first line of stdin, or typed
//!    twice without echo ([`read_new`]). Never an argument or a variable.
//! 4. Re-wrap the vault's items (`ah_vault::Vault::passphrase_change_items`)
//!    and re-encrypt the registry's `.enc` files the current passphrase opens
//!    (`ah_credentials::passphrase_change::plan_reencryption`), in memory.
//! 5. Replace them all at once (`ah_vault::ChangeLock::commit`), which rolls
//!    back a failure before its commit.
//!
//! Every refusal of steps 1-3 happens before anything is written. The command
//! never writes a passphrase source; it names the one that supplied the
//! current passphrase (`stale_source`), since that source now holds a
//! passphrase that no longer opens the store.

#![allow(clippy::disallowed_methods)] // CLI is allowed to print to stdout/stderr

use std::io::IsTerminal as _;
use std::path::{Path, PathBuf};

use ah_credentials::CredentialsConfig;
use ah_credentials::passphrase_change::{EncryptedFile, plan_reencryption};
use ah_vault::{ChangeLock, ChangeStage, EnvironmentPassphraseSource, Vault, VaultPaths};
use serde_json::json;
use zeroize::Zeroizing;

use crate::credentials::vault_unlock::{
    VAULT_PASSPHRASE_CREDENTIAL, VAULT_PASSPHRASE_PROMPT, default_passphrase_file,
    systemd_credential_passphrase,
};

/// The first prompt for the new passphrase.
pub const NEW_PASSPHRASE_PROMPT: &str = "New vault passphrase: ";
/// The second prompt for the new passphrase.
pub const REPEAT_PASSPHRASE_PROMPT: &str = "Repeat the new vault passphrase: ";

/// A refusal or failure of the command: an error code of the spec's ERRORS
/// table and a message. Displayed as `<code>: <message>`; the message never
/// contains a passphrase or a file's contents.
#[derive(Debug)]
pub struct PassphraseChangeError {
    /// The code (`wrong_current_passphrase`, ...).
    pub code: &'static str,
    /// What happened.
    pub message: String,
}

impl PassphraseChangeError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for PassphraseChangeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for PassphraseChangeError {}

type ChangeResult<T> = std::result::Result<T, PassphraseChangeError>;

/// Where the new passphrase comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NewPassphraseFrom {
    /// Typed twice at the terminal, without echo.
    Prompt,
    /// The contents of this file, trailing line terminators removed.
    File(PathBuf),
    /// The first line of stdin.
    Stdin,
}

impl NewPassphraseFrom {
    fn name(&self) -> &'static str {
        match self {
            Self::Prompt => "prompt",
            Self::File(_) => "file",
            Self::Stdin => "stdin",
        }
    }
}

/// Which source supplied the current passphrase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CurrentSource {
    /// `--passphrase`.
    Flag,
    /// `AH_VAULT_PASSPHRASE`.
    Variable,
    /// The file `AH_VAULT_PASSPHRASE_FILE` names.
    VariableFile,
    /// The systemd credential `agent-harbor.vault-passphrase`.
    SystemdCredential,
    /// The default passphrase file (only without `AH_HOME`).
    DefaultFile,
    /// Typed at the prompt on a terminal.
    Prompt,
    /// Read from a stdin that is not a terminal.
    Stdin,
}

impl CurrentSource {
    /// The name `current_source` reports.
    pub fn name(self) -> &'static str {
        match self {
            Self::Flag => "flag",
            Self::Variable => "AH_VAULT_PASSPHRASE",
            Self::VariableFile => "AH_VAULT_PASSPHRASE_FILE",
            Self::SystemdCredential => "systemd-credential",
            Self::DefaultFile => "default-file",
            Self::Prompt => "prompt",
            Self::Stdin => "stdin",
        }
    }

    /// Whether this source keeps the passphrase beyond the command, so that
    /// after a change it holds one that no longer opens the store.
    fn is_kept(self) -> bool {
        matches!(
            self,
            Self::Variable | Self::VariableFile | Self::SystemdCredential | Self::DefaultFile
        )
    }
}

/// What the command did.
#[derive(Debug)]
pub struct ChangeReport {
    /// True for `changed`, false for `unchanged`.
    pub changed: bool,
    /// The credentials directory.
    pub store: PathBuf,
    /// Where the current passphrase came from.
    pub current_source: CurrentSource,
    /// Where the new passphrase came from.
    pub new_source: &'static str,
    /// Whether `vault/this-device.json` was re-wrapped.
    pub device_keys: bool,
    /// How many 2FA factors were re-encrypted.
    pub factors: usize,
    /// How many encrypted registry credentials were re-encrypted.
    pub encrypted_credentials: usize,
    /// The `.enc` files the current passphrase does not open.
    pub left_unchanged: Vec<EncryptedFile>,
    /// The other devices of the vault, which keep their passphrases.
    pub other_devices: usize,
    /// Why the clean-up after the commit did not complete, if it did not.
    pub cleanup_warning: Option<String>,
}

impl ChangeReport {
    /// The source that still holds the old passphrase, if the change was made.
    pub fn stale_source(&self) -> Option<&'static str> {
        (self.changed && self.current_source.is_kept()).then(|| self.current_source.name())
    }

    /// The `--json` document of the spec's OUTPUT section.
    pub fn to_json(&self) -> serde_json::Value {
        json!({
            "status": if self.changed { "changed" } else { "unchanged" },
            "store": self.store.display().to_string(),
            "current_source": self.current_source.name(),
            "new_source": self.new_source,
            "rewrapped": {
                "vault_key": self.changed,
                "device_keys": self.device_keys,
                "factors": self.factors,
                "encrypted_credentials": self.encrypted_credentials,
            },
            "left_unchanged": self.left_unchanged.iter().map(|file| json!({
                "path": file.relative,
                "reason": "other_passphrase",
            })).collect::<Vec<_>>(),
            "stale_source": self.stale_source(),
            "other_devices": self.other_devices,
        })
    }
}

/// `ah credentials passphrase change`: run the change on the store `config`
/// resolves and print the report.
pub fn run_passphrase_change(
    config: &CredentialsConfig,
    explicit_current: Option<String>,
    new_from: NewPassphraseFrom,
    json: bool,
) -> anyhow::Result<()> {
    let store = config
        .storage_dir()
        .map_err(|e| anyhow::anyhow!("resolve credentials storage dir: {e}"))?;
    let mut hook = test_fault_hook();
    let report = change_passphrase(&store, explicit_current, &new_from, &mut hook)?;
    print_report(&report, json)
}

/// Change the passphrase of the store at `store` (see the module
/// documentation). `hook` is called at each [`ChangeStage`]; production
/// passes [`test_fault_hook`], which does nothing in a release build.
pub fn change_passphrase(
    store: &Path,
    explicit_current: Option<String>,
    new_from: &NewPassphraseFrom,
    hook: &mut dyn FnMut(ChangeStage) -> std::io::Result<()>,
) -> ChangeResult<ChangeReport> {
    let paths = VaultPaths::new(store);
    let not_initialized = || {
        PassphraseChangeError::new(
            "vault_not_initialized",
            format!("no vault/umk.json on the store at {}", store.display()),
        )
    };
    if !paths.vault_dir().is_dir() {
        return Err(not_initialized());
    }
    // Step 1: the lock, taken before the store is read, so that a change
    // already running is refused rather than waited for.
    let lock = ChangeLock::try_acquire(&paths)
        .map_err(|e| failed(format!("take the passphrase-change lock: {e}")))?
        .ok_or_else(|| {
            PassphraseChangeError::new(
                "passphrase_change_in_progress",
                format!(
                    "another `ah credentials passphrase change` holds the lock of the store at {}",
                    store.display()
                ),
            )
        })?;
    hook(ChangeStage::Locked).map_err(|e| failed(format!("interrupted at stage locked: {e}")))?;
    lock.recover()
        .map_err(|e| failed(format!("finish an interrupted passphrase change: {e}")))?;

    let vault = Vault::open(store);
    if !vault.is_initialized() {
        return Err(not_initialized());
    }
    if paths.pending_enrollment_file().exists() {
        return Err(PassphraseChangeError::new(
            "enrollment_pending",
            "a device enrollment is posted and unanswered (vault/pending-enrollment.json); \
             finish it with `ah credentials device enroll` first",
        ));
    }

    let stdin_is_terminal = std::io::stdin().is_terminal();
    check_new_passphrase_source(new_from, stdin_is_terminal)?;
    let (current, current_source) = resolve_current(
        &vault,
        explicit_current,
        *new_from == NewPassphraseFrom::Stdin,
        stdin_is_terminal,
    )?;
    let new = read_new(new_from)?;

    let device_ids = device_census(&vault)?;
    if *new == *current {
        return Ok(ChangeReport {
            changed: false,
            store: store.to_path_buf(),
            current_source,
            new_source: new_from.name(),
            device_keys: false,
            factors: 0,
            encrypted_credentials: 0,
            left_unchanged: Vec::new(),
            other_devices: device_ids,
            cleanup_warning: None,
        });
    }

    // Step 4, in memory.
    let mut items = vault.passphrase_change_items(&current, &new).map_err(|e| match e {
        ah_vault::VaultError::Crypto(_) => wrong_current(),
        other => failed(format!("re-wrap the vault key: {other}")),
    })?;
    let device_keys = items.len() > 1;
    let plan = plan_reencryption(store, &current, &new)
        .map_err(|e| failed(format!("re-encrypt the passphrase-encrypted files: {e}")))?;
    items.extend(plan.items);

    // Step 5.
    let committed = lock.commit(items, hook).map_err(|failure| {
        PassphraseChangeError::new("passphrase_change_failed", failure.to_string())
    })?;
    Ok(ChangeReport {
        changed: true,
        store: store.to_path_buf(),
        current_source,
        new_source: new_from.name(),
        device_keys,
        factors: plan.factors,
        encrypted_credentials: plan.credentials,
        left_unchanged: plan.left_unchanged,
        other_devices: device_ids,
        cleanup_warning: committed.cleanup_warning,
    })
}

fn failed(message: String) -> PassphraseChangeError {
    PassphraseChangeError::new("passphrase_change_failed", message)
}

fn wrong_current() -> PassphraseChangeError {
    PassphraseChangeError::new(
        "wrong_current_passphrase",
        "the current passphrase does not open this store's vault",
    )
}

/// The refusals about the new passphrase's source that need nothing read.
fn check_new_passphrase_source(
    new_from: &NewPassphraseFrom,
    stdin_is_terminal: bool,
) -> ChangeResult<()> {
    match new_from {
        NewPassphraseFrom::Stdin if stdin_is_terminal => Err(PassphraseChangeError::new(
            "new_passphrase_stdin_is_terminal",
            "--new-passphrase-stdin reads a pipe, and stdin is a terminal; leave the flag out to \
             be asked for the new passphrase without echo",
        )),
        NewPassphraseFrom::Prompt if !stdin_is_terminal => Err(PassphraseChangeError::new(
            "new_passphrase_required",
            "stdin is not a terminal: give the new passphrase with --new-passphrase-file or \
             --new-passphrase-stdin",
        )),
        _ => Ok(()),
    }
}

/// The current passphrase by steps 1, 2, 3 and 5 of the VAULT UNLOCK ORDER
/// (`specs/CLI/credentials.md` § ah credentials passphrase change, THE
/// CURRENT PASSPHRASE). A passphrase from steps 1-2 that does not open the
/// store is `wrong_current_passphrase`, not a reason to go on; the default
/// file (step 3) is skipped when it does not; the prompt (step 5) is refused
/// with `stdin_needed_twice` when the new passphrase is read from stdin.
fn resolve_current(
    vault: &Vault,
    explicit: Option<String>,
    new_from_stdin: bool,
    stdin_is_terminal: bool,
) -> ChangeResult<(Zeroizing<String>, CurrentSource)> {
    let opens = |passphrase: &str| {
        vault
            .passphrase_opens_store(passphrase)
            .map_err(|e| failed(format!("read the vault's wrapping: {e}")))
    };
    let checked = |passphrase: Zeroizing<String>, source: CurrentSource| {
        if opens(&passphrase)? {
            Ok((passphrase, source))
        } else {
            Err(wrong_current())
        }
    };

    // Step 1.
    if let Some(flag) = explicit.filter(|value| !value.is_empty()) {
        return checked(Zeroizing::new(flag), CurrentSource::Flag);
    }
    if let Some((passphrase, source)) = ah_vault::passphrase_from_environment_with_source() {
        let source = match source {
            EnvironmentPassphraseSource::Variable => CurrentSource::Variable,
            EnvironmentPassphraseSource::File => CurrentSource::VariableFile,
        };
        return checked(Zeroizing::new(passphrase), source);
    }
    // Step 2.
    let credential =
        ah_proxy_ca_custody::SystemdCredential::named_from_env(VAULT_PASSPHRASE_CREDENTIAL);
    let from_credential = systemd_credential_passphrase(credential).map_err(|e| {
        PassphraseChangeError::new("vault_passphrase_source_refused", format!("{e:#}"))
    })?;
    if let Some(passphrase) = from_credential {
        return checked(passphrase, CurrentSource::SystemdCredential);
    }
    // Step 3: skipped silently when it does not open the store.
    if let Some(passphrase) = default_passphrase_file().map(Zeroizing::new) {
        if opens(&passphrase)? {
            return Ok((passphrase, CurrentSource::DefaultFile));
        }
    }
    // Step 5.
    if new_from_stdin {
        return Err(PassphraseChangeError::new(
            "stdin_needed_twice",
            "the current passphrase would be read from stdin too: supply it with --passphrase, \
             AH_VAULT_PASSPHRASE or AH_VAULT_PASSPHRASE_FILE",
        ));
    }
    let answer = ah_secret_prompt::prompt_secret(VAULT_PASSPHRASE_PROMPT)
        .map_err(|e| failed(format!("read the current vault passphrase: {e}")))?;
    if answer.is_empty() {
        return Err(PassphraseChangeError::new(
            "no_vault_passphrase_provided",
            "no vault passphrase provided",
        ));
    }
    let source = if stdin_is_terminal {
        CurrentSource::Prompt
    } else {
        CurrentSource::Stdin
    };
    checked(Zeroizing::new(answer.as_str().to_owned()), source)
}

/// The new passphrase from `new_from` (THE NEW PASSPHRASE): non-empty UTF-8,
/// nothing else trimmed or required.
fn read_new(new_from: &NewPassphraseFrom) -> ChangeResult<Zeroizing<String>> {
    let empty =
        || PassphraseChangeError::new("empty_new_passphrase", "the new passphrase is empty");
    let read = |prompt: &str| {
        ah_secret_prompt::read_secret(prompt, ah_secret_prompt::PipedPrompt::Hide)
            .map_err(|e| failed(format!("read the new vault passphrase: {e}")))
    };
    match new_from {
        NewPassphraseFrom::File(path) => {
            let new = read_new_passphrase_file(path)?;
            if new.is_empty() {
                return Err(empty());
            }
            Ok(new)
        }
        NewPassphraseFrom::Stdin => {
            let answer = read(NEW_PASSPHRASE_PROMPT)?;
            if answer.is_empty() {
                return Err(empty());
            }
            Ok(Zeroizing::new(answer.as_str().to_owned()))
        }
        NewPassphraseFrom::Prompt => {
            let first = read(NEW_PASSPHRASE_PROMPT)?;
            if first.is_empty() {
                return Err(empty());
            }
            let second = read(REPEAT_PASSPHRASE_PROMPT)?;
            if *first != *second {
                return Err(PassphraseChangeError::new(
                    "new_passphrase_mismatch",
                    "the two answers differ; nothing was changed",
                ));
            }
            Ok(Zeroizing::new(first.as_str().to_owned()))
        }
    }
}

/// The new passphrase in the file at `path`: its contents with the trailing
/// line terminators removed, as `AH_VAULT_PASSPHRASE_FILE` is read. An
/// unreadable or non-UTF-8 file is `new_passphrase_unreadable`, naming the
/// path and the error kind and never the contents. An empty result is
/// returned as such.
fn read_new_passphrase_file(path: &Path) -> ChangeResult<Zeroizing<String>> {
    let unreadable = |what: String| {
        PassphraseChangeError::new(
            "new_passphrase_unreadable",
            format!("--new-passphrase-file '{}' {what}", path.display()),
        )
    };
    let bytes = Zeroizing::new(
        std::fs::read(path).map_err(|e| unreadable(format!("cannot be read ({})", e.kind())))?,
    );
    let text = std::str::from_utf8(&bytes).map_err(|_| unreadable("is not UTF-8".into()))?;
    Ok(Zeroizing::new(
        text.trim_end_matches(['\n', '\r']).to_owned(),
    ))
}

/// The number of the vault's other devices (the roster less this device).
fn device_census(vault: &Vault) -> ChangeResult<usize> {
    let roster = vault
        .read_devices()
        .map_err(|e| failed(format!("read the device roster: {e}")))?;
    let this_id = if vault.is_device() {
        Some(
            vault
                .read_this_device()
                .map_err(|e| failed(format!("read vault/this-device.json: {e}")))?
                .id,
        )
    } else {
        None
    };
    Ok(roster
        .devices
        .iter()
        .filter(|device| Some(&device.id) != this_id.as_ref())
        .count())
}

/// Print `report`: the JSON document on stdout, or the text report on
/// stdout with its warnings on stderr.
fn print_report(report: &ChangeReport, json: bool) -> anyhow::Result<()> {
    if let Some(source) = report.stale_source() {
        eprintln!(
            "warning: {source} still holds the old passphrase, which no longer opens this store; \
             replace it with the new one"
        );
    }
    if let Some(warning) = &report.cleanup_warning {
        eprintln!(
            "warning: the passphrase was changed, but removing the old wrappings did not \
             complete ({warning}); the next `ah` command that reads the store removes them"
        );
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&report.to_json())?);
        return Ok(());
    }
    if !report.changed {
        println!(
            "The new vault passphrase is the current one; nothing was changed ({}).",
            report.store.display()
        );
        return Ok(());
    }
    println!(
        "Changed the vault passphrase of this device's store at {}.",
        report.store.display()
    );
    println!(
        "  Re-wrapped: the vault key{}, {} 2FA factor(s), {} encrypted credential(s).",
        if report.device_keys {
            ", this device's keys"
        } else {
            ""
        },
        report.factors,
        report.encrypted_credentials
    );
    for file in &report.left_unchanged {
        println!(
            "  Left as it is (encrypted under another passphrase): {}",
            file.relative
        );
    }
    if let Some(source) = report.stale_source() {
        println!("  Stale passphrase source: {source} (still holds the old passphrase)");
    }
    println!(
        "  Other devices of this vault: {} (each keeps its own passphrase).",
        report.other_devices
    );
    println!("  Restart a running `ah` daemon: it still holds the old passphrase.");
    Ok(())
}

/// `AH_TEST_PASSPHRASE_CHANGE_FAULT`: a debug-build-only seam that interrupts
/// the change at a [`ChangeStage`], for the tests of
/// `crates/ah-cli/tests/credentials_passphrase_change.rs`. `fail:<stage>`
/// makes the change fail there (as a write error would); `pause:<stage>`
/// creates the file `AH_TEST_PASSPHRASE_CHANGE_PAUSED` names and waits there,
/// so that the test can kill the process at that point (as a crash or a power
/// loss would) or run another command beside it. A release build never reads
/// either variable.
#[cfg(debug_assertions)]
const FAULT_ENV: &str = "AH_TEST_PASSPHRASE_CHANGE_FAULT";

/// See [`FAULT_ENV`].
#[cfg(debug_assertions)]
const PAUSED_MARKER_ENV: &str = "AH_TEST_PASSPHRASE_CHANGE_PAUSED";

/// How long a `pause:` fault waits before it fails the change, so that a test
/// that forgot to kill the process does not leave it running.
#[cfg(debug_assertions)]
const PAUSE_LIMIT: std::time::Duration = std::time::Duration::from_secs(300);

/// What a test fault does.
#[cfg(debug_assertions)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FaultAction {
    Fail,
    Pause,
}

/// `fail:<stage>` / `pause:<stage>` ([`FAULT_ENV`]).
#[cfg(debug_assertions)]
fn parse_fault(value: &str) -> Option<(FaultAction, ChangeStage)> {
    let (action, stage) = value.split_once(':')?;
    let action = match action {
        "fail" => FaultAction::Fail,
        "pause" => FaultAction::Pause,
        _ => return None,
    };
    Some((action, ChangeStage::parse(stage)?))
}

/// The hook production passes to the change: in a debug build, the fault a
/// test asked for ([`FAULT_ENV`]); otherwise nothing.
pub fn test_fault_hook() -> impl FnMut(ChangeStage) -> std::io::Result<()> {
    #[cfg(debug_assertions)]
    let fault = std::env::var(FAULT_ENV).ok().as_deref().and_then(parse_fault);
    move |stage| {
        #[cfg(debug_assertions)]
        if let Some((action, at)) = fault {
            if at == stage {
                match action {
                    FaultAction::Fail => {
                        return Err(std::io::Error::other(format!(
                            "a failure injected for a test ({FAULT_ENV})"
                        )));
                    }
                    FaultAction::Pause => {
                        if let Some(marker) = std::env::var_os(PAUSED_MARKER_ENV) {
                            std::fs::write(&marker, stage.name())?;
                        }
                        std::thread::sleep(PAUSE_LIMIT);
                        return Err(std::io::Error::other(format!(
                            "a pause injected for a test ({FAULT_ENV}) was not ended"
                        )));
                    }
                }
            }
        }
        let _ = stage;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_new_passphrase_file_loses_only_its_line_terminators() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("new");
        for (content, expected) in [
            ("  spaced pass \n", "  spaced pass "),
            ("pass\r\n\n", "pass"),
            ("pass", "pass"),
            ("\n", ""),
        ] {
            std::fs::write(&path, content).expect("write");
            assert_eq!(
                read_new_passphrase_file(&path).expect("read").as_str(),
                expected
            );
        }
    }

    /// An unreadable or non-UTF-8 file is `new_passphrase_unreadable`; the
    /// message names the path, never the contents.
    #[test]
    fn an_unreadable_new_passphrase_file_names_the_path_and_not_the_contents() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("missing");
        let error = read_new_passphrase_file(&missing).expect_err("missing");
        assert_eq!(error.code, "new_passphrase_unreadable");
        assert!(error.message.contains(&missing.display().to_string()));

        let binary = dir.path().join("binary");
        std::fs::write(&binary, b"secret\xff\xfe").expect("write");
        let error = read_new_passphrase_file(&binary).expect_err("not UTF-8");
        assert_eq!(error.code, "new_passphrase_unreadable");
        assert!(!error.to_string().contains("secret"), "{error}");
    }

    #[test]
    fn the_source_of_the_new_passphrase_is_checked_against_the_terminal() {
        let check = |from: NewPassphraseFrom, terminal: bool| {
            check_new_passphrase_source(&from, terminal).err().map(|e| e.code)
        };
        assert_eq!(
            check(NewPassphraseFrom::Stdin, true),
            Some("new_passphrase_stdin_is_terminal")
        );
        assert_eq!(check(NewPassphraseFrom::Stdin, false), None);
        assert_eq!(
            check(NewPassphraseFrom::Prompt, false),
            Some("new_passphrase_required")
        );
        assert_eq!(check(NewPassphraseFrom::Prompt, true), None);
        assert_eq!(check(NewPassphraseFrom::File("f".into()), false), None);
        assert_eq!(check(NewPassphraseFrom::File("f".into()), true), None);
    }

    /// Only a source that keeps the passphrase is stale after a change, and
    /// nothing is stale when nothing changed.
    #[test]
    fn the_stale_source_is_a_kept_source_of_a_changed_passphrase() {
        let report = |changed: bool, source: CurrentSource| ChangeReport {
            changed,
            store: PathBuf::from("/store"),
            current_source: source,
            new_source: "file",
            device_keys: true,
            factors: 0,
            encrypted_credentials: 0,
            left_unchanged: Vec::new(),
            other_devices: 0,
            cleanup_warning: None,
        };
        for (source, stale) in [
            (CurrentSource::Flag, None),
            (CurrentSource::Prompt, None),
            (CurrentSource::Stdin, None),
            (CurrentSource::Variable, Some("AH_VAULT_PASSPHRASE")),
            (
                CurrentSource::VariableFile,
                Some("AH_VAULT_PASSPHRASE_FILE"),
            ),
            (CurrentSource::SystemdCredential, Some("systemd-credential")),
            (CurrentSource::DefaultFile, Some("default-file")),
        ] {
            assert_eq!(report(true, source).stale_source(), stale, "{source:?}");
            assert_eq!(report(false, source).stale_source(), None, "{source:?}");
        }
        let json = report(false, CurrentSource::Variable).to_json();
        assert_eq!(json["status"], "unchanged");
        assert_eq!(json["rewrapped"]["vault_key"], false);
        assert_eq!(json["stale_source"], serde_json::Value::Null);
    }

    #[cfg(debug_assertions)]
    #[test]
    fn test_faults_parse() {
        assert_eq!(
            parse_fault("fail:renaming"),
            Some((FaultAction::Fail, ChangeStage::Renaming))
        );
        assert_eq!(
            parse_fault("pause:locked"),
            Some((FaultAction::Pause, ChangeStage::Locked))
        );
        assert_eq!(parse_fault("explode:locked"), None);
        assert_eq!(parse_fault("fail:nowhere"), None);
        assert_eq!(parse_fault("fail"), None);
    }
}
