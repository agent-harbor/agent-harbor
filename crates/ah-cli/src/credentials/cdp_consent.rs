// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI glue for the CDP-attached consent mint (Credential-Automation M20, CM3;
//! spec `specs/Credential-Minting-and-Sync.md` § "CDP-Attached Consent Mint
//! (CM3)").
//!
//! The browser-driving algorithm is the open library module
//! [`ah_credentials::cdp_mint`]; this module resolves what the CLI knows and the
//! library must not: which profile to attach to (a managed Agent Browser
//! Profile, locked for the run, or a Chromium user-data directory), which
//! browser executable to start, and the consent and probe addresses.
//!
//! One call mints for exactly one profile: it takes that profile's lock, starts
//! one browser on that profile's user-data directory only, and ends the browser
//! before returning. Callers that mint for several profiles (the import's
//! `--mint-tokens`) therefore run them strictly one after another, with no
//! state shared between profiles.

use std::path::{Path, PathBuf};

use agent_browser_profiles::{load_profile, resolve_profile_dir};
use ah_credentials::cdp_mint::{
    BrowserLaunch, ConsentRequest, DEFAULT_PROBE_BASE_URL, OrgFingerprint, SecretToken,
    mint_via_cdp, probe_organization,
};
use anyhow::{Context, Result, anyhow, bail};
use url::Url;

use crate::browser_profile_lock::{
    PROFILE_LOCK_FILE, ProfileLockError, ReservedProfileLock, try_acquire_profile_lock,
};

/// Environment variable holding extra browser flags (shell-quoted), for
/// containers that need `--no-sandbox` and for diagnostics.
pub(crate) const BROWSER_ARGS_ENV: &str = "AH_MINT_BROWSER_ARGS";

/// Flags shared by `mint` (CDP mode) and `import --from-browser --mint-tokens`.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct CdpMintSettings {
    /// The provider's CLI-token consent page to drive. Required for a CDP
    /// mint: no real provider's page is built in until it is live-verified.
    #[arg(long, env = "AH_MINT_CONSENT_URL", value_name = "URL")]
    pub consent_url: Option<String>,
    /// Base URL of the 1-token inference probe that names the token's
    /// organization (`https`, or `http` on loopback). Default:
    /// `https://api.anthropic.com`.
    #[arg(long, env = "AH_MINT_PROBE_BASE_URL", value_name = "URL")]
    pub probe_url: Option<String>,
    /// Chromium-family executable to attach to (default: the first of Chrome,
    /// Chromium, Brave on PATH).
    #[arg(long, value_name = "PATH")]
    pub browser_bin: Option<String>,
    /// Run the attached browser without a window. By default the window is
    /// visible so a provider step-up can be completed.
    #[arg(long)]
    pub headless: bool,
    /// Seconds the consent page may take to reach a recognised state, and the
    /// issued token to appear after the approval (default: 30 each).
    #[arg(long, value_name = "SECS")]
    pub page_timeout: Option<u64>,
    /// Who approves a Claude full login's consent page (`--full-login`,
    /// `relogin`, `materialize --relogin`): `person` (default) hands the
    /// recognised page to whoever watches the browser window and waits for
    /// their click, because claude.ai's Authorize requires an hCaptcha
    /// attestation that automation does not get; `click` has the driver click
    /// it (the simulated provider of the tests).
    #[arg(long, value_enum, env = "AH_CLAUDE_CONSENT_BY", default_value_t = ConsentBy::Person)]
    pub consent_by: ConsentBy,
    /// Minutes a person has to click Authorize (default 10).
    #[arg(long, value_name = "MINUTES")]
    pub consent_wait_minutes: Option<u64>,
}

/// Who approves a Claude full login's consent page ([`CdpMintSettings::consent_by`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum ConsentBy {
    /// A person, in the visible browser window.
    #[default]
    Person,
    /// The driver, with trusted input.
    Click,
}

/// The default time a person has to click Authorize.
const DEFAULT_CONSENT_WAIT_MINUTES: u64 = 10;

