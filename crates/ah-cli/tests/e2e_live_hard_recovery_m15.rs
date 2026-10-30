// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Tests print diagnostic lines via eprintln!.
#![allow(clippy::disallowed_methods)]
#![cfg(unix)]

//! Credential-Automation M15 **Tier 2b** — hard-credential unattended recovery
//! (`specs/Credential-Automation.md` § "Testing Strategy", "Tier 2b").
//!
//! Exact milestone test names (`Credential-Automation.milestones.org` §M15):
//!
//! * [`e2e_live_unattended_relogin_all_providers`] — the LIVE gate. Behind
//!   `AH_LIVE_CRED_TESTS=1` plus every hard reference of an account decrypted on
//!   the locked-down `cred-live` runner (`hard_live_gate_from_env`), it recovers
//!   each dedicated provider account through the PRODUCTION recovery path and
//!   self-skips (via `skip_void!`, recorded by the skip tracker) without them.
//! * [`e2e_hermetic_hard_recovery_solves_totp_unattended_and_refreshes_cached_credentials`]
//!   and its siblings — the HERMETIC counterpart. They run the very same
//!   [`Recovery`] pipeline against the `ah-cred-test-server` vendor fixtures
//!   with INVENTED accounts and secrets and never self-skip.
//!
//! This file replaces the earlier scaffold in
//! `crates/browser-credentials-migration/tests/e2e_live_fullstack_m15.rs`, which
//! could not name the `ah` binary (a test of another package cannot) and
//! therefore hard-failed for every provider but Claude. The scaffold's
//! session-migration test (Tier 2a) stays there.
//!
//! # The production recovery path, per provider ([`route_for`])
//!
//! * `codex`, `grok`, `cursor`, `copilot` — `ah credentials login --provider …`
//!   (M2: the provider login adapters in a real Chromium). The account password
//!   (hard ref `<id>-password`) reaches the child through its environment only,
//!   never argv; the TOTP seed (hard ref `<id>-totp-seed`) is enrolled into the
//!   run's own vault, from which the command's authenticator hook answers the
//!   second-factor page (M3). Without an enrolled seed the hook refuses and the
//!   command exits 4: the harness reports a hard failure.
//! * `claude` — passwordless (M23 + M20): `ah credentials email-forwarding login`
//!   signs the profile in through the account's login mailbox (hard ref
//!   `claude-email-channel`, the mailbox server's API credential), then
//!   `ah credentials mint --browser-profile …` mints the setup token through
//!   the consent page.
//! * `gemini` — Google is escalation-first: Agent Harbor types no Google
//!   credential, so recovery needs the operator. It is classified
//!   [`Attempt::OperatorRequired`], reported loudly and NEVER counted as a
//!   recovery; the production command is not even launched unattended.
//! * Any other id has no route: it HARD-FAILS (never a silent pass).
//!
//! # Outcome semantics
//!
//! The three-valued `Ok` / `Quarantined` / `HardFailure` of
//! `ah_cred_test_server::quarantine` is kept. [`Tally::verdict`] fails on any
//! hard failure and when nothing recovered, so quarantined and operator-required
//! accounts are never a pass; the live run additionally requires one recovery in
//! which the provider really asked a hard-factor question.
//!
//! # Hard secrets and the gate
//!
//! Hard references are read only through [`HardSecretSource`], whose live
//! implementation ([`HardSecrets`]) can be built solely from a running Tier-2b
//! decision and refuses any name that is not a hard reference. The Tier-2a soft
//! gate has no path to either.
//!
//! # Refreshing the cached soft credentials
//!
//! Before each adapter recovery the run's vault is seeded with an invented STALE
//! cached credential in the very slot the login re-seals (back-dated). Success
//! requires that re-reading the sealed object shows a different payload and a
//! newer modification time, and no trace of the stale marker. A recovery that
//! "succeeds" without replacing the cache fails.
//!
//! # Mocks and substitutions (justification)
//!
//! * The hermetic **providers** are the `ah-cred-test-server` vendor fixtures:
//!   strict relying parties (PKCE, single-use codes, anti-forgery tokens, real
//!   RFC 6238 TOTP verification). A live provider needs a real subscription and
//!   must never be contacted from CI. Everything between the provider and the
//!   credential — the `ah` binary, a REAL headless Chromium over DevTools, the
//!   adapters, the vault, the authenticator hook — is production code.
//! * The M17 variant enrolls the seed through the real `ah credentials enroll`
//!   against the mock relying party's authenticator-app setup page, with an
//!   in-process `ah-rest-server` for the login request (as
//!   `credential_enrollment_m17.rs` does); the developer's sign-in is the same
//!   scripted sign-in over CDP, because the login surface is not what is tested.
//! * The Claude route is NOT exercised hermetically: its two halves (the M23
//!   email-login driver and the M20 consent mint) have their own hermetic suites
//!   (`claude_email_login_m23.rs`, `credentials_mint_cdp.rs`,
//!   `credential_enrollment_m17.rs`), and chaining them needs a headed window.
//!   Here only the command plan is unit-tested.
//! * `--no-sandbox` and friends (`AH_MINT_BROWSER_ARGS`): the Nix/CI sandbox
//!   cannot run Chromium's own sandbox.
//!
//! All hermetic fixtures are invented. No test prints a secret; each test's log
//! records commands (argv only) and outcomes, and is scanned for the hard
//! secrets at the end.
//!
//! # Platform
//!
//! The browser-driven tests are Linux-only, like the other real-browser tests:
//! the Nix dev shell provisions a launchable Chromium there and deliberately not
//! on macOS.

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

#[path = "../../ah-rest-server/tests/inbound_email_support/mod.rs"]
mod inbound_email_support;
#[path = "../../ah-rest-server/tests/login_mailboxes_support/mod.rs"]
mod login_mailboxes_support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime};

use ah_cred_test_server::live_secret::{
    DirPresence, LiveGateDecision, LiveTier, SecretPresence, hard_live_gate_from_env,
};
use ah_cred_test_server::quarantine::{
    FlakeClassifier, ProviderError, QuarantineLedger, RetryOutcome, RetryPolicy,
    run_with_retry_and_quarantine,
};
use ah_cred_test_server::registry::{SecretTier, TestAccountsRegistry, classify_secret_ref};
use ah_credentials::provider_login::read_provider_credential;
use ah_credentials::storage::{
    load_registry, save_registry, scoped_credential_file_path, write_scoped_credential,
};
use ah_credentials::two_factor::VaultTwoFactorStore;
use ah_credentials::types::AccountRegistry;
use ah_credentials::{
    Account, AgentSoftware, CredentialKind, CredentialsConfig, ExecutorId, encrypt_credential_data,
};
use ci_skip_tracker::skip_void;
use serde_json::{Value, json};
use tempfile::TempDir;
use zeroize::Zeroizing;

const EXECUTOR: &str = "tier2b-executor";
/// Upper bound for one hermetic `ah` invocation.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // only `hermetic` uses it
const HERMETIC_CLI_TIMEOUT: Duration = Duration::from_secs(180);
/// Upper bound for one live `ah` invocation (a real provider is slower).
const LIVE_CLI_TIMEOUT: Duration = Duration::from_secs(900);
/// The vault passphrase of the hermetic runs (invented).
const HERMETIC_PASSPHRASE: &str = "tier2b-hermetic-vault-passphrase";
/// RFC 6238 Appendix B seed (Base32): the invented hermetic TOTP seed.
const HERMETIC_SEED: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
/// A syntactically valid seed that is not the vendor's.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // only `hermetic` uses it
const WRONG_SEED: &str = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";
/// Browser flags the sandboxed build needs for Chromium.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // only `hermetic` uses it
const BROWSER_ARGS: &str = "--no-sandbox --disable-gpu --disable-dev-shm-usage --no-zygote";
/// Shortest secret the output scanner looks for: shorter values would match
/// ordinary words and make the leak check meaningless.
const MIN_SCANNED_SECRET_LEN: usize = 8;

/// A per-test log (test-writing guidelines): commands (argv only) and outcomes,
/// never a secret. Its path is printed when the test panics.
struct TestLog {
    path: PathBuf,
    file: std::sync::Mutex<std::fs::File>,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("ah-cli-tier2b-{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self {
            path,
            file: std::sync::Mutex::new(file),
        }
    }

    fn record(&self, message: impl AsRef<str>) {
        use std::io::Write as _;
        let mut file = self.file.lock().expect("log lock");
        writeln!(file, "{}", message.as_ref()).expect("write the test log");
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))] // only `hermetic` uses it
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

// ===========================================================================
// Routes: which production recovery path serves which provider
// ===========================================================================

