// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials mint` — mint a provider credential through the provider's own
//! login, store it as a registry account, and seal it in the vault (CM1, G7/G8).
//!
//! Every provider brings its own browser/OAuth handling, so AH never drives a
//! browser itself; it orchestrates the provider CLI and captures the result:
//!
//! - **claude** — `claude setup-token` → the ~1-year `CLAUDE_CODE_OAUTH_TOKEN`,
//!   stored as a shared `LongLivedIssuedToken`;
//! - **codex** — `codex login` with `HOME`/`CODEX_HOME` pointed at a fresh
//!   temporary directory → the resulting `auth.json`;
//! - **gemini** — the Gemini CLI's "Login with Google" in a fresh temporary
//!   `HOME` → `oauth_creds.json` (+ `google_accounts.json`, `settings.json`).
//!
//! The isolated homes are the existing `ah credentials add` acquisition
//! pipeline, so the user's real `~/.codex` / `~/.gemini` profile is untouched.
//! `--from-stdin` / `--from-file` take an already-minted credential instead
//! (the deterministic path). The credential becomes a registry account
//! (`accounts.toml` + `keys/{account}/{agent}.{json,enc}`) that `ah credentials
//! list` and `ah agent start --account` read, and — when this device has a vault
//! — is sealed via [`vault_bridge`] so `ah credentials push` carries it to other
//! machines. See `specs/Credential-Minting-and-Sync.md`.
//!
//! Output discipline (`specs/Logging-Guidelines.md`, "CLI User Interface
//! Output"): everything this command shows the user is UI, not logging, so it is
//! written through explicit `stdout`/`stderr` handles rather than the
//! `print!`-family macros the workspace `clippy.toml` disallows. stdout carries
//! the command's result (and the tee of `claude setup-token`'s own stdout);
//! prompts and progress go to stderr. Write failures are propagated instead of
//! panicking the way `println!` does on a closed pipe.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ah_agents::{AcquisitionOptions, codex::CodexAgent, gemini::GeminiAgent, run_acquisition};
use ah_credentials::storage::{load_registry, save_registry, write_account_credentials};
use ah_credentials::validation::validate_account_name;
use ah_credentials::vault_account::MintedBy;
use ah_credentials::{
    Account, AccountStatus, AgentSoftware, CapturedCredential, CredentialKind, CredentialsConfig,
    setup_token_credential_json,
};
use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde_json::Value;

use crate::credentials::cdp_consent::{CdpMintSettings, ProfileSource, mint_in_profile};
use crate::credentials::vault_bridge;

/// Approximate lifetime stamped on a freshly minted Claude setup-token (the real
/// expiry is embedded in the token; this metadata just drives refresh urgency).
const CLAUDE_SETUP_TOKEN_APPROX_DAYS: i64 = 365;

/// Copy `reader` line-by-line to `out` (so the user sees the provider CLI's
/// consent URL / instructions as they arrive, with any token replaced by
/// [`TOKEN_PLACEHOLDER`]) while also returning everything
/// read, `\n`-joined, for token extraction.
fn tee_lines(reader: impl BufRead, out: &mut impl Write) -> Result<String> {
    let mut captured = String::new();
    for line in reader.lines() {
        let line = line?;
        writeln!(out, "{}", redact_tokens(&line))?;
        captured.push_str(&line);
        captured.push('\n');
    }
    Ok(captured)
}

/// Write the command's result — which account now holds the minted credential
/// and where its registry key file lives — to `out` (stdout in production).
fn write_mint_summary(
    out: &mut impl Write,
    provider: MintProvider,
    account: &str,
    key_path: &Path,
) -> Result<()> {
    writeln!(
        out,
        "✓ Minted a {} credential into account '{account}' ({})",
        provider.display_name(),
        key_path.display()
    )?;
    writeln!(
        out,
        "  Use it with `ah agent start --agent {} --account {account}`; sync it to other \
         machines with `ah credentials push --server <name>`.",
        provider.agent().cli_arg()
    )?;
    Ok(())
}

/// Best-effort extraction of an Anthropic token (`sk-ant-…`) from captured CLI
/// output. Returns the longest plausible match (tokens are long; stray `sk-ant-`
/// mentions in prose are short). `None` when nothing token-shaped is found.
fn extract_anthropic_token(output: &str) -> Option<String> {
    const NEEDLE: &str = "sk-ant-";
    let mut best: Option<String> = None;
    let mut search_from = 0usize;
    while let Some(rel) = output[search_from..].find(NEEDLE) {
        let start = search_from + rel;
        let tok: String = output[start..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if tok.len() >= 20 && best.as_ref().map(|b| tok.len() > b.len()).unwrap_or(true) {
            best = Some(tok.clone());
        }
        search_from = start + NEEDLE.len();
    }
    best
}

/// Run `claude setup-token` interactively, teeing its stdout so the user sees the
/// consent URL / instructions while we also capture the minted token. stdin and
/// stderr are inherited so the interactive flow works normally.
fn run_claude_setup_token(
    claude_bin: &str,
    browser_cmd: Option<&str>,
    ui_to_stderr: bool,
) -> Result<String> {
    let mut command = Command::new(claude_bin);
    if let Some(browser) = browser_cmd {
        command.env("BROWSER", browser);
    }
    let mut child = command
        .arg("setup-token")
        .stdin(Stdio::inherit())
        .stderr(Stdio::inherit())
        .stdout(Stdio::piped())
        .spawn()
        .with_context(|| {
            format!(
                "failed to launch `{claude_bin} setup-token` (is Claude Code installed and on PATH? \
                 override with --claude-bin)"
            )
        })?;

    let captured = match child.stdout.take() {
        // Rust's stdout is line-buffered, so each teed line reaches the user
        // immediately — the consent URL must be visible while the CLI waits.
        Some(stdout) if ui_to_stderr => {
            tee_lines(BufReader::new(stdout), &mut std::io::stderr().lock())?
        }
        Some(stdout) => tee_lines(BufReader::new(stdout), &mut std::io::stdout().lock())?,
        None => String::new(),
    };
    let status = child.wait().context("waiting for `claude setup-token`")?;
    if !status.success() {
        if setup_token_was_cancelled(&status) {
            bail!(
                "`claude setup-token` was cancelled ({status}); no token was minted and nothing \
                 was stored"
            );
        }
        bail!("`claude setup-token` exited with {status}; nothing was stored");
    }
    Ok(captured)
}

/// Whether `status` is the ending of an interrupted run (Ctrl-C: exit status
/// 130 from a shell-style wrapper, or SIGINT/SIGTERM) rather than a failure of
/// the command itself.
fn setup_token_was_cancelled(status: &std::process::ExitStatus) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        if matches!(status.signal(), Some(2 | 15)) {
            return true;
        }
    }
    matches!(status.code(), Some(130 | 143))
}

