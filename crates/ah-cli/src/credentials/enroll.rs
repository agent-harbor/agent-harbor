// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials enroll` — the production entry point of the post-login
//! hard-credential **enrollment drivers** (Credential-Automation **M17**,
//! `specs/Hard-Credential-Enrollment-and-Transfer.md` § 1.5 and § 1.5.1).
//!
//! An Add-account login request records the developer's enrollment intent
//! (`login-enrollment-{request_id}.json`, written by the REST server when the
//! request is created). Completing the login on the server keeps that intent
//! and names this command; this command consumes it, on the host that holds
//! the account's Agent Browser Profile and the fleet vault:
//!
//! * `passkey` and `totp` run in a real Chromium over the profile the login
//!   signed in, driven over `--remote-debugging-pipe`
//!   ([`ah_credentials::cdp_enrollment`]); the provider's pages are described
//!   by a page-contract file (`--pages`). The window is visible: a headless
//!   browser is accepted only against a loopback mock
//!   ([`check_window_policy`], the rule the M23 forwarding playbooks follow).
//! * `email_channel` registers the account's login mailbox over the M23
//!   `/api/v1/login-mailboxes` route ([`LoginMailboxEnrollment`]).
//! * `purpose: mint_issued_token` runs the M20 CDP consent mint last
//!   ([`CdpSetupTokenMinter`]) on the same signed-in profile, once the
//!   enrollment browser is closed, and stores the token as the shared
//!   `LongLivedIssuedToken` account `<account>-token`. It needs `--consent-url`
//!   (no real provider's consent page is built in until it is verified live);
//!   a missing one is refused before anything runs, and the intent is kept.
//!
//! The intent is removed only once every requested credential was
//! established; a failure leaves it (minus the factors already established)
//! for a retry, and exits non-zero. Nothing printed carries a seed, a private
//! key or a confirmation code; the minted login-mailbox address is printed
//! once, as `email-forwarding setup` prints it.

#![allow(clippy::disallowed_methods)] // CLI prints its outcome to stdout.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use serde::Deserialize;
use zeroize::Zeroizing;

use crate::browser_profile_lock::{
    PROFILE_LOCK_FILE, ProfileLockError, ReservedProfileLock, try_acquire_profile_lock,
};
use crate::config::ConfigResult;
use ah_credentials::cdp_enrollment::{
    BrowserWindow, CdpBrowser, CdpPasskeyCeremony, CdpTotpSetup, ChromiumLaunch,
    PasskeyEnrollmentPage, TotpSetupPage, check_window_policy, normalize_setup_key,
};
use ah_credentials::config::CredentialsConfig;
use ah_credentials::enrollment::{
    EnrollFactor, EnrollPurpose, EnrolledFactor, EnrollmentInputs, EnrollmentOutcome,
    PasskeyInputs, complete_login_enrollment, default_intent_dir, load_intent,
    validate_provider_scope,
};

use super::cdp_consent::{BROWSER_ARGS_ENV, CdpMintSettings};
use super::email_forwarding::{LoginMailboxEnrollment, resolve_client};
use super::enroll_token::CdpSetupTokenMinter;

/// How long a provider page step may take when the contract names no
/// timeout: the developer approves "add passkey" / "turn on 2FA" in it.
const DEFAULT_STEP_TIMEOUT: Duration = Duration::from_secs(300);

/// The options of `ah credentials enroll`.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct EnrollArgs {
    /// The completed login request whose enrollment to run.
    #[arg(long = "request", value_name = "REQUEST_ID")]
    pub request_id: String,
    /// JSON file describing the provider's passkey (`passkey`) and
    /// authenticator-app setup (`totp`) pages; needed for those factors.
    #[arg(long, value_name = "FILE")]
    pub pages: Option<PathBuf>,
    /// `totp`: read a pasted setup key from stdin instead of capturing it
    /// from the provider's setup page (sealed, not confirmed).
    #[arg(long)]
    pub totp_key_stdin: bool,
    /// Chromium-family executable (defaults to the discovered one).
    #[arg(long, value_name = "PATH")]
    pub browser: Option<PathBuf>,
    /// Run the browser without a window. Accepted only when every page is
    /// on a loopback mock; enrollment at a provider runs in a window you see.
    #[arg(long)]
    pub headless: bool,
    /// Vault passphrase (flag → `AH_VAULT_PASSPHRASE` → prompt).
    #[arg(long)]
    pub vault_passphrase: Option<String>,
    /// `email_channel`: the login-mailbox server (NAME from the
    /// `[servers.<name>]` catalog or a URL); defaults to the same resolution
    /// `ah login` uses.
    #[arg(long)]
    pub server: Option<String>,
    /// `email_channel`: the user slug of the address (defaults to the
    /// account name).
    #[arg(long)]
    pub slug: Option<String>,
    /// `purpose: mint_issued_token`: the provider's CLI-token consent page
    /// to drive (env `AH_MINT_CONSENT_URL`). Required for a token mint: no
    /// real provider's page is built in until it is verified live.
    #[arg(long, env = "AH_MINT_CONSENT_URL", value_name = "URL")]
    pub consent_url: Option<String>,
    /// `purpose: mint_issued_token`: base URL of the 1-token probe that names
    /// the token's organization (env `AH_MINT_PROBE_BASE_URL`).
    #[arg(long, env = "AH_MINT_PROBE_BASE_URL", value_name = "URL")]
    pub probe_url: Option<String>,
    /// Emit the outcome as JSON.
    #[arg(long)]
    pub json: bool,
}