/// The production recovery path of one roster provider.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Route {
    /// `email-forwarding login` + `mint --browser-profile` (M23 + M20).
    ClaudeEmailMint,
    /// `ah credentials login --provider <name>` (M2 adapters).
    Adapter(&'static str),
    /// Agent Harbor must not drive this unattended; the string says why.
    OperatorRequired(&'static str),
}

/// The route of roster account `id`; `None` for a provider nothing is wired for
/// (which the harness reports as a HARD failure, never a pass).
fn route_for(id: &str) -> Option<Route> {
    Some(match id {
        "claude" => Route::ClaudeEmailMint,
        "codex" => Route::Adapter("codex"),
        "grok" => Route::Adapter("grok"),
        "copilot" => Route::Adapter("copilot"),
        "cursor" => Route::Adapter("cursor"),
        "gemini" => Route::OperatorRequired(
            "Google sign-in is escalation-first: Agent Harbor types no Google credential, so \
             the operator must sign in themselves",
        ),
        _ => return None,
    })
}

/// Where an adapter login re-seals its cached soft credential.
struct SoftSlot {
    agent: AgentSoftware,
    kind: CredentialKind,
}

/// The cached-credential slot the default adapter flow of `id` writes (the
/// shape `credentials_login_m2.rs` pins for the same commands).
fn soft_slot(id: &str) -> Option<SoftSlot> {
    Some(match id {
        "codex" => SoftSlot {
            agent: AgentSoftware::Codex,
            kind: CredentialKind::RotatingToken,
        },
        "grok" => SoftSlot {
            agent: AgentSoftware::Grok,
            kind: CredentialKind::RotatingToken,
        },
        "copilot" => SoftSlot {
            agent: AgentSoftware::Copilot,
            kind: CredentialKind::LongLivedIssuedToken,
        },
        "cursor" => SoftSlot {
            agent: AgentSoftware::CursorCli,
            kind: CredentialKind::LongLivedIssuedToken,
        },
        _ => return None,
    })
}

// ===========================================================================
// Hard secrets: reachable only through the Tier-2b gate
// ===========================================================================

/// Where hard secrets come from. The default [`read`](HardSecretSource::read)
/// refuses every name that is not a hard reference, so no implementation can be
/// used to fetch a soft credential or an arbitrary file.
trait HardSecretSource {
    /// The raw lookup; implementations never see a non-hard name.
    fn read_raw(&self, secret_ref: &str) -> Option<Zeroizing<String>>;

    /// The decrypted hard secret `secret_ref` (trimmed), if it names a hard
    /// reference and is present.
    fn read(&self, secret_ref: &str) -> Option<Zeroizing<String>> {
        if secret_ref.contains('/') || secret_ref.contains("..") {
            return None;
        }
        if classify_secret_ref(secret_ref) != Some(SecretTier::Hard) {
            return None;
        }
        self.read_raw(secret_ref)
    }
}

/// The live source: the `cred-live` directory of a RUNNING Tier-2b decision.
/// There is no constructor from the soft gate, a skipped decision or a path.
struct HardSecrets {
    dir: PathBuf,
}

impl HardSecrets {
    /// `Some` only for a decision of the hard tier that says to run.
    fn from_hard_gate(decision: &LiveGateDecision) -> Option<Self> {
        if decision.tier != LiveTier::Hard || !decision.run {
            return None;
        }
        Some(Self {
            dir: decision.cred_live_dir.clone()?,
        })
    }
}

impl HardSecretSource for HardSecrets {
    fn read_raw(&self, secret_ref: &str) -> Option<Zeroizing<String>> {
        if !DirPresence(Some(&self.dir)).is_present(secret_ref) {
            return None;
        }
        let text = std::fs::read_to_string(self.dir.join(secret_ref)).ok()?;
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| Zeroizing::new(trimmed.to_string()))
    }
}

/// An in-memory source of INVENTED hard secrets for the hermetic runs. It goes
/// through the same name check as the live one.
struct InventedHardSecrets(BTreeMap<String, String>);

impl HardSecretSource for InventedHardSecrets {
    fn read_raw(&self, secret_ref: &str) -> Option<Zeroizing<String>> {
        self.0.get(secret_ref).map(|v| Zeroizing::new(v.clone()))
    }
}

/// The hard references the roster lists for `id`.
fn roster_hard_refs(id: &str) -> Vec<String> {
    TestAccountsRegistry::embedded()
        .accounts
        .into_iter()
        .find(|a| a.id == id)
        .map(|a| a.hard_secret_refs)
        .unwrap_or_default()
}

// ===========================================================================
// An isolated `ah` home
// ===========================================================================

/// An isolated `ah` home: nothing real is read or written.
struct Home {
    _dir: TempDir,
    root: PathBuf,
    passphrase: String,
    browser_args: Option<String>,
}

impl Home {
    fn new(passphrase: &str, browser_args: Option<&str>) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        for sub in ["home", "ah-home", "state", "login-surfaces", "profiles"] {
            std::fs::create_dir_all(root.join(sub)).expect("create home dirs");
        }
        Self {
            _dir: dir,
            root,
            passphrase: passphrase.to_string(),
            browser_args: browser_args.map(str::to_string),
        }
    }

    /// A fresh home for a live run: a random vault passphrase, and the browser
    /// flags the runner's environment already carries (if any).
    fn live() -> Self {
        Self::new(
            &format!("tier2b-live-{}", uuid::Uuid::new_v4()),
            std::env::var("AH_MINT_BROWSER_ARGS").ok().as_deref(),
        )
    }

    fn config(&self) -> CredentialsConfig {
        CredentialsConfig {
            storage_path: Some(self.root.join("ah-home").join("credentials")),
            ..CredentialsConfig::default()
        }
    }

    fn sidecars(&self) -> PathBuf {
        self.root.join("login-surfaces")
    }

    fn profiles_dir(&self) -> PathBuf {
        self.root.join("profiles")
    }

    /// The managed Agent Browser Profile `name`, with its Chromium data dir.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))] // only `hermetic` uses it
    fn profile(&self, name: &str) -> PathBuf {
        let profile = self.profiles_dir().join(name);
        std::fs::create_dir_all(profile.join("browsers").join("chromium"))
            .expect("create the profile");
        profile
    }

    /// The `ah` binary on decoy HOME/AH_HOME/profiles. stdin is null: a
    /// recovery that still waited for a person would read EOF and stop.
    fn ah(&self) -> std::process::Command {
        let mut cmd = std::process::Command::new(assert_cmd::cargo::cargo_bin!("ah"));
        cmd.env("HOME", self.root.join("home"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env("AH_HOME", self.root.join("ah-home"))
            .env("AH_LOGIN_SURFACE_REGISTRY_DIR", self.sidecars())
            .env("AGENT_BROWSER_PROFILES_DIR", self.profiles_dir())
            .env("AH_VAULT_PASSPHRASE", &self.passphrase)
            .env_remove("AH_LOGIN_PASSWORD")
            .env_remove("AH_PERSONAL_BROWSER_HOME")
            .env_remove("AH_API_KEY")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .env_remove("AH_MINT_CONSENT_URL")
            .env_remove("AH_MINT_PROBE_BASE_URL")
            .stdin(Stdio::null());
        match &self.browser_args {
            Some(args) => cmd.env("AH_MINT_BROWSER_ARGS", args),
            None => cmd.env_remove("AH_MINT_BROWSER_ARGS"),
        };
        cmd
    }
}

/// What a finished `ah` invocation left behind.
struct CliRun {
    code: i32,
    stdout: String,
    stderr: String,
}

impl CliRun {
    fn all(&self) -> String {
        format!("{}\n{}", self.stdout, self.stderr)
    }

    fn json(&self) -> Option<Value> {
        serde_json::from_str(&self.stdout).ok()
    }
}

/// Run `cmd` to completion off the async workers, killing it on `timeout`.
/// A timeout is classified as a flake by the caller (it is the one failure that
/// says nothing about the product).
async fn run_cli(cmd: std::process::Command, timeout: Duration) -> Result<CliRun, String> {
    let mut cmd = tokio::process::Command::from(cmd);
    cmd.kill_on_drop(true).stdout(Stdio::piped()).stderr(Stdio::piped());
    let child = cmd.spawn().map_err(|e| format!("spawn ah: {e}"))?;
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(output)) => Ok(CliRun {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }),
        Ok(Err(e)) => Err(format!("wait for ah: {e}")),
        Err(_) => Err(format!("ah timed out after {}s", timeout.as_secs())),
    }
}

/// Index of the first of `secrets` that occurs in `haystack` (never the value:
/// the caller reports the index only). Values shorter than
/// [`MIN_SCANNED_SECRET_LEN`] are not scanned for.
fn find_leak(haystack: &str, secrets: &[String]) -> Option<usize> {
    secrets
        .iter()
        .position(|s| s.len() >= MIN_SCANNED_SECRET_LEN && haystack.contains(s.as_str()))
}