/// What replaces a token in text shown to the user.
const TOKEN_PLACEHOLDER: &str = "<token captured, not shown>";

/// `line` with every Anthropic token (`sk-ant-…`) replaced, so the teed output
/// of `claude setup-token` shows the consent URL and instructions but never
/// the minted secret (the captured copy keeps it for storage).
fn redact_tokens(line: &str) -> String {
    const NEEDLE: &str = "sk-ant-";
    let mut shown = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(start) = rest.find(NEEDLE) {
        shown.push_str(&rest[..start]);
        let token_len = rest[start..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .map(char::len_utf8)
            .sum::<usize>();
        shown.push_str(TOKEN_PLACEHOLDER);
        rest = &rest[start + token_len..];
    }
    shown.push_str(rest);
    shown
}

/// The providers `ah credentials mint` can mint for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MintProvider {
    /// Claude Code: a ~1-year `CLAUDE_CODE_OAUTH_TOKEN` via `claude setup-token`.
    Claude,
    /// Codex: a ChatGPT-subscription `auth.json` via `codex login`.
    Codex,
    /// Gemini CLI: Google OAuth files via the CLI's own "Login with Google".
    Gemini,
}

impl MintProvider {
    /// Parse the `--provider` value (case-insensitive).
    pub fn parse(provider: &str) -> Result<Self> {
        match provider.to_ascii_lowercase().as_str() {
            "claude" => Ok(Self::Claude),
            "codex" | "chatgpt" | "openai" => Ok(Self::Codex),
            "gemini" | "google" => Ok(Self::Gemini),
            // Muse Code has no long-lived token to mint: its credentials are
            // a Meta API key or Muse's own Meta-account login
            // (`specs/Credential-Automation.md` CRED-AREQ14).
            "muse" | "muse-code" | "meta" => bail!(
                "`ah credentials mint` does not mint Muse Code credentials: store a Meta API key \
                 with `ah credentials add muse NAME` (read from stdin), or import Muse's \
                 Meta-account login with `ah credentials import muse NAME`"
            ),
            other => bail!(
                "`ah credentials mint` supports --provider claude, codex or gemini (got '{other}')"
            ),
        }
    }

    /// The registry agent this provider's credential is stored for.
    pub fn agent(self) -> AgentSoftware {
        match self {
            Self::Claude => AgentSoftware::Claude,
            Self::Codex => AgentSoftware::Codex,
            Self::Gemini => AgentSoftware::Gemini,
        }
    }

    fn display_name(self) -> &'static str {
        match self {
            Self::Claude => "Claude setup-token",
            Self::Codex => "Codex (ChatGPT)",
            Self::Gemini => "Gemini (Google OAuth)",
        }
    }
}

/// Parsed `ah credentials mint` arguments.
#[derive(Debug, Clone)]
pub struct MintArgs {
    /// `claude`, `codex` or `gemini`.
    pub provider: String,
    /// Account name to store the credential under.
    pub account: String,
    /// Vault passphrase (flag → `AH_VAULT_PASSPHRASE` → prompt on a terminal).
    pub vault_passphrase: Option<String>,
    /// Claude Code binary for `claude setup-token`.
    pub claude_bin: String,
    /// Read the credential from stdin instead of running the provider login.
    pub from_stdin: bool,
    /// Read the credential from this file (or, for codex/gemini, directory).
    pub from_file: Option<PathBuf>,
    /// Rejected by [`run_mint`]: a mint's encrypted copy is the `ah-vault`
    /// object, never the legacy passphrase-only `.enc` envelope (see
    /// [`ENCRYPTED_MINT_REFUSAL`]). Kept on the struct so the CLI flag can
    /// answer with the remedy instead of a bare "unknown flag".
    pub encrypted: bool,
    /// Browser command handed to the provider login as `$BROWSER`.
    pub browser_cmd: Option<String>,
    /// Mint by attaching to a signed-in browser profile over CDP and driving
    /// the provider's consent page (CM3) instead of running the provider CLI.
    pub cdp: Option<CdpMintRequest>,
    /// With `cdp`: mint Claude Code's full claude.ai login (CLD-M1) instead
    /// of a setup token, and hold it on this device.
    pub full_login: Option<FullLoginMint>,
    /// Into an existing account whose identity, or the new login's, is not
    /// read from claims: the operator's assertion without a terminal
    /// (decision Q82 rule 3).
    pub same_account: bool,
    /// Sign in with Codex's device-code flow ([`crate::credentials::device_code`],
    /// decision Q85 path 2).
    pub device_code: bool,
    /// Write the teed provider output and the result summary to stderr
    /// instead of stdout, for a caller whose own stdout is a machine-readable
    /// object (`ah accounts add --json`).
    pub ui_to_stderr: bool,
}