/// The page-contract file: how the provider's passkey and authenticator-app
/// pages look. Real-provider contracts are not shipped yet (they are part of
/// the gated M15 acceptance), so the developer supplies one.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnrollmentPages {
    /// The passkey page, for `enroll: passkey`.
    #[serde(default)]
    pub passkey: Option<PasskeyPageSpec>,
    /// The authenticator-app setup, for `enroll: totp`.
    #[serde(default)]
    pub totp: Option<TotpPageSpec>,
}

/// The `passkey` member of [`EnrollmentPages`].
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasskeyPageSpec {
    /// The relying-party id the credential is scoped to.
    pub rp_id: String,
    /// The provider origin (`https://host[:port]`).
    pub origin: String,
    /// The passkey settings page, at `origin`.
    pub url: String,
    /// The control that starts the ceremony; omitted: the developer clicks.
    #[serde(default)]
    pub start: Option<String>,
    /// The element the provider shows once it accepted the passkey.
    pub success: String,
    /// The element the provider shows when it refused it.
    #[serde(default)]
    pub failure: Option<String>,
    /// The vault label (default `passkey`).
    #[serde(default)]
    pub label: Option<String>,
    /// How long the step may take (default 300 seconds).
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
}

/// The `totp` member of [`EnrollmentPages`].
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TotpPageSpec {
    /// The provider origin the setup step is at.
    pub origin: String,
    /// The setup page (at `origin`); omitted when the browser is already on it.
    #[serde(default)]
    pub url: Option<String>,
    /// An element whose `href` is the `otpauth://` URI.
    #[serde(default)]
    pub otpauth_uri: Option<String>,
    /// An element whose text is the Base32 setup key.
    #[serde(default)]
    pub setup_key: Option<String>,
    /// The confirmation-code input.
    pub code_input: String,
    /// The control that submits the code.
    pub submit: String,
    /// The element the provider shows once TOTP is on.
    pub success: String,
    /// The element the provider shows when it refused the code.
    #[serde(default)]
    pub failure: Option<String>,
    /// The vault label (default `totp`).
    #[serde(default)]
    pub label: Option<String>,
    /// How long each wait may take (default 300 seconds).
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
}

impl EnrollmentPages {
    /// Read and parse a page-contract file.
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path)
            .with_context(|| format!("read the page contract {}", path.display()))?;
        serde_json::from_slice(&bytes)
            .with_context(|| format!("parse the page contract {}", path.display()))
    }

    /// The page URLs and origins the browser will be sent to, for the
    /// window policy.
    fn urls(&self) -> Vec<&str> {
        let mut urls = Vec::new();
        if let Some(passkey) = &self.passkey {
            urls.extend([passkey.origin.as_str(), passkey.url.as_str()]);
        }
        if let Some(totp) = &self.totp {
            urls.push(totp.origin.as_str());
            urls.extend(totp.url.as_deref());
        }
        urls
    }
}

fn timeout_of(seconds: Option<u64>) -> Duration {
    seconds.map(Duration::from_secs).unwrap_or(DEFAULT_STEP_TIMEOUT)
}

/// The Agent Browser Profile directory an intent's `profile_path` names: an
/// absolute path, a `~/` path, or a profile name under the profiles root.
pub fn resolve_intent_profile(profile_path: &str) -> Result<PathBuf> {
    if profile_path.is_empty() {
        bail!("the login request recorded no browser profile");
    }
    if let Some(rest) = profile_path.strip_prefix("~/") {
        let home = dirs::home_dir().ok_or_else(|| anyhow!("no home directory"))?;
        return Ok(home.join(rest));
    }
    let path = Path::new(profile_path);
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    if path.components().count() != 1 {
        bail!("the recorded browser profile {profile_path:?} is neither a path nor a profile name");
    }
    agent_browser_profiles::resolve_profile_dir(Some(profile_path))
        .map_err(|e| anyhow!("resolve the browser profile {profile_path:?}: {e}"))
}