/// The secret string values of a decrypted payload (tokens, keys, cookie
/// values): what must never reach the terminal.
fn secret_values(payload: &Value) -> Vec<String> {
    fn walk(value: &Value, key: &str, out: &mut Vec<String>) {
        match value {
            Value::Object(map) => map.iter().for_each(|(k, v)| walk(v, k, out)),
            Value::Array(items) => items.iter().for_each(|v| walk(v, key, out)),
            Value::String(s) if s.len() >= MIN_SCANNED_SECRET_LEN => {
                if matches!(
                    key,
                    "access_token"
                        | "refresh_token"
                        | "id_token"
                        | "key"
                        | "accessToken"
                        | "refreshToken"
                        | "COPILOT_GITHUB_TOKEN"
                        | "CURSOR_API_KEY"
                        | "CLAUDE_CODE_OAUTH_TOKEN"
                        | "value"
                ) {
                    out.push(s.clone());
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(payload, "", &mut out);
    out
}

// ===========================================================================
// The pipeline
// ===========================================================================

/// How the run's vault comes to hold the account's TOTP seed.
enum FactorSource {
    /// Enroll this seed (read through the hard gate) into the run's vault, as
    /// the operator's own `ah credentials enroll` does once.
    Seed(Zeroizing<String>),
    /// The vault already holds the factor (the M17 variant enrolled it).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))] // only `hermetic` uses it
    AlreadyEnrolled,
    /// No factor at all: the command must fail closed on a challenge.
    Absent,
}

/// The live-only inputs of the Claude route.
struct ClaudeLive {
    server_url: String,
    /// The login-mailbox server's API credential (hard ref
    /// `claude-email-channel`).
    api_key: Zeroizing<String>,
    consent_url: String,
    probe_url: Option<String>,
    sign_in_url: Option<String>,
}

/// One account's recovery through the production path.
struct Recovery {
    id: String,
    route: Route,
    /// The account name the recovered credential is stored under.
    account: String,
    /// The provider origin the adapter's page contract applies to.
    vendor_base: String,
    /// The account's sign-in identifier.
    email: String,
    password: Zeroizing<String>,
    factor: FactorSource,
    /// Extra `ah credentials login` arguments (OAuth client id, redirect).
    extra_args: Vec<String>,
    headless: bool,
    browser_bin: Option<String>,
    claude: Option<ClaudeLive>,
    timeout: Duration,
}

/// What a recovery proved.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Proof {
    /// Hard-factor questions the provider asked and the vault/channel answered.
    challenges_answered: u64,
    /// The sealed objects that were refreshed (agent/kind).
    refreshed: Vec<String>,
}

/// A recovery that did not fail.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Attempt {
    Recovered(Proof),
    /// A human has to act; nothing was recovered.
    OperatorRequired(String),
}

/// The stale cached credential a run starts from.
struct Seeded {
    payload: Value,
    marker: String,
    modified: SystemTime,
}

impl Recovery {
    /// The hard secrets whose appearance in any output is a defect.
    fn secret_strings(&self, home: &Home) -> Vec<String> {
        let mut secrets = vec![self.password.to_string(), home.passphrase.clone()];
        if let FactorSource::Seed(seed) = &self.factor {
            secrets.push(seed.to_string());
        }
        if let Some(claude) = &self.claude {
            secrets.push(claude.api_key.to_string());
        }
        secrets
    }

    fn executor() -> ExecutorId {
        ExecutorId::new(EXECUTOR).expect("executor id")
    }

    /// The cached soft credential currently sealed for this account.
    async fn cached_payload(&self, home: &Home) -> Option<Value> {
        let slot = soft_slot(&self.id)?;
        read_provider_credential(
            &home.config(),
            &self.account,
            &slot.agent,
            slot.kind,
            Some(&Self::executor()),
            &home.passphrase,
        )
        .await
        .ok()
    }

    /// Drive the recovery once in `home`.
    async fn run(&self, home: &Home, log: &TestLog) -> Result<Attempt, ProviderError> {
        match &self.route {
            Route::OperatorRequired(why) => {
                log.record(format!("{}: operator required: {why}", self.id));
                Ok(Attempt::OperatorRequired((*why).to_string()))
            }
            Route::Adapter(provider) => self.run_adapter(home, provider, log).await,
            Route::ClaudeEmailMint => self.run_claude(home, log).await,
        }
    }

    /// Seed an invented stale credential in the slot the login re-seals, with a
    /// modification time an hour in the past so "newer" is unambiguous.
    async fn seed_stale(&self, home: &Home, slot: &SoftSlot) -> Result<Seeded, ProviderError> {
        let marker = format!("stale-{}", uuid::Uuid::new_v4());
        let payload = json!({ "stale_marker": marker, "access_token": marker });
        let config = home.config();
        let executor = Self::executor();
        let ciphertext = encrypt_credential_data(&payload, &home.passphrase, None)
            .map_err(|e| ProviderError::Hard(format!("seal the stale cached credential: {e}")))?;
        let path = write_scoped_credential(
            &config,
            &self.account,
            &slot.agent,
            slot.kind,
            Some(&executor),
            true,
            &ciphertext,
        )
        .await
        .map_err(|e| ProviderError::Hard(format!("store the stale cached credential: {e}")))?;
        let past = SystemTime::now() - Duration::from_secs(3600);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .and_then(|f| f.set_modified(past))
            .map_err(|e| ProviderError::Hard(format!("back-date the stale credential: {e}")))?;
        Ok(Seeded {
            payload,
            marker,
            modified: past,
        })
    }

    async fn run_adapter(
        &self,
        home: &Home,
        provider: &str,
        log: &TestLog,
    ) -> Result<Attempt, ProviderError> {
        let classifier = FlakeClassifier::new();
        let config = home.config();
        let executor = Self::executor();
        let slot = soft_slot(&self.id).ok_or_else(|| {
            ProviderError::Hard(format!(
                "no cached-credential slot is defined for {}",
                self.id
            ))
        })?;

        // The cache the recovery must refresh.
        let seeded = self.seed_stale(home, &slot).await?;

        // The hard factor: only ever through the vault, never argv.
        if let FactorSource::Seed(seed) = &self.factor {
            VaultTwoFactorStore::new(config.clone(), &home.passphrase)
                .enroll_totp(&self.account, "totp", seed)
                .await
                .map_err(|e| ProviderError::Hard(format!("enroll the TOTP seed: {e}")))?;
        }

        let mut args: Vec<String> = [
            "credentials",
            "--json",
            "login",
            "--provider",
            provider,
            "--account",
            &self.account,
            "--email",
            &self.email,
            "--vendor-base",
            &self.vendor_base,
            "--executor",
            EXECUTOR,
        ]
        .map(String::from)
        .to_vec();
        if self.headless {
            args.push("--headless".into());
        }
        if let Some(bin) = &self.browser_bin {
            args.extend(["--browser-bin".to_string(), bin.clone()]);
        }
        args.extend(self.extra_args.iter().cloned());
        // argv only: the password and the passphrase travel in the environment.
        log.record(format!("$ ah {}", args.join(" ")));
        let mut cmd = home.ah();
        cmd.args(&args).env("AH_LOGIN_PASSWORD", self.password.as_str());
        let run = run_cli(cmd, self.timeout).await.map_err(|e| classifier.classify(e))?;
        log.record(format!("exit code {}", run.code));

        let mut secrets = self.secret_strings(home);
        if let Some(index) = find_leak(&run.all(), &secrets) {
            return Err(ProviderError::Hard(format!(
                "a hard secret (#{index}) reached the command output"
            )));
        }
        let doc = run.json();
        match run.code {
            0 => {}
            3 => {
                return Ok(Attempt::OperatorRequired(format!(
                    "the login stopped for the operator ({})",
                    doc.as_ref()
                        .and_then(|d| d["reason"].as_str())
                        .unwrap_or("operator-login-required")
                )));
            }
            4 => {
                return Err(ProviderError::Hard(
                    "the provider asked for a second factor and no enrolled factor could answer \
                     it (exit 4)"
                        .to_string(),
                ));
            }
            code => {
                let message = doc
                    .as_ref()
                    .and_then(|d| d["message"].as_str().map(str::to_string))
                    .unwrap_or_else(|| run.stderr.lines().last().unwrap_or_default().to_string());
                return Err(classifier.classify(format!("login exited {code}: {message}")));
            }
        }

        // --- the command says it succeeded: verify it, do not trust it -------
        let doc = doc.ok_or_else(|| {
            ProviderError::Hard("login exited 0 but printed no JSON result".to_string())
        })?;
        let stored = doc["stored"].as_array().cloned().unwrap_or_default();
        if stored.is_empty() {
            return Err(ProviderError::Hard(
                "login exited 0 but stored nothing".to_string(),
            ));
        }
        let slot_path = scoped_credential_file_path(
            &config,
            &self.account,
            &slot.agent,
            slot.kind,
            Some(&executor),
            true,
        )
        .map_err(|e| ProviderError::Hard(format!("resolve the cached slot: {e}")))?;
        let slot_canonical = std::fs::canonicalize(&slot_path).unwrap_or(slot_path.clone());
        let reported_slot = stored.iter().any(|s| {
            s["path"].as_str().is_some_and(|p| {
                std::fs::canonicalize(p).unwrap_or_else(|_| PathBuf::from(p)) == slot_canonical
            })
        });
        if !reported_slot {
            return Err(ProviderError::Hard(
                "login stored objects but not in the cached-credential slot the pipeline watches"
                    .to_string(),
            ));
        }

        // Refresh: re-read the sealed soft credential.
        let current = self.cached_payload(home).await.ok_or_else(|| {
            ProviderError::Hard("the refreshed cached credential cannot be read back".to_string())
        })?;
        if current == seeded.payload || current.to_string().contains(&seeded.marker) {
            return Err(ProviderError::Hard(
                "the cached soft credential still holds the stale value: not refreshed".to_string(),
            ));
        }
        let modified = std::fs::metadata(&slot_path)
            .and_then(|m| m.modified())
            .map_err(|e| ProviderError::Hard(format!("stat the refreshed credential: {e}")))?;
        if modified <= seeded.modified {
            return Err(ProviderError::Hard(
                "the cached soft credential was not re-sealed (modification time unchanged)"
                    .to_string(),
            ));
        }

        // The fresh credential's own values must not have reached the terminal.
        secrets.extend(secret_values(&current));
        if let Some(index) = find_leak(&run.all(), &secrets) {
            return Err(ProviderError::Hard(format!(
                "a credential value (#{index}) reached the command output"
            )));
        }
        Ok(Attempt::Recovered(Proof {
            challenges_answered: doc["challengesAnswered"].as_u64().unwrap_or(0),
            refreshed: vec![format!("{}/{}", slot.agent.cli_arg(), slot.kind.as_str())],
        }))
    }

    async fn run_claude(&self, home: &Home, log: &TestLog) -> Result<Attempt, ProviderError> {
        let classifier = FlakeClassifier::new();
        let claude = self.claude.as_ref().ok_or_else(|| {
            ProviderError::Hard("the Claude route has no live configuration".to_string())
        })?;
        let profile_name = format!("{}-profile", self.account);
        let server_name = "tier2b-login-mailbox";

        // The account and its managed profile exist before the commands run.
        let config = home.config();
        let mut registry = load_registry(&config).await.unwrap_or_else(|_| AccountRegistry::new());
        registry.add_account(Account::new(self.account.clone(), AgentSoftware::Claude));
        save_registry(&config, &registry)
            .await
            .map_err(|e| ProviderError::Hard(format!("save the registry: {e}")))?;
        let profile = home.profiles_dir().join(&profile_name);
        std::fs::create_dir_all(&profile)
            .map_err(|e| ProviderError::Hard(format!("create the profile: {e}")))?;
        agent_browser_profiles::ProfileMetadata {
            profile_name: profile_name.clone(),
            ..agent_browser_profiles::ProfileMetadata::default()
        }
        .write_to(profile.join(agent_browser_profiles::METADATA_FILE_NAME))
        .map_err(|e| ProviderError::Hard(format!("write the profile metadata: {e}")))?;

        // The mailbox credential reaches `ah servers add` as a 0600 file.
        let key_file = home.root.join("login-mailbox.apikey");
        write_private(&key_file, &format!("{}\n", claude.api_key.as_str()))
            .map_err(|e| ProviderError::Hard(format!("write the mailbox key file: {e}")))?;

        let started = SystemTime::now();
        let secrets = self.secret_strings(home);
        for step in claude_steps(self, claude, &profile_name, server_name, &key_file) {
            log.record(format!("$ ah {}", step.join(" ")));
            let mut cmd = home.ah();
            cmd.args(&step);
            let run = run_cli(cmd, self.timeout).await.map_err(|e| classifier.classify(e))?;
            log.record(format!("exit code {}", run.code));
            let mut watched = secrets.clone();
            watched.push("sk-ant-oat".to_string());
            if let Some(index) = find_leak(&run.all(), &watched) {
                return Err(ProviderError::Hard(format!(
                    "a hard secret or token (#{index}) reached the command output"
                )));
            }
            match run.code {
                0 => {}
                3 => {
                    return Ok(Attempt::OperatorRequired(
                        "Claude stopped at a human check or a step-up the operator must complete"
                            .to_string(),
                    ));
                }
                code => {
                    let last = run.stderr.lines().last().unwrap_or_default().to_string();
                    return Err(classifier.classify(format!(
                        "`ah {}` exited {code}: {last}",
                        step[..step.len().min(3)].join(" ")
                    )));
                }
            }
        }

        // The refreshed soft credential: the minted setup token's launch file.
        let launch_file = config
            .keys_dir()
            .map_err(|e| ProviderError::Hard(format!("resolve the keys dir: {e}")))?
            .join(&self.account)
            .join("claude.json");
        let modified = std::fs::metadata(&launch_file).and_then(|m| m.modified()).map_err(|e| {
            ProviderError::Hard(format!("the minted setup token was not stored: {e}"))
        })?;
        if modified < started {
            return Err(ProviderError::Hard(
                "the Claude setup token was not re-minted by this run".to_string(),
            ));
        }
        Ok(Attempt::Recovered(Proof {
            // The login mail IS the hard-factor challenge of this route.
            challenges_answered: 1,
            refreshed: vec!["claude/long-lived-issued-token".to_string()],
        }))
    }
}

/// Write `contents` to `path` readable by the owner only.
fn write_private(path: &Path, contents: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(contents.as_bytes())
}

/// The `ah` invocations of the Claude route, in order. Pure so the plan can be
/// reviewed without a browser: no secret is on any argv (the mailbox key is a
/// file path).
fn claude_steps(
    recovery: &Recovery,
    claude: &ClaudeLive,
    profile: &str,
    server_name: &str,
    key_file: &Path,
) -> Vec<Vec<String>> {
    let s = |v: &str| v.to_string();
    let mut login = vec![
        s("credentials"),
        s("email-forwarding"),
        s("login"),
        recovery.account.clone(),
        s("--browser-profile"),
        s(profile),
        s("--account-email"),
        recovery.email.clone(),
        s("--channel"),
        s("login-mailbox"),
        s("--server"),
        s(server_name),
    ];
    if let Some(url) = &claude.sign_in_url {
        login.extend([s("--sign-in-url"), url.clone()]);
    }
    let mut mint = vec![
        s("credentials"),
        s("mint"),
        s("--provider"),
        s("claude"),
        s("--account"),
        recovery.account.clone(),
        s("--browser-profile"),
        s(profile),
        s("--consent-url"),
        claude.consent_url.clone(),
    ];
    if let Some(url) = &claude.probe_url {
        mint.extend([s("--probe-url"), url.clone()]);
    }
    if let Some(bin) = &recovery.browser_bin {
        mint.extend([s("--browser-bin"), bin.clone()]);
    }
    vec![
        vec![
            s("servers"),
            s("add"),
            s(server_name),
            claude.server_url.clone(),
            s("--api-key-file"),
            key_file.display().to_string(),
        ],
        login,
        mint,
    ]
}

// ===========================================================================
// The live inputs
// ===========================================================================

/// `AH_CRED_LIVE_<ID>_<SUFFIX>`: a per-account runner variable (never in the
/// repository, never a secret file).
fn live_env(id: &str, suffix: &str) -> Option<String> {
    std::env::var(format!("AH_CRED_LIVE_{}_{suffix}", id.to_ascii_uppercase()))
        .ok()
        .filter(|v| !v.trim().is_empty())
}

fn missing_env(id: &str, suffix: &str) -> ProviderError {
    ProviderError::Hard(format!(
        "live secrets are present for {id} but AH_CRED_LIVE_{}_{suffix} is not set on the runner",
        id.to_ascii_uppercase()
    ))
}

/// Build the recovery of live account `id` from the hard secrets and the runner
/// variables. Every missing input is a HARD failure: a present secret with an
/// unconfigured endpoint must never pass quietly. A provider without a route
/// hard-fails too.
fn live_recovery(id: &str, secrets: &dyn HardSecretSource) -> Result<Recovery, ProviderError> {
    let route = route_for(id).ok_or_else(|| {
        ProviderError::Hard(format!(
            "no production recovery route is wired for provider {id}; add it to route_for \
             before enabling its secrets"
        ))
    })?;
    let hard = |name: &str| -> Result<Zeroizing<String>, ProviderError> {
        secrets
            .read(&format!("{id}-{name}"))
            .ok_or_else(|| ProviderError::Hard(format!("hard secret {id}-{name} missing or empty")))
    };
    let mut recovery = Recovery {
        id: id.to_string(),
        route: route.clone(),
        account: format!("{id}-tier2b"),
        vendor_base: String::new(),
        email: String::new(),
        password: Zeroizing::new(String::new()),
        factor: FactorSource::Absent,
        extra_args: Vec::new(),
        headless: false,
        browser_bin: live_env(id, "BROWSER_BIN")
            .or_else(|| std::env::var("AH_CRED_LIVE_BROWSER_BIN").ok()),
        claude: None,
        timeout: LIVE_CLI_TIMEOUT,
    };
    match route {
        Route::OperatorRequired(_) => {}
        Route::Adapter(_) => {
            recovery.vendor_base =
                live_env(id, "BASE_URL").ok_or_else(|| missing_env(id, "BASE_URL"))?;
            recovery.email = live_env(id, "EMAIL").ok_or_else(|| missing_env(id, "EMAIL"))?;
            recovery.password = hard("password")?;
            recovery.factor = if roster_hard_refs(id).iter().any(|r| r.ends_with("-totp-seed")) {
                FactorSource::Seed(hard("totp-seed")?)
            } else {
                FactorSource::Absent
            };
            if let Some(client) = live_env(id, "CLIENT_ID") {
                recovery.extra_args.extend(["--client-id".to_string(), client]);
            }
            if let Some(redirect) = live_env(id, "REDIRECT_URI") {
                recovery.extra_args.extend(["--redirect-uri".to_string(), redirect]);
            }
        }
        Route::ClaudeEmailMint => {
            recovery.email = live_env(id, "EMAIL").ok_or_else(|| missing_env(id, "EMAIL"))?;
            recovery.claude = Some(ClaudeLive {
                server_url: live_env(id, "SERVER_URL")
                    .ok_or_else(|| missing_env(id, "SERVER_URL"))?,
                api_key: hard("email-channel")?,
                consent_url: live_env(id, "CONSENT_URL")
                    .ok_or_else(|| missing_env(id, "CONSENT_URL"))?,
                probe_url: live_env(id, "PROBE_URL"),
                sign_in_url: live_env(id, "SIGN_IN_URL"),
            });
        }
    }
    Ok(recovery)
}

// ===========================================================================
// Verdict
// ===========================================================================

/// What a whole run found, by the three-valued outcome plus operator-required.
#[derive(Debug, Default)]
struct Tally {
    recovered: Vec<(String, Proof)>,
    operator_required: Vec<(String, String)>,
    quarantined: Vec<String>,
    hard_failures: Vec<String>,
}

impl Tally {
    fn record(&mut self, id: &str, outcome: RetryOutcome<Attempt>) {
        match outcome {
            RetryOutcome::Ok(Attempt::Recovered(proof)) => {
                self.recovered.push((id.to_string(), proof));
            }
            RetryOutcome::Ok(Attempt::OperatorRequired(why)) => {
                self.operator_required.push((id.to_string(), why));
            }
            RetryOutcome::Quarantined {
                flake_attempts,
                last_reason,
            } => {
                self.quarantined.push(format!(
                    "{id}: after {flake_attempts} flaky attempts: {last_reason}"
                ));
            }
            RetryOutcome::HardFailure(reason) => self.hard_failures.push(format!("{id}: {reason}")),
        }
    }

    /// `Err` with the reason when the run must fail. Quarantined and
    /// operator-required accounts never count as a recovery; with
    /// `require_challenge` the run also needs one recovery in which a hard
    /// factor was really answered (otherwise the Tier-2b property is unproven).
    fn verdict(&self, require_challenge: bool) -> Result<(), String> {
        if !self.hard_failures.is_empty() {
            return Err(format!("hard failures: {:?}", self.hard_failures));
        }
        if self.recovered.is_empty() {
            return Err(format!(
                "no account recovered unattended (quarantined: {:?}; operator-required: {:?})",
                self.quarantined, self.operator_required
            ));
        }
        if require_challenge && !self.recovered.iter().any(|(_, p)| p.challenges_answered > 0) {
            return Err(
                "no recovery answered a hard-factor challenge: the provider never asked, so the \
                 unattended second-factor path is unproven"
                    .to_string(),
            );
        }
        Ok(())
    }

    fn report(&self) -> String {
        format!(
            "recovered=[{}] operator-required=[{}] quarantined=[{}] hard-failures=[{}]",
            self.recovered.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>().join(", "),
            self.operator_required
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            self.quarantined.len(),
            self.hard_failures.len()
        )
    }
}

// ===========================================================================
// The LIVE gate
// ===========================================================================

/// Recover every live account through the production path (module docs).
///
/// Operator-present on the trusted runner: see "NEEDS-LIVE (M15-TIER2B)" in
/// `Credential-Automation.milestones.org` for the exact command. The first run
/// is expected to stop fail-closed at the first page of any provider whose
/// real endpoints the adapters do not map yet
/// (`issues/2026-10-23-login-adapters-hard-code-the-fixture-endpoint-paths.org`);
/// that is a reported failure, not a pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn e2e_live_unattended_relogin_all_providers() {
    // Tier 2b: an account is runnable when all of its hard refs are decrypted.
    let decision = hard_live_gate_from_env();
    if !decision.run {
        let msg = decision
            .skip_message()
            .unwrap_or_else(|| "SKIP live credential suite: gate disabled".to_string());
        eprintln!("{msg}");
        skip_void!(&msg);
    }
    let secrets = HardSecrets::from_hard_gate(&decision)
        .expect("a running hard gate resolves its cred-live directory");

    let available = decision.available_accounts();
    // Accounts with no hard reference by design (gemini) are never "available"
    // to the hard gate, yet must be reported, not silently dropped.
    let registry = TestAccountsRegistry::embedded();
    let operator_only: Vec<String> = registry
        .accounts
        .iter()
        .filter(|a| a.hard_secret_refs.is_empty())
        .filter(|a| matches!(route_for(&a.id), Some(Route::OperatorRequired(_))))
        .map(|a| a.id.clone())
        .collect();
    eprintln!(
        "M15 live recovery: {} account(s) available: [{}]; operator-only: [{}]",
        available.len(),
        available.join(", "),
        operator_only.join(", ")
    );

    let retry = RetryPolicy::default();
    let mut ledger = QuarantineLedger::new();
    let mut tally = Tally::default();
    let log = TestLog::new("tier2b-live-recovery");

    for id in &operator_only {
        match live_recovery(id, &secrets) {
            Ok(recovery) => {
                let home = Home::live();
                let outcome = recovery.run(&home, &log).await;
                // An operator-only account never launches anything, but a
                // failure to classify it must not vanish: it is a hard failure.
                match outcome {
                    Ok(attempt) => tally.record(id, RetryOutcome::Ok(attempt)),
                    Err(e) => tally.hard_failures.push(format!("{id}: {}", e.message())),
                }
            }
            Err(e) => tally.hard_failures.push(format!("{id}: {}", e.message())),
        }
    }

    for id in &available {
        let recovery = match live_recovery(id, &secrets) {
            Ok(recovery) => recovery,
            Err(e) => {
                tally.hard_failures.push(format!("{id}: {}", e.message()));
                continue;
            }
        };
        let outcome = run_with_retry_and_quarantine(id, &retry, &mut ledger, |_attempt| {
            let recovery = &recovery;
            let log = &log;
            async move {
                // Every attempt starts from a clean home: a flake must not leave
                // a half-recovered cache for the next one to mistake as fresh.
                let home = Home::live();
                recovery.run(&home, log).await
            }
        })
        .await;
        tally.record(id, outcome);
    }

    eprintln!("M15 live recovery: {}", tally.report());
    eprintln!("M15 live recovery quarantine: {}", ledger.report());
    for (id, why) in &tally.operator_required {
        eprintln!("OPERATOR REQUIRED (not a recovery): {id}: {why}");
    }
    if let Err(reason) = tally.verdict(true) {
        panic!("Tier 2b live recovery failed: {reason}");
    }
}

// ===========================================================================
// Pure tests (any unix host, no browser)
// ===========================================================================

fn invented_secrets(entries: &[(&str, &str)]) -> InventedHardSecrets {
    InventedHardSecrets(entries.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect())
}

/// Every roster account has a route or is plainly unwired; nothing that is
/// wired lacks the pieces the pipeline needs.
#[test]
#[serial_test::parallel(env)]
fn test_every_roster_account_has_a_production_route() {
    let registry = TestAccountsRegistry::embedded();
    for account in &registry.accounts {
        let route = route_for(&account.id)
            .unwrap_or_else(|| panic!("roster account {} has no route", account.id));
        match route {
            Route::Adapter(_) => {
                assert!(
                    soft_slot(&account.id).is_some(),
                    "{}: no soft slot",
                    account.id
                );
                assert!(
                    account.hard_secret_refs.iter().any(|r| r.ends_with("-password")),
                    "{}: an adapter login needs its password as a hard ref",
                    account.id
                );
            }
            Route::ClaudeEmailMint => assert!(
                account.hard_secret_refs.iter().any(|r| r.ends_with("-email-channel")),
                "claude needs its email channel as a hard ref"
            ),
            Route::OperatorRequired(_) => assert!(
                account.hard_secret_refs.is_empty(),
                "an operator-required account holds no hard secret to type"
            ),
        }
    }
}

/// An unwired provider HARD-FAILS (it can never be mistaken for a recovery), and
/// the failure happens before any secret is read or process started.
#[test]
#[serial_test::parallel(env)]
fn test_unwired_provider_hard_fails_loudly() {
    let secrets = invented_secrets(&[("mystery-password", "fixture-password-1234")]);
    let error = live_recovery("mystery", &secrets).err().expect("no route");
    assert!(matches!(error, ProviderError::Hard(_)), "{error:?}");
    assert!(
        error.message().contains("no production recovery route"),
        "{}",
        error.message()
    );
}

/// A present hard secret with an unconfigured endpoint is a hard failure.
#[test]
#[serial_test::parallel(env)]
fn test_missing_runner_configuration_is_a_hard_failure() {
    let secrets = invented_secrets(&[
        ("codex-password", "fixture-password-1234"),
        ("codex-totp-seed", HERMETIC_SEED),
    ]);
    // The variable names are unset in every dev shell and CI job.
    if live_env("codex", "BASE_URL").is_some() {
        return;
    }
    let error = live_recovery("codex", &secrets).err().expect("no BASE_URL");
    assert!(matches!(error, ProviderError::Hard(_)));
    assert!(
        error.message().contains("AH_CRED_LIVE_CODEX_BASE_URL"),
        "{}",
        error.message()
    );
}

/// The hard-secret reader serves hard references only: it is not a way to read
/// a soft credential or an arbitrary file, and a name that merely resembles one
/// is refused.
#[test]
#[serial_test::parallel(env)]
fn test_hard_secret_source_refuses_anything_but_hard_references() {
    let dir = tempfile::tempdir().unwrap();
    for name in [
        "codex-totp-seed",
        "codex-consumer-lineage",
        "cursor-browser-session",
        "notes",
    ] {
        std::fs::write(dir.path().join(name), "fixture-value-0001\n").unwrap();
    }
    let decision = ah_cred_test_server::live_secret::evaluate_hard_live_gate(
        Some("1"),
        Some(dir.path()),
        &TestAccountsRegistry::embedded(),
    );
    // Only the totp seed of codex is present: the account is incomplete, but the
    // gate still runs only if some account is available.
    assert!(
        !decision.run,
        "an incomplete directory must not run the hard gate"
    );
    assert!(HardSecrets::from_hard_gate(&decision).is_none());

    let source = HardSecrets {
        dir: dir.path().to_path_buf(),
    };
    assert_eq!(
        source.read("codex-totp-seed").as_deref().map(String::as_str),
        Some("fixture-value-0001")
    );
    for refused in [
        "codex-consumer-lineage",
        "cursor-browser-session",
        "notes",
        "../notes",
        "codex-totp-seed/../notes",
        "../codex-totp-seed",
    ] {
        assert!(source.read(refused).is_none(), "{refused} must be refused");
    }
}

/// A source can be built only from a RUNNING decision of the hard tier: not from
/// a skipped one, nor from the Tier-2a or full-tier decisions.
#[test]
#[serial_test::parallel(env)]
fn test_hard_secrets_need_a_running_hard_gate() {
    let registry = TestAccountsRegistry::embedded();
    let dir = tempfile::tempdir().unwrap();
    for name in registry.all_secret_refs() {
        std::fs::write(dir.path().join(&name), "fixture-value-0001\n").unwrap();
    }
    let running = ah_cred_test_server::live_secret::evaluate_hard_live_gate(
        Some("1"),
        Some(dir.path()),
        &registry,
    );
    assert!(running.run);
    assert!(HardSecrets::from_hard_gate(&running).is_some());

    let off = ah_cred_test_server::live_secret::evaluate_hard_live_gate(
        None,
        Some(dir.path()),
        &registry,
    );
    assert!(HardSecrets::from_hard_gate(&off).is_none(), "gate off");
    let full = ah_cred_test_server::live_secret::evaluate_live_gate(
        Some("1"),
        Some(dir.path()),
        &registry,
    );
    assert!(full.run);
    assert!(
        HardSecrets::from_hard_gate(&full).is_none(),
        "the full-tier decision is not the hard gate"
    );
}

/// Gemini is classified operator-required without launching anything, and the
/// tally never counts that as a recovery.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_gemini_is_operator_required_and_never_a_recovery() {
    let recovery = Recovery {
        id: "gemini".into(),
        route: route_for("gemini").unwrap(),
        account: "gemini-tier2b".into(),
        vendor_base: String::new(),
        email: String::new(),
        password: Zeroizing::new(String::new()),
        factor: FactorSource::Absent,
        extra_args: Vec::new(),
        headless: false,
        browser_bin: None,
        claude: None,
        timeout: Duration::from_secs(1),
    };
    let home = Home::new(HERMETIC_PASSPHRASE, None);
    let log = TestLog::new("tier2b-gemini-operator-required");
    let attempt = recovery.run(&home, &log).await.expect("classification, not failure");
    assert!(
        matches!(attempt, Attempt::OperatorRequired(_)),
        "{attempt:?}"
    );
    assert!(
        !home.config().keys_dir().unwrap().exists(),
        "nothing was sealed and no process ran"
    );
    let mut tally = Tally::default();
    tally.record("gemini", RetryOutcome::Ok(attempt));
    assert!(tally.recovered.is_empty());
    let verdict = tally.verdict(false).unwrap_err();
    assert!(verdict.contains("no account recovered"), "{verdict}");
}