impl MintArgs {
    /// The arguments of a Claude setup-token mint through `claude_bin` into
    /// `account`: the provider CLI is run (no stdin, file or CDP source), and
    /// the legacy-envelope, device-code and same-account options are off.
    pub fn claude_setup_token(account: &str, claude_bin: &str, ui_to_stderr: bool) -> Self {
        Self {
            provider: "claude".to_string(),
            account: account.to_string(),
            vault_passphrase: None,
            claude_bin: claude_bin.to_string(),
            from_stdin: false,
            from_file: None,
            encrypted: false,
            browser_cmd: None,
            cdp: None,
            full_login: None,
            same_account: false,
            device_code: false,
            ui_to_stderr,
        }
    }
}

/// The profile and settings of a CDP-attached mint.
#[derive(Debug, Clone)]
pub struct CdpMintRequest {
    /// The signed-in profile to attach to.
    pub source: ProfileSource,
    /// Consent page, probe, browser and window settings.
    pub settings: CdpMintSettings,
}

/// The provider endpoints of a full-login mint (`--full-login`). Each is
/// `https`, or `http` on a loopback address; the defaults are Claude Code's.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct FullLoginSettings {
    /// The authorize page (default `https://claude.com/cai/oauth/authorize`).
    #[arg(long, env = "AH_CLAUDE_OAUTH_AUTHORIZE_URL", value_name = "URL")]
    pub authorize_url: Option<String>,
    /// The second origin the consent page may be served from: the authorize
    /// endpoint redirects there (default `https://claude.ai`; with an
    /// overridden authorize page, that page's own origin).
    #[arg(long, env = "AH_CLAUDE_AI_ORIGIN", value_name = "URL")]
    pub claude_ai_origin: Option<String>,
    /// The token endpoint (default `https://platform.claude.com/v1/oauth/token`);
    /// the held refresh uses the same host.
    #[arg(long, env = "AH_CLAUDE_OAUTH_TOKEN_URL", value_name = "URL")]
    pub token_url: Option<String>,
    /// The profile endpoint (default `https://api.anthropic.com/api/oauth/profile`).
    #[arg(long, env = "AH_CLAUDE_OAUTH_PROFILE_URL", value_name = "URL")]
    pub profile_url: Option<String>,
}

/// What a full-login mint asks for.
#[derive(Debug, Clone, Default)]
pub struct FullLoginMint {
    /// The account the login must belong to (at least 12 hex characters of
    /// the SHA-256 of its account uuid).
    pub expect_account_fingerprint: Option<String>,
    /// The provider endpoints.
    pub endpoints: FullLoginSettings,
}

