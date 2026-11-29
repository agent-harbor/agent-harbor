// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The one place `ah` unlocks the local vault for ordinary use.
//!
//! Every command that only needs the *live* vault (to seal, unseal, sign, or
//! unwrap a Team Key) goes through [`unlock_vault`] / [`try_unlock_vault`], which
//! apply one precedence order:
//!
//! 1. an explicit passphrase (a `--passphrase`/`--vault-passphrase` flag) or a
//!    non-empty `AH_VAULT_PASSPHRASE` — the operator asked for the passphrase
//!    path, so it wins and a wrong passphrase is an error, not a fallback;
//! 2. the **systemd encrypted credential** `agent-harbor.vault-passphrase`, the
//!    file of that name in `$CREDENTIALS_DIRECTORY` when the variable is set
//!    (a unit that loads it with `LoadCredentialEncrypted=`): the custodian's
//!    unattended sync (`specs/Vault-Account-Registry.md` § The custodian syncs
//!    unattended, decision Q75). Read with the rules of the proxy's CA key
//!    credential (`ah_proxy_ca_custody::SystemdCredential`): a symlink, a file
//!    readable by group or others, or another user's, is refused, and the unlock
//!    fails rather than falling through; the passphrase is never stored
//!    elsewhere;
//! 3. the **OS keystore** (`os-keychain`), when that method is enrolled on this
//!    vault and the preferred method is not `password` — no prompt at all;
//! 4. the passphrase prompt ([`prompt_passphrase`]: no echo on a terminal,
//!    CRED-AREQ11), subject to a [`PromptPolicy`].
//!
//! A keystore failure in step 3 (entry deleted, access denied, no native store
//! linked) is not fatal: it is logged and the flow falls through to step 4, and
//! if no passphrase can be obtained there either the error names both causes.
//!
//! Commands that must *re-wrap* the User Master Key or create a new decryption
//! path (`init`, enrolling/rotating unlock methods, recovery-kit export/rotation,
//! org escrow, device revocation) deliberately do not use this module: they
//! call [`resolve_vault_passphrase`] and require the knowledge factor. See the
//! comments at those call sites.

use ah_vault::{UnlockMethod, Vault};
use anyhow::{Context, Result, anyhow, bail};
use std::io::IsTerminal as _;

/// Environment variable that supplies the vault passphrase non-interactively.
pub use ah_vault::VAULT_PASSPHRASE_ENV;

/// The name of the systemd encrypted credential that holds the vault
/// passphrase on a headless custodian (decision Q75): the credential id of
/// `LoadCredentialEncrypted=` and the `--name=` given to `systemd-creds
/// encrypt`.
pub const VAULT_PASSPHRASE_CREDENTIAL: &str = "agent-harbor.vault-passphrase";

/// Tracing target for vault-unlock decisions.
const LOG_TARGET: &str = "ah::credentials::vault_unlock";

/// Whether the unlock flow may fall back to prompting for the passphrase when
/// neither a flag, the environment, nor the OS keystore unlocked the vault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptPolicy {
    /// Read the passphrase from stdin (a piped passphrase works too). An empty
    /// answer — including EOF on a non-interactive stdin — is an error.
    Always,
    /// Prompt only when stdin is a terminal; otherwise leave the vault locked.
    /// For callers that can proceed (degraded) without plaintext.
    IfTerminal,
    /// Never prompt (background work such as the daemon's periodic sync).
    Never,
}

/// How the vault was unlocked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnlockedHow {
    /// With this passphrase (flag, `AH_VAULT_PASSPHRASE`, or the prompt).
    /// Callers that also decrypt passphrase-encrypted registry entries reuse it.
    Passphrase(String),
    /// Through the OS keystore, without a passphrase.
    OsKeychain,
    /// With the passphrase of the systemd credential
    /// [`VAULT_PASSPHRASE_CREDENTIAL`] (decision Q75).
    SystemdCredential(String),
}