/// Quarantined is never a pass; a hard failure fails even beside a recovery; a
/// recovery that never met a challenge does not prove Tier 2b on the live run.
#[test]
#[serial_test::parallel(env)]
fn test_verdict_keeps_the_three_valued_semantics() {
    let proof = |n| Proof {
        challenges_answered: n,
        refreshed: vec!["x/y".into()],
    };
    let mut quarantined_only = Tally::default();
    quarantined_only.record(
        "codex",
        RetryOutcome::Quarantined {
            flake_attempts: 3,
            last_reason: "429".into(),
        },
    );
    assert!(
        quarantined_only.verdict(false).is_err(),
        "quarantined is not a pass"
    );

    let mut mixed = Tally::default();
    mixed.record("cursor", RetryOutcome::Ok(Attempt::Recovered(proof(1))));
    mixed.record("grok", RetryOutcome::HardFailure("boom".into()));
    assert!(
        mixed.verdict(true).is_err(),
        "a hard failure beside a recovery still fails"
    );

    let mut no_challenge = Tally::default();
    no_challenge.record("cursor", RetryOutcome::Ok(Attempt::Recovered(proof(0))));
    assert!(no_challenge.verdict(false).is_ok());
    assert!(
        no_challenge.verdict(true).is_err(),
        "no hard factor was ever answered"
    );

    let mut good = Tally::default();
    good.record("cursor", RetryOutcome::Ok(Attempt::Recovered(proof(1))));
    good.record(
        "gemini",
        RetryOutcome::Ok(Attempt::OperatorRequired("operator".into())),
    );
    good.record(
        "codex",
        RetryOutcome::Quarantined {
            flake_attempts: 3,
            last_reason: "429".into(),
        },
    );
    assert!(good.verdict(true).is_ok());
    assert_eq!(good.recovered.len(), 1, "only the real recovery counts");
}