/// How long an interactive codex/gemini login may take before it is abandoned.
const INTERACTIVE_LOGIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// `ah credentials mint` entry point.
///
/// Every provider ends the same way: the credential becomes a registry account
/// (`accounts.toml` + `keys/{account}/{agent}.{json,enc}`, so `ah credentials
/// list` and `ah agent start --account` see it) and, when this device has a
/// vault, is sealed into it so `ah credentials push` carries it to other
/// machines, unless it is a rotating login (`codex login`), which stays on
/// this device only, or, on the LLM proxy's own store, is taken into its
/// custody (decision Q59 of `specs/Remote-LLM-Proxy.md`). Re-minting into an
/// existing account replaces its credential — that
/// is the recovery action for an expired or revoked token.
pub async fn run_mint(config: &CredentialsConfig, args: MintArgs) -> Result<()> {
    let provider = MintProvider::parse(&args.provider)?;
    if args.cdp.is_some() {
        if provider != MintProvider::Claude {
            bail!(
                "the CDP-attached consent mint (--browser-profile / --profile-dir) supports --provider claude only"
            );
        }
        if args.from_stdin || args.from_file.is_some() {
            bail!(
                "--browser-profile / --profile-dir drive the consent page; they cannot be combined with --from-stdin or --from-file"
            );
        }
    }
    if args.from_stdin && args.from_file.is_some() {
        bail!("--from-stdin and --from-file are mutually exclusive");
    }
    validate_account_name(&args.account)
        .map_err(|e| anyhow::anyhow!("invalid account name '{}': {e}", args.account))?;
    if let Some(full) = &args.full_login {
        return run_full_login_mint(config, &args, provider, full).await;
    }

    // The registry entry is never encrypted by a mint (the vault object is the
    // encrypted copy), so refuse the legacy envelope up front, before a browser
    // is driven or a token is spent, and the same for an account that already
    // holds one.
    if args.encrypted {
        bail!("{ENCRYPTED_MINT_REFUSAL}");
    }
    if args.device_code {
        if provider != MintProvider::Codex {
            bail!(
                "{}: --device-code signs in with Codex's device-code flow, which {} does not \
                 offer; sign in with the browser flow instead (`ah credentials mint --provider \
                 {}`)",
                crate::credentials::device_code::DEVICE_CODE_UNAVAILABLE,
                provider.agent().cli_arg(),
                provider.agent().cli_arg()
            );
        }
        if args.from_stdin || args.from_file.is_some() || args.cdp.is_some() {
            bail!(
                "--device-code runs a sign-in; it cannot be combined with --from-stdin, \
                 --from-file, --browser-profile or --profile-dir"
            );
        }
    }
    refuse_legacy_encrypted_account(config, provider, &args.account).await?;
    let vault_passphrase = args.vault_passphrase.clone();
    // How the credential comes to be (Q83): a login read from a file or
    // stdin is one Agent Harbor did not see signed in, recorded as an import.
    let minted_by = if args.device_code {
        MintedBy::DeviceCode
    } else if args.from_stdin || args.from_file.is_some() {
        MintedBy::Import
    } else {
        MintedBy::SignIn
    };
    // An account the vault already lists gets a credential of this device
    // (decision Q85); one this device already holds is re-minted in place.
    let target = crate::credentials::vault_accounts::mint_target(
        config,
        &args.account,
        provider.agent(),
        vault_passphrase.clone(),
    )
    .await?;

    let credential = match provider {
        MintProvider::Claude => mint_claude_setup_token(&args).await?,
        MintProvider::Codex if args.device_code => {
            // The handle, not a lock guard: a `StderrLock` is not `Send`, and it
            // would be held across this await, which the onboarding backend's
            // `Send` futures cannot accept.
            crate::credentials::device_code::sign_in(&mut std::io::stderr()).await?
        }
        MintProvider::Codex | MintProvider::Gemini => {
            mint_via_provider_login(config, provider, &args).await?
        }
    };

    match &target {
        crate::credentials::vault_accounts::MintTarget::Existing(existing) => {
            return crate::credentials::commands::store_in_existing(
                config,
                existing,
                credential,
                minted_by,
                args.same_account,
                vault_passphrase,
                false,
                "minted",
                ah_credentials::vault_account::HolderServes::Device,
            )
            .await;
        }
        crate::credentials::vault_accounts::MintTarget::HeldHere => {
            refuse_identity_change(config, provider, &args.account, &credential).await?;
            crate::credentials::vault_accounts::refuse_copy_of_another_credential(
                config,
                &args.account,
                provider.agent(),
                &credential,
                vault_passphrase.clone(),
            )
            .await?;
        }
        crate::credentials::vault_accounts::MintTarget::New => {
            // Decision Q82 rule 2: a sign-in to an account the vault records
            // under another name is minted there.
            crate::credentials::vault_accounts::refuse_new_account_of_existing_identity(
                config,
                &args.account,
                provider.agent(),
                &credential,
                vault_passphrase.clone(),
            )
            .await?;
        }
    }

    let (mut account, key_path) =
        store_minted_account(config, provider, &args.account, &credential, None).await?;
    if matches!(
        target,
        crate::credentials::vault_accounts::MintTarget::HeldHere
    ) {
        // A re-mint of the credential held here: the same credential, a new
        // token family (Q85, "Re-authentication").
        crate::credentials::vault_accounts::record_new_family_here(
            config,
            &account.name,
            account.agent,
            &credential,
        )
        .await?;
    }
    if matches!(target, crate::credentials::vault_accounts::MintTarget::New) {
        crate::credentials::vault_accounts::record_minted_in_registry(
            config,
            &account.name,
            account.agent,
            &credential,
            minted_by,
        )
        .await?;
        if let Some(recorded) = load_registry(config)
            .await
            .context("load the credential registry")?
            .find_account_by_name_and_agent(&account.name, &account.agent)
        {
            account = recorded.clone();
        }
    }

    // On the LLM proxy's own credential store a holdable login (a `codex
    // login` ChatGPT login) is taken into custody, as `add` and `import` take
    // it there (decision Q59): the proxy is its single holder, and its vault
    // object becomes a holder tombstone.
    if let Some(device) =
        crate::credentials::commands::proxy_store_device_for(config, account.agent)
    {
        if crate::credentials::custody::holdable_login(account.agent, &credential) {
            return crate::credentials::commands::finish_with_custody(
                config,
                account,
                credential,
                &device,
                vault_passphrase,
                "minted",
                false,
            )
            .await;
        }
    }

    let seal = vault_bridge::seal_after_store(
        config,
        &account.name,
        &account.agent,
        vault_passphrase.clone(),
        vault_passphrase.as_deref(),
    )
    .await;

    if args.ui_to_stderr {
        write_mint_summary(
            &mut std::io::stderr().lock(),
            provider,
            &account.name,
            &key_path,
        )?;
    } else {
        write_mint_summary(
            &mut std::io::stdout().lock(),
            provider,
            &account.name,
            &key_path,
        )?;
    }
    let mut err = std::io::stderr().lock();
    writeln!(err, "  {}", vault_bridge::seal_after_store_note(&seal))?;
    if seal == vault_bridge::SealAfterStore::NoVault {
        // Say what the fallback means: without a vault the launch file is the
        // only copy and it is not encrypted (the stronger store does not exist
        // yet), so the user can decide to create the vault now.
        writeln!(
            err,
            "  The token is held only in the registry launch file {} (permissions 0600, not \
             encrypted). `ah credentials init` creates the vault that seals it.",
            key_path.display()
        )?;
    }
    // A rotating login is kept on this device (`SealAfterStore::KeptLocal`,
    // decision Q59); the warning says why it must stay with one holder.
    let envelope = ah_credentials::RegistryVaultPayload::from_account(&account, credential, None);
    if envelope.is_rotating() {
        writeln!(
            err,
            "  Note: {}",
            vault_bridge::rotating_credential_warning(&vault_bridge::account_label(
                &account.name,
                &account.agent
            ))
        )?;
    }
    Ok(())
}

/// Claude: a setup-token from stdin, a file, the CDP consent mint, or
/// `claude setup-token`; the credential JSON of a shared `LongLivedIssuedToken`.
/// The one mint seam: `ah credentials mint`, `ah accounts add --method
/// setup-token` and `ah credentials reauth` of a setup token all call it, so
/// the mint has one implementation. Nothing is stored here, so a failure or a
/// cancellation leaves every account as it was.
pub(crate) async fn mint_claude_setup_token(args: &MintArgs) -> Result<Value> {
    let token = if let Some(cdp) = &args.cdp {
        writeln!(
            std::io::stderr(),
            "Attaching to the signed-in browser profile and approving the CLI-token consent \
             (no paste needed)…"
        )?;
        let minted = mint_in_profile(&cdp.source, &cdp.settings).await?;
        writeln!(
            std::io::stderr(),
            "  The token works (organization fingerprint {}).",
            minted.organization
        )?;
        minted.token.expose().to_string()
    } else if args.from_stdin {
        writeln!(
            std::io::stderr(),
            "Reading a pre-minted setup token from stdin…"
        )?;
        // The shared secret prompt (CRED-AREQ11): a token typed or pasted on
        // a terminal is not echoed; a piped one is read as one line.
        ah_secret_prompt::read_secret("Setup token: ", ah_secret_prompt::PipedPrompt::Hide)
            .context("read the setup token from stdin")?
            .trim()
            .to_string()
    } else if let Some(path) = &args.from_file {
        std::fs::read_to_string(path)
            .with_context(|| format!("read setup token from {}", path.display()))?
            .trim()
            .to_string()
    } else {
        let claude_bin = &args.claude_bin;
        writeln!(
            std::io::stderr(),
            "Minting a long-lived Claude setup-token via `{claude_bin} setup-token`.\n\
             Complete the consent in the browser it opens (your already-authenticated\n\
             session approves it). The token is then stored and sealed in the vault."
        )?;
        let output =
            run_claude_setup_token(claude_bin, args.browser_cmd.as_deref(), args.ui_to_stderr)?;
        match extract_anthropic_token(&output) {
            Some(t) => t,
            None => {
                // The CLI's output format changed or the token wasn't on stdout;
                // fall back to an explicit paste so we never silently fail.
                // The shared secret prompt (CRED-AREQ11): the pasted token
                // is not echoed.
                ah_secret_prompt::prompt_secret(
                    "Could not auto-detect the token in the output. Paste it here (not shown): ",
                )
                .context("read the pasted setup token")?
                .trim()
                .to_string()
            }
        }
    };
    if token.is_empty() {
        bail!("no Claude setup token was provided or captured");
    }

    Ok(claude_token_credential(token))
}