impl UnlockedHow {
    /// The passphrase that unlocked the vault, if the passphrase path was used.
    /// `None` after an OS-keystore unlock: there is no passphrase in hand then.
    pub fn passphrase(&self) -> Option<&str> {
        match self {
            Self::Passphrase(p) | Self::SystemdCredential(p) => Some(p),
            Self::OsKeychain => None,
        }
    }

    /// Where the unlock came from, for reports: `passphrase`,
    /// `systemd-credential` or `os-keychain`.
    pub fn source(&self) -> &'static str {
        match self {
            Self::Passphrase(_) => "passphrase",
            Self::SystemdCredential(_) => "systemd-credential",
            Self::OsKeychain => "os-keychain",
        }
    }

    /// The unlock method this corresponds to (for reporting).
    pub fn method(&self) -> UnlockMethod {
        match self {
            Self::Passphrase(_) | Self::SystemdCredential(_) => UnlockMethod::Password,
            Self::OsKeychain => UnlockMethod::OsKeychain,
        }
    }
}

/// Unlock `vault` for ordinary use, prompting for the passphrase as a last
/// resort. See the module docs for the precedence order.
pub fn unlock_vault(vault: &mut Vault, explicit: Option<String>) -> Result<UnlockedHow> {
    try_unlock_vault(vault, explicit, PromptPolicy::Always)?
        // `PromptPolicy::Always` either yields a passphrase or errors, so the
        // vault is never left locked here; keep a real error rather than panic.
        .ok_or_else(|| anyhow!("vault is locked and no passphrase was provided"))
}

/// Unlock `vault` like [`unlock_vault`], but with a configurable prompt policy.
/// `Ok(None)` means the vault stays locked because no passphrase could be
/// obtained without violating `policy` (never for [`PromptPolicy::Always`]).
pub fn try_unlock_vault(
    vault: &mut Vault,
    explicit: Option<String>,
    policy: PromptPolicy,
) -> Result<Option<UnlockedHow>> {
    let env = env_passphrase();
    if non_empty(explicit.clone()).is_none() && non_empty(env.clone()).is_none() {
        let credential =
            ah_proxy_ca_custody::SystemdCredential::named_from_env(VAULT_PASSPHRASE_CREDENTIAL);
        if let Some(how) = unlock_with_systemd_credential(vault, credential)? {
            tracing::debug!(target: LOG_TARGET, "vault unlocked with the systemd credential");
            return Ok(Some(how));
        }
        if let Some(file_pass) = default_passphrase_file() {
            if vault.unlock(&file_pass).is_ok() {
                return Ok(Some(UnlockedHow::Passphrase(file_pass)));
            }
        }
        if matches!(try_os_keychain(vault), Ok(KeystoreAttempt::Unlocked)) {
            tracing::debug!(target: LOG_TARGET, "vault unlocked via the OS keystore");
            return Ok(Some(UnlockedHow::OsKeychain));
        }
    }
    let mut stdin_prompt = prompt_passphrase;
    let prompt: Option<&mut dyn FnMut() -> Result<String>> = match policy {
        PromptPolicy::Always => Some(&mut stdin_prompt),
        PromptPolicy::IfTerminal if std::io::stdin().is_terminal() => Some(&mut stdin_prompt),
        PromptPolicy::IfTerminal | PromptPolicy::Never => None,
    };
    unlock_with_sources(vault, explicit, env, prompt)
}

/// Resolve the vault passphrase itself: explicit flag → `AH_VAULT_PASSPHRASE`
/// → stdin prompt. For the commands that genuinely need the passphrase (not just
/// an unlocked vault) — see the module docs. An empty passphrase is an error.
pub fn resolve_vault_passphrase(explicit: Option<String>) -> Result<String> {
    if let Some(pass) = non_empty(explicit).or_else(|| non_empty(env_passphrase())) {
        return Ok(pass);
    }
    prompt_passphrase()
}

/// [`resolve_vault_passphrase`] for callers holding an `Option<&str>`.
pub fn resolve_vault_passphrase_ref(explicit: Option<&str>) -> Result<String> {
    resolve_vault_passphrase(explicit.map(str::to_string))
}