/// The output scanner finds a planted secret, reports its index and not its
/// value, and ignores values too short to be meaningful.
#[test]
#[serial_test::parallel(env)]
fn test_leak_scanner_detects_a_planted_secret() {
    let secrets = vec!["short".to_string(), "fixture-planted-secret-77".to_string()];
    assert_eq!(
        find_leak("all quiet, even with short around", &secrets),
        None
    );
    assert_eq!(
        find_leak("oops fixture-planted-secret-77 printed", &secrets),
        Some(1)
    );
}

/// The Claude plan puts no secret on any argv: the mailbox key is a file.
#[test]
#[serial_test::parallel(env)]
fn test_claude_route_plan_has_no_secret_on_argv() {
    let claude = ClaudeLive {
        server_url: "https://hub.example.test".into(),
        api_key: Zeroizing::new("fixture-mailbox-api-key-5521".into()),
        consent_url: "https://claude.example.test/consent".into(),
        probe_url: Some("https://api.example.test".into()),
        sign_in_url: None,
    };
    let recovery = Recovery {
        id: "claude".into(),
        route: Route::ClaudeEmailMint,
        account: "claude-tier2b".into(),
        vendor_base: String::new(),
        email: "someone@mail.example.test".into(),
        password: Zeroizing::new(String::new()),
        factor: FactorSource::Absent,
        extra_args: Vec::new(),
        headless: false,
        browser_bin: None,
        claude: None,
        timeout: Duration::from_secs(1),
    };
    let steps = claude_steps(
        &recovery,
        &claude,
        "claude-tier2b-profile",
        "hub",
        Path::new("/k/key"),
    );
    assert_eq!(steps.len(), 3);
    assert_eq!(&steps[0][..3], ["servers", "add", "hub"]);
    assert!(steps[1].windows(2).any(|w| w == ["--channel", "login-mailbox"]));
    assert!(steps[2].windows(2).any(|w| w[0] == "--browser-profile"));
    assert!(steps[2].windows(2).any(|w| w[0] == "--probe-url"));
    let argv = steps.concat().join(" ");
    assert!(
        !argv.contains("fixture-mailbox-api-key-5521"),
        "the key is a file, not an argument"
    );
}