/// The consent approver of a Claude full login with these settings, in the
/// window of the browser profile `profile`. With `sign_in`, a sign-in page on
/// the way to consent is handed to the person too (the mint); without, it
/// ends the mint so a re-login signs in by email (the re-login). A person is
/// told on stderr which window to use and what to do; no account, address or
/// token is printed.
pub(crate) fn full_login_approver(
    settings: &CdpMintSettings,
    profile: &str,
    sign_in: bool,
) -> Result<ah_credentials::claude_full_login::ConsentApprover> {
    use ah_credentials::claude_full_login::{ConsentApprover, HandoffStep};
    match settings.consent_by {
        ConsentBy::Click => Ok(ConsentApprover::Click),
        ConsentBy::Person => {
            if settings.headless {
                bail!(
                    "--headless cannot be combined with --consent-by person: a person approves \
                     the consent page in the browser window"
                );
            }
            let minutes = settings.consent_wait_minutes.unwrap_or(DEFAULT_CONSENT_WAIT_MINUTES);
            if minutes == 0 {
                bail!("--consent-wait-minutes must be at least 1");
            }
            let profile = profile.to_string();
            Ok(ConsentApprover::Person {
                wait: std::time::Duration::from_secs(minutes.saturating_mul(60)),
                sign_in,
                notify: std::sync::Arc::new(move |handoff| {
                    use std::io::Write as _;
                    let minutes = handoff.wait.as_secs().div_ceil(60);
                    let text = match handoff.step {
                        HandoffStep::SignIn => format!(
                            "ACTION NEEDED: Claude asks this browser profile to sign in before \
                             it shows the login's consent. In the browser window of profile \
                             '{profile}' ({}), sign in as the account you mean (Continue with \
                             email, then open the emailed link and choose \"Sign in here \
                             instead\") within {minutes} minutes; the window then returns to \
                             the consent page.",
                            handoff.origin
                        ),
                        HandoffStep::Consent => format!(
                            "ACTION NEEDED: Claude asks a person to approve this login. In the \
                             browser window of profile '{profile}' ({}), check that the page \
                             says \"Logged in as\" the account you mean, then click Authorize \
                             within {minutes} minutes. Agent Harbor does not click it: the page \
                             requires a human check.",
                            handoff.origin
                        ),
                    };
                    let _ = writeln!(std::io::stderr().lock(), "{text}");
                }),
            })
        }
    }
}

/// Which signed-in profile to attach to.
#[derive(Debug, Clone)]
pub enum ProfileSource {
    /// A managed Agent Browser Profile, by name.
    Managed(String),
    /// A Chromium-family user-data directory.
    Dir(PathBuf),
}

/// The profile for the duration of one mint: its browser directory and the
/// lock that keeps every other Agent Harbor tool off it.
pub(crate) struct OpenProfile {
    pub(crate) user_data_dir: PathBuf,
    _lock: Option<ReservedProfileLock>,
}

pub(crate) fn open_profile(source: &ProfileSource) -> Result<OpenProfile> {
    match source {
        ProfileSource::Managed(name) => {
            let dir = resolve_profile_dir(Some(name))
                .with_context(|| format!("resolve the browser profile '{name}'"))?;
            load_profile(&dir).map_err(|_| {
                anyhow!("browser profile '{name}' does not exist; import it first with `ah credentials import --from-browser`")
            })?;
            let lock = try_acquire_profile_lock(
                &dir.join(PROFILE_LOCK_FILE),
                &format!("cdp-mint-{}", uuid::Uuid::new_v4().simple()),
                name,
            )
            .map_err(|error| match error {
                ProfileLockError::Held(holder) => anyhow!(
                    "browser profile '{name}' is in use ({}); close it (`ah browser kill {}`) \
                     and run the mint again",
                    holder.instance_id,
                    holder.instance_id
                ),
                ProfileLockError::Io(error) => error,
            })?;
            let user_data_dir = crate::browser_engine::managed_chromium_user_data_dir(&dir)?;
            Ok(OpenProfile {
                user_data_dir,
                _lock: Some(lock),
            })
        }
        ProfileSource::Dir(dir) => {
            if !dir.is_dir() {
                bail!("--profile-dir {} is not a directory", dir.display());
            }
            // Chromium owns a user-data directory through `SingletonLock` (a
            // dangling symlink on Unix, so `symlink_metadata`, not `exists`).
            // A second browser on it would hand the URL to the running one and
            // exit; refuse rather than share the profile.
            if dir.join("SingletonLock").symlink_metadata().is_ok() {
                bail!(
                    "{} is in use by a running browser; close that browser and run the mint again",
                    dir.display()
                );
            }
            Ok(OpenProfile {
                user_data_dir: std::fs::canonicalize(dir)
                    .with_context(|| format!("resolve {}", dir.display()))?,
                _lock: None,
            })
        }
    }
}

/// The browser executable: `--browser-bin`, else the first Chromium-family
/// browser on `PATH`.
pub(crate) fn browser_executable(requested: Option<&str>) -> Result<PathBuf> {
    if let Some(requested) = requested {
        let path = Path::new(requested);
        return if path.components().count() > 1 {
            if path.is_file() {
                Ok(path.to_path_buf())
            } else {
                bail!("--browser-bin {requested} does not exist")
            }
        } else {
            which::which(requested).map_err(|_| anyhow!("--browser-bin {requested} is not on PATH"))
        };
    }
    let candidate = crate::browser_profiles::commands::find_chromium_binary();
    which::which(&candidate).map_err(|_| {
        anyhow!(
            "no Chromium-family browser was found (Google Chrome, Chromium or Brave); install \
             one or pass --browser-bin"
        )
    })
}