/// The prompt of the VAULT UNLOCK ORDER's last step.
pub const VAULT_PASSPHRASE_PROMPT: &str = "Vault passphrase: ";

/// Ask for the vault passphrase on stdin through the shared secret prompt
/// (CRED-AREQ11, [`ah_secret_prompt`]): without echo on a terminal, with the
/// terminal restored on every exit path; one line from a piped stdin, with
/// only its line terminator removed. See [`passphrase_answer`] for the empty
/// answer.
pub fn prompt_passphrase() -> Result<String> {
    let answer = ah_secret_prompt::prompt_secret(VAULT_PASSPHRASE_PROMPT)
        .context("read the vault passphrase")?;
    passphrase_answer(answer)
}

/// The answer to the passphrase prompt as the vault passphrase. An empty
/// answer (an empty line, or end-of-input, e.g. a non-interactive stdin with
/// nothing piped in) is an error, so a missing passphrase is reported as such
/// instead of surfacing later as a confusing decryption failure.
pub fn passphrase_answer(answer: ah_secret_prompt::Secret) -> Result<String> {
    if answer.is_empty() {
        bail!("no vault passphrase provided");
    }
    Ok(answer.as_str().to_owned())
}

/// The passphrase the environment supplies: `AH_VAULT_PASSPHRASE`, else the
/// file `AH_VAULT_PASSPHRASE_FILE` names ([`ah_vault::passphrase_from_environment`],
/// shared with the REST server's credential stores).
fn env_passphrase() -> Option<String> {
    ah_vault::passphrase_from_environment()
}

/// Unlock `vault` with the passphrase in the systemd credential
/// [`VAULT_PASSPHRASE_CREDENTIAL`] of `credential`'s directory (decision Q75;
/// module docs, step 2). `Ok(None)` when there is no credentials directory or
/// it holds no such credential. A credential that is not protected as the
/// service manager protects one (a symlink, readable by group or others,
/// another user's), or empty, or that does not unlock the vault, is an error:
/// the unattended sync must not fall through to a prompt or another source.
/// The passphrase is read into memory only, zeroized after use, and never
/// written anywhere.
pub(crate) fn unlock_with_systemd_credential(
    vault: &mut Vault,
    credential: Option<ah_proxy_ca_custody::SystemdCredential>,
) -> Result<Option<UnlockedHow>> {
    let Some(passphrase) = systemd_credential_passphrase(credential)? else {
        return Ok(None);
    };
    vault.unlock(&passphrase).with_context(|| {
        format!("unlock the vault with the systemd credential {VAULT_PASSPHRASE_CREDENTIAL}")
    })?;
    Ok(Some(UnlockedHow::SystemdCredential(passphrase.to_string())))
}

/// The passphrase in the systemd credential [`VAULT_PASSPHRASE_CREDENTIAL`]
/// of `credential`'s directory (decision Q75), its one trailing line
/// terminator removed. `Ok(None)` when there is no credentials directory or
/// it holds no such credential. A credential that is not protected as the
/// service manager protects one (a symlink, readable by group or others,
/// another user's), or an empty one, is an error.
pub(crate) fn systemd_credential_passphrase(
    credential: Option<ah_proxy_ca_custody::SystemdCredential>,
) -> Result<Option<zeroize::Zeroizing<String>>> {
    let Some(credential) = credential else {
        return Ok(None);
    };
    let text = credential.read().map_err(|error| {
        anyhow!(
            "the systemd credential {VAULT_PASSPHRASE_CREDENTIAL} is refused: {error}; it must be \
             the file the service manager decrypts (`LoadCredentialEncrypted=`), owned by root or \
             this user and readable by nobody else"
        )
    })?;
    let Some(text) = text else {
        return Ok(None);
    };
    // `systemd-creds encrypt` of a file written with a trailing newline
    // keeps it; the passphrase is the line without it.
    let passphrase = zeroize::Zeroizing::new(
        text.strip_suffix("\r\n")
            .or_else(|| text.strip_suffix('\n'))
            .unwrap_or(&text)
            .to_string(),
    );
    if passphrase.is_empty() {
        bail!("the systemd credential {VAULT_PASSPHRASE_CREDENTIAL} is empty");
    }
    Ok(Some(passphrase))
}