/// The registry credential JSON for a Claude setup-token (a shared
/// `LongLivedIssuedToken`), with the approximate expiry stamped.
pub(crate) fn claude_token_credential(token: String) -> Value {
    let expires_at = (Utc::now() + chrono::Duration::days(CLAUDE_SETUP_TOKEN_APPROX_DAYS))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let captured = CapturedCredential {
        provider: "claude".to_string(),
        access_token: token,
        expires_at: Some(expires_at),
        mint_count: None,
    };
    setup_token_credential_json(&captured)
}

/// Codex / Gemini: the provider's own login, run in an isolated temporary HOME
/// (`CODEX_HOME` / `~/.gemini` inside it) so the user's main profile is never
/// touched — or a deterministic `--from-stdin` / `--from-file` import.
async fn mint_via_provider_login(
    config: &CredentialsConfig,
    provider: MintProvider,
    args: &MintArgs,
) -> Result<Value> {
    let raw = if args.from_stdin {
        // The credential JSON holds the login's tokens. The shared secret
        // prompt (CRED-AREQ11): pasted on a terminal it is read without echo
        // up to end-of-input; a piped one is read whole.
        let buf = ah_secret_prompt::read_secret_to_end(
            &format!(
                "Paste the {} credential JSON, then press {} (not shown): ",
                provider.display_name(),
                ah_secret_prompt::END_OF_INPUT_KEY
            ),
            ah_secret_prompt::PipedPrompt::Hide,
        )
        .context("read the credential JSON from stdin")?;
        Some(
            serde_json::from_str::<Value>(buf.trim())
                .context("stdin must hold the provider's credential JSON")?,
        )
    } else if let Some(path) = &args.from_file {
        Some(read_provider_credential_path(provider, path)?)
    } else {
        None
    };
    let credential = match raw {
        Some(value) => normalize_provider_credential(provider, value)?,
        None => {
            let mut options = AcquisitionOptions::with_temp_root(config.temp_dir()?);
            options.timeout = INTERACTIVE_LOGIN_TIMEOUT;
            if let Some(browser) = &args.browser_cmd {
                options.env_overrides.push(("BROWSER".to_string(), browser.clone()));
            }
            // The handle, not a lock guard: the guard is not `Send`, and the
            // compiler keeps it live across the `run_acquisition` await.
            let mut err = std::io::stderr();
            let result = match provider {
                MintProvider::Codex => {
                    writeln!(
                        err,
                        "Running `codex login` in an isolated CODEX_HOME (your ~/.codex is not \
                         touched). Complete the ChatGPT sign-in in the browser it opens."
                    )?;
                    run_acquisition(&CodexAgent::new(), options).await
                }
                MintProvider::Gemini => {
                    writeln!(
                        err,
                        "Starting the Gemini CLI in an isolated HOME (your ~/.gemini is not \
                         touched). Choose \"Login with Google\", finish the browser consent, \
                         then type /quit to return here."
                    )?;
                    run_acquisition(&GeminiAgent::new(), options).await
                }
                MintProvider::Claude => unreachable!("claude mints via setup-token"),
            }
            .with_context(|| {
                format!(
                    "{} login did not produce credentials",
                    provider.display_name()
                )
            })?;
            normalize_provider_credential(provider, result.credentials)?
        }
    };
    Ok(credential)
}