/// The Chromium user-data directory of a managed Agent Browser Profile
/// (`<profile>/browsers/chromium`, the one `ah desktop login-session` signs
/// in): it must exist and be a real directory, not a link.
pub fn chromium_user_data_dir(profile_dir: &Path) -> Result<PathBuf> {
    let dir = profile_dir.join("browsers").join("chromium");
    for path in [
        profile_dir,
        dir.parent().unwrap_or(profile_dir),
        dir.as_path(),
    ] {
        let metadata = std::fs::symlink_metadata(path).with_context(|| {
            format!(
                "the account's browser profile {} has no signed-in Chromium data; sign in first",
                profile_dir.display()
            )
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            bail!("{} must be a directory, not a link", path.display());
        }
    }
    Ok(dir)
}

/// Take the Agent Browser Profile lock of `profile_dir` for an enrollment run.
/// A live holder (an `ah browser` instance, a forwarding-setup window, another
/// enrollment) is named in the refusal.
pub(crate) fn lock_enrollment_profile(profile_dir: &Path) -> Result<ReservedProfileLock> {
    let name = profile_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    try_acquire_profile_lock(
        &profile_dir.join(PROFILE_LOCK_FILE),
        &format!("enroll-{}", uuid::Uuid::new_v4().simple()),
        &name,
    )
    .map_err(|error| match error {
        ProfileLockError::Held(holder) => anyhow!(
            "browser profile '{name}' is in use ({}); close it (`ah browser kill {}`) and run \
             `ah credentials enroll` again",
            holder.instance_id,
            holder.instance_id
        ),
        ProfileLockError::Io(error) => error.context("lock the browser profile"),
    })
}

/// Whether a window can be shown here.
fn has_display() -> bool {
    if cfg!(target_os = "linux") {
        std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
            || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
    } else {
        true
    }
}

/// Run `ah credentials enroll`.
pub async fn run_enroll(
    config: &ConfigResult,
    credentials_config: &CredentialsConfig,
    args: EnrollArgs,
) -> Result<()> {
    let dir = default_intent_dir();
    let intent = load_intent(&dir, &args.request_id)
        .map_err(|e| anyhow!("read the enrollment intent: {e}"))?
        .ok_or_else(|| {
            anyhow!(
                "login request {} has no pending enrollment (already enrolled, or none was \
                 requested)",
                args.request_id
            )
        })?;
    let wants = |factor: EnrollFactor| intent.enroll.contains(&factor);
    let mints_token = intent.purpose == EnrollPurpose::MintIssuedToken;
    if mints_token && args.consent_url.is_none() {
        // The intent stays recorded: nothing below ran.
        bail!(
            "login request {} also asks for a long-lived token mint, which drives the provider's \
             consent page: pass --consent-url (env AH_MINT_CONSENT_URL); the intent is kept",
            args.request_id
        );
    }
    let capture_totp = wants(EnrollFactor::Totp) && !args.totp_key_stdin;
    let needs_browser = wants(EnrollFactor::Passkey) || capture_totp;

    let pages = match &args.pages {
        Some(path) => EnrollmentPages::load(path)?,
        None if needs_browser => bail!(
            "this enrollment drives the provider's pages in a browser; pass --pages <file> \
             describing them"
        ),
        None => EnrollmentPages::default(),
    };
    let passkey_page = if wants(EnrollFactor::Passkey) {
        let spec = pages
            .passkey
            .clone()
            .ok_or_else(|| anyhow!("the page contract has no `passkey` page"))?;
        validate_provider_scope(&spec.rp_id, &spec.origin)?;
        Some(spec)
    } else {
        None
    };
    let totp_page = if capture_totp {
        Some(
            pages
                .totp
                .clone()
                .ok_or_else(|| anyhow!("the page contract has no `totp` page"))?,
        )
    } else {
        None
    };
    let window = if args.headless {
        BrowserWindow::Headless
    } else {
        BrowserWindow::Headed
    };
    let needs_window = needs_browser || mints_token;
    if needs_window {
        let mut urls = pages.urls();
        urls.extend(args.consent_url.as_deref());
        check_window_policy(window, &urls)?;
        if window == BrowserWindow::Headed && !has_display() {
            bail!(
                "no display to show the enrollment window on; run `ah credentials enroll` in \
                 your desktop session"
            );
        }
    }

    let mut inputs = EnrollmentInputs::default();
    if wants(EnrollFactor::Passkey) || wants(EnrollFactor::Totp) {
        inputs.passphrase = Zeroizing::new(super::vault_unlock::resolve_vault_passphrase(
            args.vault_passphrase.clone(),
        )?);
    } else if let Some(passphrase) = args.vault_passphrase.clone() {
        // A token-only mint seals into the vault when there is one; without
        // a flag, the seal unlocks the way other commands do (environment,
        // OS keystore, terminal prompt) and says so when it cannot.
        inputs.passphrase = Zeroizing::new(passphrase);
    }
    if wants(EnrollFactor::Totp) && args.totp_key_stdin {
        // The shared secret prompt (CRED-AREQ11): without echo when stdin is
        // a terminal, one line from a pipe.
        let line =
            ah_secret_prompt::read_secret("TOTP setup key: ", ah_secret_prompt::PipedPrompt::Hide)
                .context("read the setup key from stdin")?;
        inputs.totp_seed_base32 = Some(normalize_setup_key(&line)?);
    }
    if wants(EnrollFactor::EmailChannel) {
        let client = resolve_client(args.server.as_deref(), config, credentials_config)?;
        let mut registrar = LoginMailboxEnrollment::new(client, credentials_config.clone());
        if let Some(slug) = &args.slug {
            registrar = registrar.with_slug(slug.clone());
        }
        inputs.login_mailbox = Some(Arc::new(registrar));
    }

    // The run holds the Agent Browser Profile lock from before the first
    // browser until the command ends (the lock `ah browser` and the
    // email-forwarding setup window take), so a concurrent `ah browser`
    // launch is refused with the holder named instead of racing Chromium's
    // own singleton. The ceremonies' browser and the token mint's browser
    // run one after the other inside this single hold.
    let (user_data_dir, _profile_lock) = if needs_window {
        let profile_dir = resolve_intent_profile(&intent.profile_path)?;
        let user_data_dir = chromium_user_data_dir(&profile_dir)?;
        let lock = lock_enrollment_profile(&profile_dir)?;
        (Some(user_data_dir), Some(lock))
    } else {
        (None, None)
    };
    let browser = if let (true, Some(user_data_dir)) = (needs_browser, user_data_dir.clone()) {
        let executable = args
            .browser
            .clone()
            .or_else(ChromiumLaunch::find_executable)
            .ok_or_else(|| anyhow!("no Chromium found; pass --browser <path>"))?;
        let mut launch = ChromiumLaunch::new(executable, user_data_dir, window);
        // The same diagnostic and test knob as the consent mint's browser
        // and `ah credentials login`'s (`specs/CLI/credentials.md`): extra
        // shell-quoted switches, such as `--no-sandbox` in a container, or
        // `--use-mock-keychain` where a test must keep a macOS Chromium off
        // the login Keychain. Nothing is added without it.
        launch.extra_args = match std::env::var(BROWSER_ARGS_ENV) {
            Ok(value) => shell_words::split(&value).with_context(|| {
                format!("{BROWSER_ARGS_ENV} is not a valid shell-quoted argument list")
            })?,
            Err(_) => Vec::new(),
        };
        let browser = tokio::task::spawn_blocking(move || CdpBrowser::launch(&launch))
            .await
            .context("launch the enrollment browser")?
            .map_err(|e| {
                anyhow!(
                    "{e} (is the profile still open in another browser, such as the login \
                     session?)"
                )
            })?;
        Some(Arc::new(browser))
    } else {
        None
    };
    if let (Some(browser), Some(spec)) = (&browser, &passkey_page) {
        inputs.passkey = Some(PasskeyInputs {
            label: spec.label.clone().unwrap_or_else(|| "passkey".to_string()),
            rp_id: spec.rp_id.clone(),
            origin: spec.origin.clone(),
        });
        inputs.passkey_ceremony = Some(Arc::new(CdpPasskeyCeremony::new(
            browser.clone(),
            PasskeyEnrollmentPage {
                url: spec.url.clone(),
                start: spec.start.clone(),
                success: spec.success.clone(),
                failure: spec.failure.clone(),
                timeout: timeout_of(spec.timeout_seconds),
            },
        )));
    }
    if let (Some(browser), Some(spec)) = (&browser, &totp_page) {
        inputs.totp_label = spec.label.clone();
        inputs.totp_setup = Some(Arc::new(CdpTotpSetup::new(
            browser.clone(),
            TotpSetupPage {
                origin: spec.origin.clone(),
                url: spec.url.clone(),
                otpauth_uri: spec.otpauth_uri.clone(),
                setup_key: spec.setup_key.clone(),
                code_input: spec.code_input.clone(),
                submit: spec.submit.clone(),
                success: spec.success.clone(),
                failure: spec.failure.clone(),
                timeout: timeout_of(spec.timeout_seconds),
            },
        )));
    }

    if let (true, Some(user_data_dir)) = (mints_token, user_data_dir) {
        let settings = CdpMintSettings {
            consent_url: args.consent_url.clone(),
            probe_url: args.probe_url.clone(),
            browser_bin: args.browser.as_ref().map(|p| p.display().to_string()),
            headless: args.headless,
            page_timeout: None,
            ..CdpMintSettings::default()
        };
        inputs.token_minter = Some(Arc::new(CdpSetupTokenMinter::new(
            user_data_dir,
            settings,
            browser.clone(),
        )));
    }

    let result =
        complete_login_enrollment(credentials_config, &dir, &args.request_id, &inputs).await;
    // The ceremonies hold clones of the browser; drop them so the close below
    // is the last reference.
    drop(inputs);
    if let Some(browser) = browser {
        let _ = tokio::task::spawn_blocking(move || browser.close()).await;
    }
    let outcome = result.map_err(|e| {
        anyhow!(
            "enrollment of login request {} failed: {e}; the remaining enrollment is kept, so \
             the command can be run again",
            args.request_id
        )
    })?;
    print_outcome(&outcome, args.json)
}

fn print_outcome(outcome: &EnrollmentOutcome, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(outcome)?);
        return Ok(());
    }
    println!(
        "Enrolled {} for account {} ({}):",
        if outcome.enrolled.len() == 1 {
            "1 credential".to_string()
        } else {
            format!("{} credentials", outcome.enrolled.len())
        },
        outcome.account,
        outcome.provider
    );
    for factor in &outcome.enrolled {
        match factor {
            EnrolledFactor::Passkey {
                label,
                credential_id_b64,
                ..
            } => println!(
                "  passkey  {label}  (credential {credential_id_b64}), sealed in the vault"
            ),
            EnrolledFactor::Totp {
                label, confirmed, ..
            } => println!(
                "  totp     {label}, sealed in the vault{}",
                if *confirmed {
                    " and confirmed by the provider"
                } else {
                    " (setup key; not confirmed by the provider)"
                }
            ),
            EnrolledFactor::EmailChannel { mailbox } => println!(
                "  email    login mailbox on {}: {}\n           forward the provider's sign-in \
                 mail to this address (shown once)",
                mailbox.server,
                mailbox.address.as_str()
            ),
            EnrolledFactor::IssuedToken { .. } => println!("  token    long-lived token stored"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn page_contract_parses_and_rejects_unknown_fields() {
        let pages: EnrollmentPages = serde_json::from_str(
            r#"{ "passkey": { "rp_id": "provider.example", "origin": "https://provider.example",
                 "url": "https://provider.example/security", "success": "[data-ok]" } }"#,
        )
        .expect("parse");
        let passkey = pages.passkey.expect("passkey");
        assert_eq!(passkey.rp_id, "provider.example");
        assert_eq!(timeout_of(passkey.timeout_seconds), DEFAULT_STEP_TIMEOUT);
        assert!(
            serde_json::from_str::<EnrollmentPages>(r#"{ "passkeys": {} }"#).is_err(),
            "a misspelt member is an error, not an ignored page"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn intent_profiles_resolve_paths_and_refuse_nested_names() {
        // Absolute on this platform: a rooted `/x` is relative to the current
        // drive on Windows, so it is spelled `C:/x` there
        // (`ah_test_paths::platform_absolute`).
        let absolute = ah_test_paths::platform_absolute("/profiles.example/claude-work");
        assert_eq!(
            resolve_intent_profile(&absolute).unwrap(),
            PathBuf::from(&absolute)
        );
        let home = dirs::home_dir().expect("home");
        assert_eq!(
            resolve_intent_profile("~/.local/share/agent-browser-profiles/claude").unwrap(),
            home.join(".local/share/agent-browser-profiles/claude")
        );
        assert!(resolve_intent_profile("").is_err());
        assert!(resolve_intent_profile("a/../b").is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_profile_without_chromium_data_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        assert!(chromium_user_data_dir(dir.path()).is_err());
        std::fs::create_dir_all(dir.path().join("browsers/chromium")).unwrap();
        assert_eq!(
            chromium_user_data_dir(dir.path()).unwrap(),
            dir.path().join("browsers/chromium")
        );
    }
}