/// The default passphrase file (`~/.local/share/agent-harbor/vault-passphrase`,
/// step 3 of the VAULT UNLOCK ORDER), its trailing line terminators removed;
/// `None` when `AH_HOME` is set (CRED-AREQ13: the file belongs to the store at
/// the default location), or the file is missing, unreadable or empty.
pub(crate) fn default_passphrase_file() -> Option<String> {
    if std::env::var_os("AH_HOME").is_some() {
        return None;
    }
    let home = std::env::var_os("HOME")?;
    let path = std::path::PathBuf::from(home).join(".local/share/agent-harbor/vault-passphrase");
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed = raw.trim_end_matches(['\n', '\r']).to_string();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.is_empty())
}

/// Outcome of the OS-keystore step.
enum KeystoreAttempt {
    /// Not enrolled, or the operator prefers the passphrase.
    NotApplicable,
    /// The vault is now unlocked.
    Unlocked,
    /// Enrolled, but the keystore could not unlock (the reason, no secrets).
    Failed(String),
}

/// Try the OS keystore if `os-keychain` is enrolled and not overridden by a
/// `password` preference.
fn try_os_keychain(vault: &mut Vault) -> Result<KeystoreAttempt> {
    let config = vault.read_unlock_config().context("read the vault unlock configuration")?;
    if config.preferred == UnlockMethod::Password
        || config.entry(UnlockMethod::OsKeychain).is_none()
    {
        return Ok(KeystoreAttempt::NotApplicable);
    }
    // Installs the native store once per process; keeps an existing store (the
    // mock in tests, or the native one from an earlier call) untouched.
    if let Err(e) = ah_vault::ensure_keystore_installed() {
        return Ok(KeystoreAttempt::Failed(e.to_string()));
    }
    match vault.unlock_with_method(UnlockMethod::OsKeychain, None) {
        Ok(()) => Ok(KeystoreAttempt::Unlocked),
        Err(e) => Ok(KeystoreAttempt::Failed(e.to_string())),
    }
}