/// Read a `--from-file` source. A directory is the provider's config home
/// (`CODEX_HOME`, or a `.gemini` directory); a file is the credential JSON.
fn read_provider_credential_path(provider: MintProvider, path: &Path) -> Result<Value> {
    let read_json = |p: &Path| -> Result<Value> {
        let text = std::fs::read_to_string(p).with_context(|| format!("read {}", p.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parse {} as JSON", p.display()))
    };
    if !path.is_dir() {
        return read_json(path);
    }
    match provider {
        MintProvider::Codex => read_json(&path.join("auth.json")),
        MintProvider::Gemini => {
            // Same file set `GeminiAgent::extract_credentials` captures.
            let mut map = serde_json::Map::new();
            for name in GEMINI_CREDENTIAL_FILES {
                let file = path.join(name);
                if file.is_file() {
                    map.insert(name.to_string(), read_json(&file)?);
                }
            }
            Ok(Value::Object(map))
        }
        MintProvider::Claude => bail!("--from-file for claude takes a token file, not a directory"),
    }
}

/// The Gemini CLI files that together make up a Google-OAuth login.
const GEMINI_CREDENTIAL_FILES: [&str; 3] =
    ["google_accounts.json", "oauth_creds.json", "settings.json"];

/// Validate a captured/imported provider credential and bring it into the
/// registry shape `ah credentials add/import` already produce for that agent.
fn normalize_provider_credential(provider: MintProvider, value: Value) -> Result<Value> {
    match provider {
        MintProvider::Codex => {
            let has_tokens = value
                .get("tokens")
                .and_then(|t| t.get("access_token").or_else(|| t.get("refresh_token")))
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            let has_api_key = value
                .get("OPENAI_API_KEY")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            if !has_tokens && !has_api_key {
                bail!(
                    "this does not look like a Codex auth.json (no tokens.access_token / \
                     tokens.refresh_token and no OPENAI_API_KEY)"
                );
            }
            Ok(value)
        }
        MintProvider::Gemini => {
            // Accept the multi-file map AH stores, or a bare oauth_creds.json.
            let map = if value.get("oauth_creds.json").is_some() {
                value
            } else if value.get("refresh_token").is_some() || value.get("access_token").is_some() {
                serde_json::json!({ "oauth_creds.json": value })
            } else {
                bail!(
                    "this does not look like Gemini OAuth credentials (expected oauth_creds.json \
                     content, or a map containing it)"
                );
            };
            let oauth = &map["oauth_creds.json"];
            let usable = ["refresh_token", "access_token"]
                .iter()
                .any(|k| oauth.get(*k).and_then(Value::as_str).is_some_and(|s| !s.is_empty()));
            if !usable {
                bail!("Gemini oauth_creds.json holds neither a refresh_token nor an access_token");
            }
            Ok(map)
        }
        MintProvider::Claude => Ok(value),
    }
}

/// Why `mint --encrypted` is refused (see `specs/Credential-Minting-and-Sync.md`
/// § Minting Flow, "Seal convergence").
const ENCRYPTED_MINT_REFUSAL: &str = "`ah credentials mint --encrypted` is not available: the encrypted copy of a minted \
     credential is the ah-vault object (committing XChaCha20-Poly1305, UMK + 2SKD), and the \
     legacy passphrase-only registry envelope is no longer written. Run `ah credentials init` \
     once to create the vault; the mint then seals the credential into it.";

fn legacy_encrypted_account_refusal(account: &str) -> String {
    format!(
        "account '{account}' is stored in the legacy passphrase-only encrypted envelope, which a \
         mint no longer writes or rewrites. Mint under a new account name, or run `ah credentials \
         decrypt {account}` first to move it to the registry launch file explicitly."
    )
}

/// Refuse re-minting the credential this device holds of `account_name` with
/// a login of another provider account (`specs/Vault-Account-Credentials-Operations.md`
/// § Minting a credential in an existing account: a re-authentication keeps
/// the credential and checks the identity as an attachment does).
async fn refuse_identity_change(
    config: &CredentialsConfig,
    provider: MintProvider,
    account_name: &str,
    credential: &Value,
) -> Result<()> {
    let registry = load_registry(config).await.context("load the credential registry")?;
    let Some(recorded) = registry
        .find_account_by_name_and_agent(account_name, &provider.agent())
        .and_then(|account| account.vault.as_ref())
        .and_then(|view| view.identity.clone())
    else {
        return Ok(());
    };
    let identity = ah_credentials::vault_account::identity_of(provider.agent(), credential);
    if identity.conflicts_with(&recorded) {
        bail!(
            "{}: the new login belongs to another provider account than '{account_name}'; nothing \
             was stored (mint it under another account name)",
            ah_credentials::vault_account::ACCOUNT_IDENTITY_MISMATCH
        );
    }
    Ok(())
}

/// Fail if `account_name` already exists in the registry stored encrypted at rest
/// (the legacy envelope), so a mint is refused before it spends a token.
async fn refuse_legacy_encrypted_account(
    config: &CredentialsConfig,
    provider: MintProvider,
    account_name: &str,
) -> Result<()> {
    let registry = load_registry(config).await.context("load the credential registry")?;
    let agent = provider.agent();
    if registry
        .find_account_by_name_and_agent(account_name, &agent)
        .is_some_and(|account| account.encrypted)
    {
        bail!("{}", legacy_encrypted_account_refusal(account_name));
    }
    Ok(())
}

/// Create or update the registry account for a minted credential and write its
/// key file. Returns the stored account and the key-file path.
pub(crate) async fn store_minted_account(
    config: &CredentialsConfig,
    provider: MintProvider,
    account_name: &str,
    credential: &Value,
    browser_profile: Option<&str>,
) -> Result<(Account, PathBuf)> {
    let agent = provider.agent();
    let mut registry = load_registry(config).await.context("load the credential registry")?;
    let existing = registry.find_account_by_name_and_agent(account_name, &agent).cloned();
    let mut account = match existing {
        Some(account) => account,
        None => {
            if registry.is_alias_taken(account_name) {
                bail!("'{account_name}' is already used as an alias of another account");
            }
            Account::new(account_name.to_string(), agent)
        }
    };
    // A mint never writes the legacy envelope; an account already stored in it
    // is refused rather than rewritten (checked again here because import
    // reaches this function without going through `run_mint`).
    if account.encrypted {
        bail!("{}", legacy_encrypted_account_refusal(account_name));
    }
    account.status = AccountStatus::Active;
    account.last_used = Utc::now();
    if provider == MintProvider::Claude {
        account.credential_kind = Some(CredentialKind::LongLivedIssuedToken);
    }
    if let Some(profile) = browser_profile {
        // Links the token account to the managed profile it was minted in.
        account.browser_profile = Some(profile.to_string());
    }
    let key_path = write_account_credentials(config, &account, credential, None, None)
        .await
        .context("write the minted credential")?;
    registry
        .accounts
        .retain(|a| !(a.name == account.name && a.agent == account.agent));
    registry.accounts.push(account.clone());
    save_registry(config, &registry).await.context("save the credential registry")?;
    // The name is stored again: a removal of it recorded while the vault was
    // locked must not be sealed over the minted account.
    vault_bridge::drop_pending_removal(config, &account.name, &account.agent)?;
    Ok((account, key_path))
}

/// The name a person knows a profile by: the managed profile's name, or the
/// directory.
fn profile_label(source: &crate::credentials::cdp_consent::ProfileSource) -> String {
    match source {
        crate::credentials::cdp_consent::ProfileSource::Managed(name) => name.clone(),
        crate::credentials::cdp_consent::ProfileSource::Dir(dir) => dir.display().to_string(),
    }
}

/// `ah credentials mint --provider claude --full-login --browser-profile
/// <NAME>` (Cloud Sessions CLD-M1, `specs/Credential-Minting-and-Sync.md` §
/// "Full-Login Consent Mint and Custody (CLD-M1)"): drive Claude Code's own
/// authorization-code grant in the signed-in profile
/// ([`ah_credentials::claude_full_login`]), hold the login on this device
/// and record it in the vault. Nothing is stored when the mint fails.
async fn run_full_login_mint(
    config: &CredentialsConfig,
    args: &MintArgs,
    provider: MintProvider,
    full: &FullLoginMint,
) -> Result<()> {
    use ah_credentials::claude_full_login::{
        CdpConsentTransport, FULL_LOGIN_FALLBACK_HINT, FullLoginEndpoints, FullLoginRequest,
        StoreOutcome, mint_full_login, short_fingerprint, store_full_login,
        valid_fingerprint_prefix,
    };
    if provider != MintProvider::Claude {
        bail!("--full-login mints Claude Code's claude.ai login; it needs --provider claude");
    }
    let Some(cdp) = &args.cdp else {
        bail!(
            "--full-login drives the consent page in a signed-in browser profile; pass \
             --browser-profile <NAME> or --profile-dir <DIR>"
        );
    };
    if args.from_stdin || args.from_file.is_some() || args.device_code {
        bail!("--full-login cannot be combined with --from-stdin, --from-file or --device-code");
    }
    if args.encrypted {
        bail!("{ENCRYPTED_MINT_REFUSAL}");
    }
    if let Some(expected) = &full.expect_account_fingerprint {
        if !valid_fingerprint_prefix(expected) {
            bail!(
                "--expect-account-fingerprint must be 12 to 64 hex characters of the SHA-256 of \
                 the Claude account uuid"
            );
        }
    }
    let endpoints = FullLoginEndpoints::with_overrides(
        full.endpoints.authorize_url.as_deref(),
        full.endpoints.token_url.as_deref(),
        full.endpoints.profile_url.as_deref(),
    )
    .and_then(|e| e.with_claude_ai_origin(full.endpoints.claude_ai_origin.as_deref()))
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    // Refuse before a browser is driven: only an enrolled vault device can
    // hold the login, and only into an account that can hold one (not a
    // setup-token account, not one held elsewhere). Consent spent on a
    // login that cannot be stored would only be thrown away.
    ah_credentials::claude_full_login::check_full_login_target(config, &args.account)
        .await
        .map_err(|e| anyhow::anyhow!("{e} [{}]", e.code()))?;

    let executable =
        crate::credentials::cdp_consent::browser_executable(cdp.settings.browser_bin.as_deref())?;
    let profile = crate::credentials::cdp_consent::open_profile(&cdp.source)?;
    let launch =
        crate::credentials::cdp_consent::browser_launch(&cdp.settings, executable, &profile)?;
    let mut transport = CdpConsentTransport::new(launch);
    if let Some(secs) = cdp.settings.page_timeout {
        transport.page_timeout = std::time::Duration::from_secs(secs);
        transport.callback_timeout = std::time::Duration::from_secs(secs);
    }
    transport.approver = crate::credentials::cdp_consent::full_login_approver(
        &cdp.settings,
        &profile_label(&cdp.source),
        true,
    )?;
    let mut request = FullLoginRequest::new(endpoints);
    request.expected_account = full.expect_account_fingerprint.clone();
    let minted = mint_full_login(&mut transport, &request).await;
    // The browser has ended; release the profile before anything is stored.
    drop(profile);
    let minted =
        minted.map_err(|e| anyhow::anyhow!("{e} [{}]. {FULL_LOGIN_FALLBACK_HINT}", e.code()))?;

    let (held, outcome) = store_full_login(
        config,
        &args.account,
        &minted,
        full.expect_account_fingerprint.is_some(),
    )
    .await
    .map_err(|e| anyhow::anyhow!("{e} [{}]", e.code()))?;
    if let crate::credentials::cdp_consent::ProfileSource::Managed(name) = &cdp.source {
        // The re-login signs this profile in again; the account names it.
        ah_credentials::storage::record_browser_profile(config, &held.name, &held.agent, name)
            .await
            .context("record the browser profile in the credential registry")?;
    }
    let vault_note = match outcome {
        StoreOutcome::NewCustody => {
            let (object, note) = crate::credentials::custody::record_held_in_vault(
                config,
                &held,
                args.vault_passphrase.clone(),
                MintedBy::SignIn,
            )
            .await?;
            match (object, note) {
                (Some(id), _) => {
                    format!("Recorded in the vault as {id} (held here, never synced).")
                }
                (None, Some(note)) => format!("Note: {note}"),
                (None, None) => "No vault object was written.".to_string(),
            }
        }
        StoreOutcome::Reauthenticated => {
            // A new token family of the credential held here (Q85,
            // "Re-authentication"); the next publish records it.
            crate::credentials::vault_accounts::record_new_family_here(
                config,
                &held.name,
                held.agent,
                minted.payload.expose(),
            )
            .await?;
            "Re-authenticated in place: the refresh journal was dropped and the recorded refresh \
             failure cleared."
                .to_string()
        }
    };

    let mut out = std::io::stdout().lock();
    writeln!(
        out,
        "✓ Minted a Claude full login into account '{}' (Claude account {}, plan {}), held on \
         this device",
        held.name,
        short_fingerprint(&minted.account_fingerprint),
        minted.subscription_type.as_deref().unwrap_or("unknown"),
    )?;
    writeln!(out, "  Scopes: {}", minted.scopes.join(" "))?;
    writeln!(std::io::stderr().lock(), "  {vault_note}")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn extracts_the_longest_anthropic_token() {
        let out = "Here is your token:\nsk-ant-oat01-abcdEFGH1234_long-token-value-xyz\nDone (mentions sk-ant- in prose).";
        let t = extract_anthropic_token(out).expect("token");
        assert!(t.starts_with("sk-ant-oat01-"));
        assert!(t.len() > 20);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn returns_none_when_no_token() {
        assert!(extract_anthropic_token("no token here, just prose").is_none());
        // A bare short "sk-ant-" mention is not a token.
        assert!(extract_anthropic_token("see the sk-ant- prefix docs").is_none());
    }

    /// The tee shows every line to the user, with the token replaced, and
    /// captures the unredacted text for token extraction; CRLF from the child
    /// is normalised by `lines()`.
    #[test]
    #[serial_test::parallel(env)]
    fn tee_lines_echoes_without_the_token_and_captures_child_output() {
        let child_out =
            "Open https://example.invalid/consent\r\nsk-ant-oat01-abcdEFGH1234_long-token\n";
        let mut out = Vec::new();
        let captured =
            tee_lines(std::io::Cursor::new(child_out.as_bytes()), &mut out).expect("tee");
        let expected =
            "Open https://example.invalid/consent\nsk-ant-oat01-abcdEFGH1234_long-token\n";
        assert_eq!(captured, expected);
        assert_eq!(
            String::from_utf8(out).expect("utf8"),
            "Open https://example.invalid/consent\n<token captured, not shown>\n"
        );
        assert_eq!(
            extract_anthropic_token(&captured).as_deref(),
            Some("sk-ant-oat01-abcdEFGH1234_long-token")
        );
    }

    /// Shown output never carries a token, wherever it sits in the line, and
    /// prose around it is kept.
    #[test]
    #[serial_test::parallel(env)]
    fn redact_tokens_replaces_every_token_and_keeps_the_prose() {
        assert_eq!(
            redact_tokens("Open https://example.invalid/consent"),
            "Open https://example.invalid/consent"
        );
        assert_eq!(
            redact_tokens("token: sk-ant-oat01-abc_DEF-123 (and sk-ant-oat01-second) done"),
            "token: <token captured, not shown> (and <token captured, not shown>) done"
        );
        // A bare prefix in prose is a token-shaped run of zero characters; it
        // is replaced too, which only errs on the side of hiding.
        assert!(!redact_tokens("sk-ant-oat01-secretvalue").contains("secretvalue"));
    }

    /// Pins the result text `ah credentials mint` prints to stdout.
    #[test]
    #[serial_test::parallel(env)]
    fn mint_summary_text() {
        let mut out = Vec::new();
        write_mint_summary(
            &mut out,
            MintProvider::Claude,
            "work",
            Path::new("key-path"),
        )
        .expect("summary");
        assert_eq!(
            String::from_utf8(out).expect("utf8"),
            "✓ Minted a Claude setup-token credential into account 'work' (key-path)\n  \
             Use it with `ah agent start --agent claude --account work`; sync it to other \
             machines with `ah credentials push --server <name>`.\n"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn provider_parsing_accepts_aliases_and_rejects_unknown() {
        assert_eq!(MintProvider::parse("Claude").unwrap(), MintProvider::Claude);
        assert_eq!(MintProvider::parse("chatgpt").unwrap(), MintProvider::Codex);
        assert_eq!(MintProvider::parse("gemini").unwrap(), MintProvider::Gemini);
        assert!(MintProvider::parse("cursor").is_err());
        // Muse Code is refused with where its credentials come from instead.
        let muse = MintProvider::parse("muse").unwrap_err().to_string();
        assert!(muse.contains("ah credentials add muse"), "{muse}");
        assert!(muse.contains("ah credentials import muse"), "{muse}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn codex_credentials_are_validated() {
        let ok = serde_json::json!({"tokens": {"access_token": "a", "refresh_token": "r"}});
        assert!(normalize_provider_credential(MintProvider::Codex, ok).is_ok());
        let api_key = serde_json::json!({"OPENAI_API_KEY": "sk-x"});
        assert!(normalize_provider_credential(MintProvider::Codex, api_key).is_ok());
        let junk = serde_json::json!({"hello": "world"});
        assert!(normalize_provider_credential(MintProvider::Codex, junk).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn gemini_bare_oauth_creds_are_wrapped_in_the_file_map() {
        let bare = serde_json::json!({"refresh_token": "r", "expiry_date": 1});
        let map = normalize_provider_credential(MintProvider::Gemini, bare).expect("wrap");
        assert_eq!(map["oauth_creds.json"]["refresh_token"], "r");
        let already = serde_json::json!({"oauth_creds.json": {"access_token": "a"}});
        let same = normalize_provider_credential(MintProvider::Gemini, already.clone()).unwrap();
        assert_eq!(same, already);
        let empty = serde_json::json!({"oauth_creds.json": {"refresh_token": ""}});
        assert!(normalize_provider_credential(MintProvider::Gemini, empty).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn gemini_from_file_directory_reads_the_cli_file_set() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("oauth_creds.json"),
            r#"{"refresh_token":"r"}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"selectedAuthType":"oauth-personal"}"#,
        )
        .unwrap();
        let value = read_provider_credential_path(MintProvider::Gemini, dir.path()).expect("read");
        assert_eq!(value["oauth_creds.json"]["refresh_token"], "r");
        assert_eq!(value["settings.json"]["selectedAuthType"], "oauth-personal");
        assert!(value.get("google_accounts.json").is_none());
    }

    /// A failing writer surfaces as an error instead of a `println!` panic.
    #[test]
    #[serial_test::parallel(env)]
    fn write_errors_propagate() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        assert!(
            write_mint_summary(&mut Broken, MintProvider::Claude, "work", Path::new("p")).is_err()
        );
        assert!(tee_lines(std::io::Cursor::new(b"x\n".to_vec()), &mut Broken).is_err());
    }
}