// ===========================================================================
// The HERMETIC counterpart (Linux: real Chromium, like the M2/M17 tests)
// ===========================================================================

#[cfg(target_os = "linux")]
mod hermetic {
    use std::net::SocketAddr;

    use ah_cred_test_server::vendor::{
        FIXTURE_EMAIL, FIXTURE_PASSWORD, VendorReport, oauth_client_id,
    };
    use ah_cred_test_server::{AppState, ServerConfig, serve};
    use ah_credentials::cdp_enrollment::{BrowserWindow, CdpBrowser, ChromiumLaunch};
    use ah_credentials::enrollment::load_intent;

    use super::login_mailboxes_support::{Replica, ServerSetup};
    use super::*;

    const KEY: &str = "tier2b-mailbox-key-3f9a1c";
    const USER: &str = "tier2b-user";
    const STEP_TIMEOUT: Duration = Duration::from_secs(30);

    fn chromium() -> PathBuf {
        ChromiumLaunch::find_executable().expect(
            "no Chromium found (AH_CHROMIUM_EXECUTABLE, PLAYWRIGHT_CHROMIUM_EXECUTABLE, PATH): \
             this hermetic test asserts the real-browser path and does not skip",
        )
    }

    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
    }

    /// A vendor-fixture server; its base URL as the browser sees it.
    struct Vendor {
        base: String,
        origin: String,
        http: reqwest::Client,
        _server: tokio::task::JoinHandle<()>,
    }

    impl Vendor {
        async fn start(require_2fa: bool, vendor_seed: Option<&str>) -> Self {
            let (local, handle) = serve(
                SocketAddr::from(([127, 0, 0, 1], 0)),
                AppState::new(ServerConfig {
                    require_2fa,
                    ..Default::default()
                }),
            )
            .await
            .expect("spawn the vendor fixtures");
            let base = format!("http://127.0.0.1:{}", local.port());
            let vendor = Self {
                // Chromium refuses a bare IP as a WebAuthn RP id.
                origin: base.replace("127.0.0.1", "localhost"),
                base,
                http: reqwest::Client::new(),
                _server: handle,
            };
            if let Some(seed) = vendor_seed {
                let response = vendor
                    .http
                    .post(format!("{}/api/totp-secret", vendor.base))
                    .json(&json!({ "secret_base32": seed }))
                    .send()
                    .await
                    .expect("totp secret");
                assert!(response.status().is_success());
            }
            vendor
        }

        async fn report(&self) -> VendorReport {
            self.http
                .get(format!("{}/api/vendor/report", self.base))
                .send()
                .await
                .expect("report")
                .json()
                .await
                .expect("report json")
        }
    }

    fn count(map: &BTreeMap<String, u64>, provider: &str) -> u64 {
        map.get(provider).copied().unwrap_or(0)
    }

    /// The vendor key the fixture knows `id` by.
    fn vendor_key(id: &str) -> &'static str {
        match id {
            "codex" => "openai",
            "grok" => "xai",
            "copilot" => "github",
            "cursor" => "cursor",
            other => panic!("no fixture vendor for {other}"),
        }
    }

    /// The hermetic recovery of roster account `id` against `vendor`.
    fn recovery(id: &str, vendor: &Vendor, factor: FactorSource, account: &str) -> Recovery {
        let mut extra_args = Vec::new();
        if let Some(client) =
            oauth_client_id(vendor_key(id)).filter(|_| id == "codex" || id == "grok")
        {
            extra_args.extend([
                "--client-id".to_string(),
                client.to_string(),
                "--redirect-uri".to_string(),
                format!("http://127.0.0.1:{}/auth/callback", free_port()),
            ]);
        }
        Recovery {
            id: id.to_string(),
            route: route_for(id).expect("a wired provider"),
            account: account.to_string(),
            vendor_base: vendor.base.clone(),
            email: FIXTURE_EMAIL.to_string(),
            password: Zeroizing::new(FIXTURE_PASSWORD.to_string()),
            factor,
            extra_args,
            headless: true,
            browser_bin: Some(chromium().display().to_string()),
            claude: None,
            timeout: HERMETIC_CLI_TIMEOUT,
        }
    }

    fn home() -> Home {
        Home::new(HERMETIC_PASSPHRASE, Some(BROWSER_ARGS))
    }

    /// Run `recovery` through the retry/quarantine helper with no backoff, as
    /// the live test does, and return its three-valued outcome.
    async fn run_through_helper(
        recovery: &Recovery,
        home: &Home,
        log: &TestLog,
    ) -> (RetryOutcome<Attempt>, QuarantineLedger) {
        let policy = RetryPolicy {
            max_attempts: 2,
            base_delay: Duration::ZERO,
            factor: 1,
            max_delay: Duration::ZERO,
        };
        let mut ledger = QuarantineLedger::new();
        let outcome =
            run_with_retry_and_quarantine(&recovery.id, &policy, &mut ledger, |_| async move {
                recovery.run(home, log).await
            })
            .await;
        (outcome, ledger)
    }

    /// A challenge (TOTP) is solved from the vault seed with no human, the cached
    /// soft credential is replaced by the recovery, and no hard secret reaches
    /// any output or the test's log -- for each provider with an M2 adapter.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn e2e_hermetic_hard_recovery_solves_totp_unattended_and_refreshes_cached_credentials() {
        let log = TestLog::new("tier2b-hermetic-recovery");
        let mut tally = Tally::default();
        let mut invented: Vec<String> =
            vec![HERMETIC_SEED.to_string(), FIXTURE_PASSWORD.to_string()];
        for id in ["codex", "grok", "cursor"] {
            let vendor = Vendor::start(true, Some(HERMETIC_SEED)).await;
            // The invented hard secrets, under the roster's own names, read
            // through the very same checked path the live run uses.
            let secrets = invented_secrets(&[
                (&format!("{id}-password"), FIXTURE_PASSWORD),
                (&format!("{id}-totp-seed"), HERMETIC_SEED),
            ]);
            let factor =
                FactorSource::Seed(secrets.read(&format!("{id}-totp-seed")).expect("hard ref"));
            let recovery = recovery(id, &vendor, factor, &format!("{id}-tier2b"));
            let home = home();
            let (outcome, ledger) = run_through_helper(&recovery, &home, &log).await;
            assert!(
                ledger.is_empty(),
                "{id}: nothing may be quarantined: {}",
                ledger.report()
            );
            let RetryOutcome::Ok(Attempt::Recovered(proof)) = &outcome else {
                panic!("{id}: expected a recovery, got {outcome:?}");
            };
            assert!(
                proof.challenges_answered >= 1,
                "{id}: a challenge was solved: {proof:?}"
            );
            assert_eq!(proof.refreshed.len(), 1, "{id}: {proof:?}");

            let report = vendor.report().await;
            let provider = vendor_key(id);
            assert_eq!(
                count(&report.credentials_issued, provider),
                1,
                "{id}: one credential issued"
            );
            assert!(
                count(&report.second_factors, provider) >= 1,
                "{id}: the vendor saw a second factor"
            );
            tally.record(id, outcome);
        }
        // Copilot's fixture login has no TOTP step of its own; its second factor
        // is exercised when the vendor demands one.
        let vendor = Vendor::start(true, Some(HERMETIC_SEED)).await;
        let recovery = recovery(
            "copilot",
            &vendor,
            FactorSource::Seed(Zeroizing::new(HERMETIC_SEED.into())),
            "copilot-tier2b",
        );
        let home = home();
        let (outcome, ledger) = run_through_helper(&recovery, &home, &log).await;
        assert!(ledger.is_empty(), "{}", ledger.report());
        tally.record("copilot", outcome);

        // Gemini: the operator is required; it never joins the recoveries.
        let gemini = recovery_for_gemini();
        let attempt = gemini.run(&home, &log).await.expect("classified");
        tally.record("gemini", RetryOutcome::Ok(attempt));

        tally.verdict(true).unwrap_or_else(|e| panic!("{e}: {}", tally.report()));
        assert_eq!(tally.operator_required.len(), 1);
        assert!(!tally.recovered.iter().any(|(id, _)| id == "gemini"));

        // Hard secrets never reached this test's own log either.
        invented.push(HERMETIC_PASSPHRASE.to_string());
        let logged = std::fs::read_to_string(log.path()).expect("read the log");
        assert_eq!(
            find_leak(&logged, &invented),
            None,
            "a hard secret reached the log"
        );
    }

    fn recovery_for_gemini() -> Recovery {
        Recovery {
            id: "gemini".into(),
            route: route_for("gemini").unwrap(),
            account: "gemini-tier2b".into(),
            vendor_base: String::new(),
            email: String::new(),
            password: Zeroizing::new(String::new()),
            factor: FactorSource::Absent,
            extra_args: Vec::new(),
            headless: true,
            browser_bin: None,
            claude: None,
            timeout: Duration::from_secs(1),
        }
    }

    /// No enrolled seed, or a seed that is not the vendor's, FAILS CLOSED: a hard
    /// failure (never quarantined, never a pass), nothing issued, and the stale
    /// cached credential left exactly as it was.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn e2e_hermetic_hard_recovery_fails_closed_without_or_with_a_wrong_seed() {
        let log = TestLog::new("tier2b-hermetic-fail-closed");
        for (label, factor) in [
            ("absent seed", FactorSource::Absent),
            (
                "wrong seed",
                FactorSource::Seed(Zeroizing::new(WRONG_SEED.into())),
            ),
        ] {
            let vendor = Vendor::start(true, Some(HERMETIC_SEED)).await;
            let recovery = recovery("cursor", &vendor, factor, "cursor-tier2b");
            let home = home();
            let (outcome, ledger) = run_through_helper(&recovery, &home, &log).await;
            assert!(
                matches!(outcome, RetryOutcome::HardFailure(_)),
                "{label}: must be a hard failure, got {outcome:?}"
            );
            assert!(
                ledger.is_empty(),
                "{label}: a failed factor is not provider flakiness"
            );
            assert_eq!(
                count(&vendor.report().await.credentials_issued, "cursor"),
                0,
                "{label}: nothing may be issued"
            );
            // The seeded stale cache is still the only thing sealed.
            let cached = recovery.cached_payload(&home).await.expect("the stale cache survives");
            assert!(
                cached["stale_marker"].as_str().is_some_and(|m| m.starts_with("stale-")),
                "{label}: the cache must not have been replaced"
            );
            let mut tally = Tally::default();
            tally.record("cursor", outcome);
            assert!(
                tally.verdict(false).is_err(),
                "{label}: a failed recovery never passes"
            );
        }
    }

    // --- M17: the seed is enrolled by the real `ah credentials enroll` --------

    async fn start_server(home: &Home) -> Replica {
        // The server reads it when it records an enrollment intent.
        std::env::set_var("AH_LOGIN_SURFACE_REGISTRY_DIR", home.sidecars());
        let database = home.root.join("tier2b-server.sqlite").display().to_string();
        Box::pin(Replica::start(&ServerSetup::single_user(
            &database,
            &[(KEY, USER)],
        )))
        .await
    }

    async fn post_login_request(server: &Replica, path: &str, body: Value) -> Value {
        reqwest::Client::new()
            .post(format!("{}{path}", server.base))
            .header("Authorization", format!("ApiKey {KEY}"))
            .json(&body)
            .send()
            .await
            .expect("login request call")
            .error_for_status()
            .expect("the login request call succeeds")
            .json()
            .await
            .expect("login request json")
    }

    /// The developer's sign-in in the login window: sign in to the mock
    /// account in `profile`'s Chromium data, leaving the session cookie there.
    async fn sign_in_in_profile(profile: &Path, origin: &str) {
        let launch = ChromiumLaunch::new(
            chromium(),
            profile.join("browsers").join("chromium"),
            BrowserWindow::Headless,
        );
        let url = format!("{origin}/account/signin?next=/account/security/passkey");
        tokio::task::spawn_blocking(move || {
            let browser = CdpBrowser::launch(&launch)?;
            browser.navigate(&url)?;
            browser.wait_for_any(&["[data-testid=username]"], STEP_TIMEOUT)?;
            browser.fill("[data-testid=username]", "alice@mail.example.test")?;
            browser.fill("[data-testid=password]", "fixture-password")?;
            browser.click("[data-testid=submit]")?;
            browser.wait_for_any(&["[data-testid=passkey-title]"], STEP_TIMEOUT)?;
            browser.close()
        })
        .await
        .expect("join")
        .expect("sign in to the mock account in the profile");
    }

    /// The authenticator-app page contract of the mock relying party.
    fn write_pages(home: &Home, origin: &str) -> String {
        let pages = json!({
            "totp": {
                "origin": origin,
                "url": format!("{origin}/account/security/totp/setup"),
                "otpauth_uri": "[data-testid=totp-setup-uri]",
                "setup_key": "[data-testid=totp-setup-key]",
                "code_input": "[data-testid=totp-setup-code]",
                "submit": "[data-testid=totp-setup-submit]",
                "success": "[data-testid=totp-setup-done]",
                "failure": "[data-testid=totp-setup-error]",
                "timeout_seconds": STEP_TIMEOUT.as_secs(),
            },
        });
        let path = home.root.join("mock-pages.json");
        std::fs::write(&path, serde_json::to_vec_pretty(&pages).unwrap()).expect("write pages");
        path.display().to_string()
    }

    /// The seed is enrolled by the real M17 command (captured from the mock
    /// provider's own setup page, confirmed by it), and the Tier-2b recovery then
    /// solves the vendor's TOTP step from THAT sealed seed -- the operator's
    /// real sequence: enroll once, recover unattended forever after.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[serial_test::serial(env)]
    async fn e2e_hermetic_hard_recovery_with_totp_seed_enrolled_via_m17() {
        let _env = env_snapshot::EnvSnapshot::take();
        let log = TestLog::new("tier2b-hermetic-m17");
        let home = home();
        let server = start_server(&home).await;
        let vendor = Vendor::start(true, None).await;
        let account = "cursor-main";
        let profile = home.profile(account);

        let created = post_login_request(
            &server,
            "/api/v1/login-requests",
            json!({
                "provider": "cursor",
                "profilePath": profile.display().to_string(),
                "purpose": "persistent_account",
                "autonomy": "stored_factors",
                "enroll": ["totp"],
            }),
        )
        .await;
        let request_id = created["id"].as_str().expect("request id").to_string();
        sign_in_in_profile(&profile, &vendor.origin).await;
        let done = post_login_request(
            &server,
            &format!("/api/v1/login-requests/{request_id}/transition"),
            json!({ "status": "completed" }),
        )
        .await;
        assert_eq!(done["status"], "completed");
        assert!(load_intent(&home.sidecars(), &request_id).unwrap().is_some());

        let pages = write_pages(&home, &vendor.origin);
        let browser = chromium().display().to_string();
        let args = [
            "credentials",
            "enroll",
            "--request",
            &request_id,
            "--pages",
            &pages,
            "--browser",
            &browser,
            "--headless",
            "--json",
        ];
        log.record(format!("$ ah {}", args.join(" ")));
        let mut cmd = home.ah();
        cmd.args(args);
        let enroll = run_cli(cmd, HERMETIC_CLI_TIMEOUT).await.expect("run enroll");
        assert_eq!(enroll.code, 0, "M17 enroll failed: {}", enroll.all());
        let outcome: Value = serde_json::from_str(&enroll.stdout).expect("enroll outcome JSON");
        assert_eq!(outcome["enrolled"][0]["factor"], "totp", "{outcome}");
        assert_eq!(outcome["enrolled"][0]["confirmed"], true, "{outcome}");

        let store = VaultTwoFactorStore::new(home.config(), &home.passphrase);
        assert!(
            store
                .list(account)
                .await
                .expect("list factors")
                .iter()
                .any(|f| f.kind == "totp"),
            "the seed is sealed in the vault"
        );

        // Recovery from the vault alone: no hard secret is handed to the harness.
        let recovery = recovery("cursor", &vendor, FactorSource::AlreadyEnrolled, account);
        let (outcome, ledger) = run_through_helper(&recovery, &home, &log).await;
        assert!(ledger.is_empty(), "{}", ledger.report());
        let RetryOutcome::Ok(Attempt::Recovered(proof)) = outcome else {
            panic!("expected a recovery from the M17-enrolled seed, got {outcome:?}");
        };
        assert!(proof.challenges_answered >= 1, "{proof:?}");
        let report = vendor.report().await;
        assert_eq!(count(&report.credentials_issued, "cursor"), 1);
        assert!(count(&report.second_factors, "cursor") >= 1);
    }
}