/// The unlock flow with its inputs injected, so tests control the environment
/// and the prompt without touching process-global state or a terminal.
fn unlock_with_sources(
    vault: &mut Vault,
    explicit: Option<String>,
    env: Option<String>,
    prompt: Option<&mut dyn FnMut() -> Result<String>>,
) -> Result<Option<UnlockedHow>> {
    if let Some(pass) = non_empty(explicit).or_else(|| non_empty(env)) {
        vault.unlock(&pass).context("unlock vault with the passphrase")?;
        return Ok(Some(UnlockedHow::Passphrase(pass)));
    }

    let keystore_failure = match try_os_keychain(vault)? {
        KeystoreAttempt::Unlocked => {
            tracing::debug!(target: LOG_TARGET, "vault unlocked via the OS keystore");
            return Ok(Some(UnlockedHow::OsKeychain));
        }
        KeystoreAttempt::NotApplicable => None,
        KeystoreAttempt::Failed(reason) => {
            tracing::warn!(
                target: LOG_TARGET,
                error = %reason,
                "OS keystore unlock failed; falling back to the vault passphrase"
            );
            Some(reason)
        }
    };

    let Some(prompt) = prompt else {
        return Ok(None);
    };
    let pass = prompt().map_err(|e| match &keystore_failure {
        Some(reason) => e.context(format!("OS keystore unlock failed ({reason})")),
        None => e,
    })?;
    vault.unlock(&pass).context("unlock vault with the passphrase")?;
    Ok(Some(UnlockedHow::Passphrase(pass)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_credentials::test_utils::TestLog;
    use std::cell::Cell;

    const PASS: &str = "vault-unlock-test-passphrase";

    /// A fresh vault under a temp dir, created with [`PASS`] and then locked so
    /// each test starts from a locked, initialized vault.
    fn locked_vault(dir: &tempfile::TempDir) -> Vault {
        let mut vault = Vault::open(dir.path());
        vault.create(PASS).expect("create vault");
        vault.lock();
        assert!(!vault.is_unlocked());
        vault
    }

    /// Enroll `os-keychain` against the in-process mock keystore (no real
    /// Keychain / Credential Manager / Secret Service involved).
    fn enroll_mock_keychain(vault: &mut Vault) {
        ah_vault::unlock::install_mock_keystore();
        vault.unlock(PASS).expect("unlock to enroll");
        vault.enroll_os_keychain().expect("enroll os-keychain in the mock store");
        vault
            .set_preferred_unlock_method(UnlockMethod::OsKeychain)
            .expect("prefer os-keychain");
        vault.lock();
    }

    /// A prompt that fails the test if it is ever called.
    fn forbidden_prompt(called: &Cell<bool>) -> impl FnMut() -> Result<String> + '_ {
        move || {
            called.set(true);
            bail!("the passphrase prompt must not be reached")
        }
    }

    #[test]
    // The `keyring` default store is process-wide and installing the mock
    // replaces it with an empty one: runs alone (`crate::test_env`).
    #[serial_test::serial(env)]
    fn enrolled_os_keychain_unlocks_without_a_passphrase_or_prompt() {
        let log = TestLog::new(
            "vault_unlock_enrolled_os_keychain_unlocks_without_a_passphrase_or_prompt",
        );
        log.append("start");
        let dir = tempfile::tempdir().unwrap();
        let mut vault = locked_vault(&dir);
        enroll_mock_keychain(&mut vault);

        let called = Cell::new(false);
        let mut prompt = forbidden_prompt(&called);
        let how = unlock_with_sources(&mut vault, None, None, Some(&mut prompt))
            .expect("unlock")
            .expect("unlocked");

        assert_eq!(how, UnlockedHow::OsKeychain);
        assert!(how.passphrase().is_none());
        assert!(vault.is_unlocked());
        assert!(!called.get(), "no prompt when the keystore unlocks");
    }

    #[test]
    // The `keyring` default store is process-wide and installing the mock
    // replaces it with an empty one: runs alone (`crate::test_env`).
    #[serial_test::serial(env)]
    fn enrolled_os_keychain_unlocks_even_when_prompting_is_not_allowed() {
        let log = TestLog::new(
            "vault_unlock_enrolled_os_keychain_unlocks_even_when_prompting_is_not_allowed",
        );
        log.append("start");
        let dir = tempfile::tempdir().unwrap();
        let mut vault = locked_vault(&dir);
        enroll_mock_keychain(&mut vault);

        let how = unlock_with_sources(&mut vault, None, None, None).expect("unlock");
        assert_eq!(how, Some(UnlockedHow::OsKeychain));
        assert!(vault.is_unlocked());
    }

    #[test]
    // The `keyring` default store is process-wide and installing the mock
    // replaces it with an empty one: runs alone (`crate::test_env`).
    #[serial_test::serial(env)]
    fn preferred_password_does_not_use_the_keystore() {
        let log = TestLog::new("vault_unlock_preferred_password_does_not_use_the_keystore");
        log.append("start");
        let dir = tempfile::tempdir().unwrap();
        let mut vault = locked_vault(&dir);
        enroll_mock_keychain(&mut vault);
        vault
            .set_preferred_unlock_method(UnlockMethod::Password)
            .expect("prefer password");

        // Without a prompt the vault must stay locked: the keystore entry is
        // still enrolled and readable, but the operator chose the passphrase.
        let how = unlock_with_sources(&mut vault, None, None, None).expect("no error");
        assert_eq!(how, None);
        assert!(!vault.is_unlocked());

        // With a prompt, the passphrase path is what unlocks.
        let prompted = Cell::new(false);
        let mut prompt = || {
            prompted.set(true);
            Ok(PASS.to_string())
        };
        let how = unlock_with_sources(&mut vault, None, None, Some(&mut prompt))
            .expect("unlock")
            .expect("unlocked");
        assert!(prompted.get(), "preferred=password prompts");
        assert_eq!(how.passphrase(), Some(PASS));
    }

    #[test]
    // The `keyring` default store is process-wide and installing the mock
    // replaces it with an empty one: runs alone (`crate::test_env`).
    #[serial_test::serial(env)]
    fn explicit_passphrase_wins_over_the_keystore() {
        let log = TestLog::new("vault_unlock_explicit_passphrase_wins_over_the_keystore");
        log.append("start");
        let dir = tempfile::tempdir().unwrap();
        let mut vault = locked_vault(&dir);
        enroll_mock_keychain(&mut vault);

        let called = Cell::new(false);
        let mut prompt = forbidden_prompt(&called);
        let how = unlock_with_sources(
            &mut vault,
            Some(PASS.to_string()),
            Some("ignored-env-passphrase".to_string()),
            Some(&mut prompt),
        )
        .expect("unlock")
        .expect("unlocked");
        assert_eq!(how, UnlockedHow::Passphrase(PASS.to_string()));
        assert!(!called.get());

        // A wrong explicit passphrase is an error, not a silent keystore unlock.
        vault.lock();
        let err = unlock_with_sources(&mut vault, Some("wrong".to_string()), None, None)
            .expect_err("wrong explicit passphrase must fail");
        assert!(format!("{err:#}").contains("unlock vault with the passphrase"));
        assert!(!vault.is_unlocked());
    }

    #[test]
    // The `keyring` default store is process-wide and installing the mock
    // replaces it with an empty one: runs alone (`crate::test_env`).
    #[serial_test::serial(env)]
    fn env_passphrase_wins_over_the_keystore() {
        let log = TestLog::new("vault_unlock_env_passphrase_wins_over_the_keystore");
        log.append("start");
        let dir = tempfile::tempdir().unwrap();
        let mut vault = locked_vault(&dir);
        enroll_mock_keychain(&mut vault);

        let how = unlock_with_sources(&mut vault, None, Some(PASS.to_string()), None)
            .expect("unlock")
            .expect("unlocked");
        assert_eq!(how, UnlockedHow::Passphrase(PASS.to_string()));
    }

    /// `AH_VAULT_PASSPHRASE_FILE` is how a headless daemon gets its passphrase
    /// without putting it in its unit's environment block
    /// (Self-Hosted-Fleet.md §3.2.1): the file's line terminator is trimmed,
    /// `AH_VAULT_PASSPHRASE` wins over it, and an unreadable or empty file is no
    /// passphrase at all.
    #[test]
    #[serial_test::serial(env)]
    fn the_passphrase_file_supplies_the_env_passphrase() {
        let log = TestLog::new("vault_unlock_the_passphrase_file_supplies_the_env_passphrase");
        log.append("start");
        let _env = crate::test_env::EnvSnapshot::take();
        let dir = tempfile::tempdir().unwrap();
        let secrets = tempfile::tempdir().unwrap();
        let file = secrets.path().join("vault-passphrase");
        std::fs::write(&file, format!("{PASS}\r\n")).unwrap();
        std::env::remove_var(VAULT_PASSPHRASE_ENV);
        std::env::set_var("AH_VAULT_PASSPHRASE_FILE", &file);
        assert_eq!(env_passphrase().as_deref(), Some(PASS));

        let mut vault = locked_vault(&dir);
        let how = try_unlock_vault(&mut vault, None, PromptPolicy::Never)
            .expect("unlock")
            .expect("the file's passphrase unlocks");
        assert_eq!(how, UnlockedHow::Passphrase(PASS.to_string()));

        std::env::set_var(VAULT_PASSPHRASE_ENV, "from-the-variable");
        assert_eq!(env_passphrase().as_deref(), Some("from-the-variable"));

        std::env::remove_var(VAULT_PASSPHRASE_ENV);
        std::fs::write(&file, "\n").unwrap();
        assert_eq!(env_passphrase(), None, "an empty file is no passphrase");
        std::env::set_var("AH_VAULT_PASSPHRASE_FILE", secrets.path().join("missing"));
        assert_eq!(env_passphrase(), None, "a missing file is no passphrase");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn not_enrolled_without_env_or_tty_reports_the_missing_passphrase() {
        let log = TestLog::new(
            "vault_unlock_not_enrolled_without_env_or_tty_reports_the_missing_passphrase",
        );
        log.append("start");
        let dir = tempfile::tempdir().unwrap();
        let mut vault = locked_vault(&dir);

        // The production prompt's reading of a non-interactive, empty stdin.
        let mut prompt = || {
            passphrase_answer(ah_secret_prompt::read_line_from(
                &mut std::io::Cursor::new(Vec::new()),
            )?)
        };
        let err = unlock_with_sources(&mut vault, None, None, Some(&mut prompt))
            .expect_err("no passphrase source must fail");
        assert_eq!(format!("{err:#}"), "no vault passphrase provided");
        assert!(!vault.is_unlocked());
    }

    #[test]
    // The `keyring` default store is process-wide and installing the mock
    // replaces it with an empty one: runs alone (`crate::test_env`).
    #[serial_test::serial(env)]
    fn keystore_failure_falls_back_to_the_prompt_and_names_both_causes() {
        let log = TestLog::new(
            "vault_unlock_keystore_failure_falls_back_to_the_prompt_and_names_both_causes",
        );
        log.append("start");
        let dir = tempfile::tempdir().unwrap();
        let mut vault = locked_vault(&dir);
        enroll_mock_keychain(&mut vault);
        // Lose the keystore entry: a fresh mock store holds no RUK.
        ah_vault::unlock::install_mock_keystore();

        let mut empty_stdin = || {
            passphrase_answer(ah_secret_prompt::read_line_from(
                &mut std::io::Cursor::new(Vec::new()),
            )?)
        };
        let err = unlock_with_sources(&mut vault, None, None, Some(&mut empty_stdin))
            .expect_err("no keystore entry and no passphrase");
        let msg = format!("{err:#}");
        assert!(msg.contains("OS keystore unlock failed"), "{msg}");
        assert!(msg.contains("no vault passphrase provided"), "{msg}");

        // With a passphrase available, the fallback unlocks.
        let mut prompt = || Ok(PASS.to_string());
        let how = unlock_with_sources(&mut vault, None, None, Some(&mut prompt))
            .expect("unlock")
            .expect("unlocked");
        assert_eq!(how.method(), UnlockMethod::Password);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn prompt_passphrase_strips_the_line_terminator() {
        let log = TestLog::new("vault_unlock_prompt_passphrase_strips_the_line_terminator");
        log.append("start");
        // A piped answer loses its line terminator and nothing else.
        let read = |bytes: &[u8]| {
            passphrase_answer(
                ah_secret_prompt::read_line_from(&mut std::io::Cursor::new(bytes.to_vec()))
                    .expect("read"),
            )
        };
        assert_eq!(read(b"secret\r\n").expect("answer"), "secret");
        assert_eq!(
            read(b" spaced secret \n").expect("answer"),
            " spaced secret "
        );
        let err = read(b"\n").expect_err("an empty line is no passphrase");
        assert_eq!(format!("{err:#}"), "no vault passphrase provided");
    }
}

/// Decision Q75: the custodian's unattended unlock from the systemd
/// credential `agent-harbor.vault-passphrase`, against a stand-in for the
/// unit's credentials directory (a `0700` directory holding the credential at
/// `0400`, as the service manager lays it out for a service running as this
/// user). No unit is started and no real credential is read.
#[cfg(all(test, unix))]
mod systemd_credential_tests {
    use super::*;
    use ah_credentials::test_utils::TestLog;
    use std::os::unix::fs::PermissionsExt as _;

    const PASS: &str = "vault-unlock-systemd-credential-test-passphrase";

    fn locked_vault(dir: &tempfile::TempDir) -> Vault {
        let mut vault = Vault::open(dir.path().join("store"));
        vault.create(PASS).expect("create vault");
        vault.lock();
        vault
    }

    /// The credentials directory with `content` as the passphrase credential
    /// at `mode`.
    fn credentials(
        dir: &tempfile::TempDir,
        content: &str,
        mode: u32,
    ) -> ah_proxy_ca_custody::SystemdCredential {
        let credentials = dir.path().join("credentials");
        std::fs::create_dir_all(&credentials).expect("mkdir");
        std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o700))
            .expect("chmod dir");
        let credential = ah_proxy_ca_custody::SystemdCredential::named(
            &credentials,
            VAULT_PASSPHRASE_CREDENTIAL,
        );
        let _ = std::fs::set_permissions(credential.path(), std::fs::Permissions::from_mode(0o600));
        std::fs::write(credential.path(), content).expect("write");
        std::fs::set_permissions(credential.path(), std::fs::Permissions::from_mode(mode))
            .expect("chmod");
        credential
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_protected_credential_unlocks_the_vault_and_is_reported_as_its_source() {
        let log = TestLog::new("vault_unlock_systemd_credential_unlocks");
        let dir = tempfile::tempdir().expect("tempdir");
        let mut vault = locked_vault(&dir);
        let credential = credentials(&dir, &format!("{PASS}\n"), 0o400);
        let how = unlock_with_systemd_credential(&mut vault, Some(credential))
            .expect("unlock")
            .expect("unlocked");
        log.append(format!("source: {}", how.source()));
        assert!(vault.is_unlocked());
        assert_eq!(how.source(), "systemd-credential");
        assert_eq!(
            how.passphrase(),
            Some(PASS),
            "the trailing newline is not part of it"
        );
        assert_eq!(how.method(), UnlockMethod::Password);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn no_directory_or_no_credential_is_not_an_unlock() {
        let _log = TestLog::new("vault_unlock_systemd_credential_absent");
        let dir = tempfile::tempdir().expect("tempdir");
        let mut vault = locked_vault(&dir);
        assert!(unlock_with_systemd_credential(&mut vault, None).expect("none").is_none());
        let credential = credentials(&dir, PASS, 0o400);
        std::fs::remove_file(credential.path()).expect("remove");
        assert!(
            unlock_with_systemd_credential(&mut vault, Some(credential))
                .expect("absent")
                .is_none()
        );
        assert!(!vault.is_unlocked());
    }

    /// A credential other users or the group can read, a symlink to one, an
    /// empty one and a wrong one are refused: the unlock fails, the vault
    /// stays locked, and nothing falls through to another source. The error
    /// never quotes the passphrase.
    #[test]
    #[serial_test::parallel(env)]
    fn an_unsafe_empty_or_wrong_credential_is_refused() {
        let log = TestLog::new("vault_unlock_systemd_credential_refused");
        for (what, content, mode) in [
            ("readable by others", PASS, 0o404),
            ("readable by the group", PASS, 0o440),
            ("writable by the group", PASS, 0o620),
            ("empty", "\n", 0o400),
            ("wrong", "not-the-passphrase", 0o400),
        ] {
            let dir = tempfile::tempdir().expect("tempdir");
            let mut vault = locked_vault(&dir);
            let credential = credentials(&dir, content, mode);
            let error = unlock_with_systemd_credential(&mut vault, Some(credential))
                .expect_err(what)
                .to_string();
            log.append(format!("{what}: {error}"));
            assert!(!vault.is_unlocked(), "{what}");
            assert!(
                !error.contains(PASS),
                "{what}: the error quotes the passphrase"
            );
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let mut vault = locked_vault(&dir);
        let credential = credentials(&dir, PASS, 0o400);
        let elsewhere = dir.path().join("elsewhere");
        std::fs::rename(credential.path(), &elsewhere).expect("move");
        std::os::unix::fs::symlink(&elsewhere, credential.path()).expect("symlink");
        assert!(unlock_with_systemd_credential(&mut vault, Some(credential)).is_err());
        assert!(!vault.is_unlocked(), "a symlink is refused");
    }
}