/// The launch of `executable` on `profile` with `settings`' window mode and
/// the extra flags of [`BROWSER_ARGS_ENV`].
pub(crate) fn browser_launch(
    settings: &CdpMintSettings,
    executable: PathBuf,
    profile: &OpenProfile,
) -> Result<BrowserLaunch> {
    let mut launch = BrowserLaunch::new(executable, profile.user_data_dir.clone());
    launch.headless = settings.headless;
    launch.extra_args = match std::env::var(BROWSER_ARGS_ENV) {
        Ok(value) => shell_words::split(&value).with_context(|| {
            format!("{BROWSER_ARGS_ENV} is not a valid shell-quoted argument list")
        })?,
        Err(_) => Vec::new(),
    };
    Ok(launch)
}

pub(crate) fn parse_http_url(label: &str, value: &str) -> Result<Url> {
    let url = Url::parse(value).with_context(|| format!("{label} is not a valid URL"))?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("{label} must be an http or https URL");
    }
    if url.host().is_none() {
        bail!("{label} has no host");
    }
    Ok(url)
}

/// A freshly issued, probed token and the fingerprint of its organization.
pub struct CdpMinted {
    /// The token (redacted `Debug`).
    pub token: SecretToken,
    /// Fingerprint of the organization the probe named.
    pub organization: OrgFingerprint,
}

/// Mint a Claude token in `source`'s signed-in profile: attach, drive the
/// consent, then probe the token. Nothing is stored here.
///
/// Every failure message is complete and ends with the manual-paste fallback
/// when the cause is the page or the token rather than local setup.
pub async fn mint_in_profile(
    source: &ProfileSource,
    settings: &CdpMintSettings,
) -> Result<CdpMinted> {
    let consent_url = settings.consent_url.as_deref().ok_or_else(|| {
        anyhow!(
            "no consent page is configured: pass --consent-url (env AH_MINT_CONSENT_URL). No real \
             provider's consent page is built in until it has been verified live. {}",
            ah_credentials::cdp_mint::MANUAL_FALLBACK_HINT
        )
    })?;
    let consent_url = parse_http_url("--consent-url", consent_url)?;
    let probe_base = parse_http_url(
        "--probe-url",
        settings.probe_url.as_deref().unwrap_or(DEFAULT_PROBE_BASE_URL),
    )?;
    let executable = browser_executable(settings.browser_bin.as_deref())?;
    let profile = open_profile(source)?;
    let launch = browser_launch(settings, executable, &profile)?;

    let mut request = ConsentRequest::new(consent_url);
    if let Some(secs) = settings.page_timeout {
        request.page_timeout = std::time::Duration::from_secs(secs);
        request.token_timeout = std::time::Duration::from_secs(secs);
    }
    let token = mint_via_cdp(&launch, &request).await.map_err(|e| anyhow!(e.user_message()))?;
    // The browser has been ended by now; release the profile before the probe
    // so a slow API cannot hold it.
    drop(profile);
    let organization = probe_organization(&probe_base, &token)
        .await
        .map_err(|e| anyhow!(e.user_message()))?;
    Ok(CdpMinted {
        token,
        organization,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn urls_must_be_http_with_a_host() {
        assert!(parse_http_url("x", "https://claude.example.test/consent").is_ok());
        assert!(parse_http_url("x", "http://127.0.0.1:8080/c").is_ok());
        assert!(parse_http_url("x", "file:///etc/passwd").is_err());
        assert!(parse_http_url("x", "javascript:alert(1)").is_err());
        assert!(parse_http_url("x", "not a url").is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn profile_dir_in_use_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("host-123", dir.path().join("SingletonLock")).unwrap();
        #[cfg(not(unix))]
        std::fs::write(dir.path().join("SingletonLock"), "").unwrap();
        let err = open_profile(&ProfileSource::Dir(dir.path().to_path_buf())).err().unwrap();
        assert!(format!("{err}").contains("in use"), "{err}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn missing_profile_dir_is_refused() {
        let err = open_profile(&ProfileSource::Dir(PathBuf::from(
            "/nonexistent/ah-profile",
        )))
        .err()
        .unwrap();
        assert!(format!("{err}").contains("not a directory"), "{err}");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn mint_without_consent_url_fails_closed_with_the_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let err = mint_in_profile(
            &ProfileSource::Dir(dir.path().to_path_buf()),
            &CdpMintSettings::default(),
        )
        .await
        .err()
        .unwrap();
        let text = format!("{err}");
        assert!(text.contains("--consent-url"), "{text}");
        assert!(text.contains("--token-stdin"), "{text}");
    }
}
