// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI surface for credentials management commands (milestone M4).
#![allow(clippy::disallowed_methods)] // CLI is allowed to print to stdout/stderr

use crate::config::{self, ConfigResult};
use crate::credentials::vault_bridge;
use crate::credentials::vault_unlock::{resolve_vault_passphrase, unlock_vault};
use ah_agents::{
    AcquisitionOptions, CredentialAcquirer, antigravity::AntiGravityAgent, claude::ClaudeAgent,
    codex::CodexAgent, cursor::CursorAgent, gemini::GeminiAgent, grok::GrokAgent,
};
use ah_credentials::{
    Account, AccountHealthResult, AccountRegistry, AccountStatus, AgentSoftware, CredentialKind,
    CredentialsConfig, HealthCheckOptions, check_account_health,
    storage::{
        cleanup_temp_dirs, credential_file_path, read_account_credentials,
        write_account_credentials,
    },
    validation::validate_account_name,
};
use anyhow::Result;
use chrono::Utc;
use clap::{Args, Subcommand, ValueEnum};
use crossterm::style::Stylize;
use serde_json::json;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Args)]
pub struct CredentialsArgs {
    /// Emit JSON instead of human output
    #[arg(long)]
    pub json: bool,

    /// Render compact human output
    #[arg(long)]
    pub compact: bool,

    #[command(subcommand)]
    pub command: CredentialCommands,
}

// In an unoptimized build clap's derive builds every inline field of every
// variant below in the one `augment_subcommands` function, so its stack frame
// grows by several KiB per option. Tests parse the full `ah` command line on a
// 2 MiB test thread, and this frame is the largest on that path: give a
// variant with many options its own `Args` struct (`ImportArgs`,
// `RefreshArgs`, `EnrollArgs`), which clap builds in a frame of its own. See
// `issues/2026-10-22-ah-cli-parsing-tests-overflow-their-test-thread-stack.org`.
#[derive(Debug, Clone, Subcommand)]
pub enum CredentialCommands {
    /// Mint a provider credential through the provider's own login and store it
    /// as an account (CM1, G7). `claude` runs `claude setup-token` (a ~1-year
    /// `CLAUDE_CODE_OAUTH_TOKEN`, stored as a shared `LongLivedIssuedToken`);
    /// `codex` runs `codex login` and `gemini` runs the Gemini CLI's
    /// "Login with Google", each in an isolated temporary HOME so your own
    /// profile is untouched. When this device has a vault the credential is also
    /// sealed for `ah credentials push`. See `specs/Credential-Minting-and-Sync.md`.
    Mint {
        /// Provider to mint for: `claude`, `codex` or `gemini`.
        #[arg(long, default_value = "claude")]
        provider: String,
        /// Account name/label to store the credential under.
        #[arg(long, default_value = "default")]
        account: String,
        /// Vault passphrase (flag → `AH_VAULT_PASSPHRASE` → prompt on a terminal).
        #[arg(long)]
        vault_passphrase: Option<String>,
        /// Path to the Claude Code binary (defaults to `claude` on PATH).
        #[arg(long, default_value = "claude")]
        claude_bin: String,
        /// Read an already-minted credential from stdin instead of running the
        /// provider login: a setup token for claude, `auth.json` content for
        /// codex, `oauth_creds.json` content for gemini.
        #[arg(long, visible_alias = "token-stdin", conflicts_with = "from_file")]
        from_stdin: bool,
        /// Read an already-minted credential from a file: a token file for
        /// claude; `auth.json` or a `CODEX_HOME` directory for codex;
        /// `oauth_creds.json` or a `.gemini` directory for gemini.
        #[arg(long)]
        from_file: Option<PathBuf>,
        /// Refused: a mint's encrypted copy is the `ah-vault` object (create the
        /// vault with `ah credentials init`), never the legacy passphrase-only
        /// `.enc` file. The flag stays so the error can name the remedy.
        #[arg(long)]
        encrypted: bool,
        /// Browser command for the provider login (passed as `$BROWSER`).
        #[arg(long)]
        browser_cmd: Option<String>,
        /// CDP-attached consent mint (claude): attach to this managed Agent
        /// Browser Profile (e.g. one created by `import --from-browser`) and
        /// approve the provider's CLI-token consent page for the account it is
        /// signed in to, with no paste. Needs `--consent-url`.
        #[arg(long, value_name = "NAME", conflicts_with_all = ["from_stdin", "from_file", "profile_dir"])]
        browser_profile: Option<String>,
        /// Like `--browser-profile`, for a Chromium-family user-data directory
        /// (refused while a browser has it open).
        #[arg(long, value_name = "DIR", conflicts_with_all = ["from_stdin", "from_file"])]
        profile_dir: Option<PathBuf>,
        #[command(flatten)]
        cdp: crate::credentials::cdp_consent::CdpMintSettings,
        /// Mint Claude Code's full claude.ai login (the one cloud sessions,
        /// `--teleport` and the cloud-session API need) instead of a setup
        /// token: run Claude Code's own OAuth grant in the signed-in
        /// `--browser-profile` / `--profile-dir`, approve its consent page,
        /// and hold the login on this vault device (CLD-M1).
        #[arg(long, conflicts_with_all = ["from_stdin", "from_file"])]
        full_login: bool,
        /// With `--full-login`: the Claude account the login must belong to,
        /// as at least 12 hex characters of the SHA-256 of its account uuid;
        /// a profile signed in to another account stores nothing.
        #[arg(long, value_name = "FINGERPRINT", requires = "full_login")]
        expect_account_fingerprint: Option<String>,
        #[command(flatten)]
        full_login_endpoints: crate::credentials::mint::FullLoginSettings,
        #[command(flatten)]
        into: MintIntoArgs,
    },
    /// Log in to a provider in a real browser and seal what the login yields
    /// (Credential-Automation M2): `codex`, `grok`, `gemini`, `copilot` or
    /// `cursor`. Runs the provider's login adapter in Chromium, typing the
    /// account's password and, when a TOTP factor is enrolled in the vault, its
    /// second factor. Google (`gemini`) is escalation-first: it types nothing and
    /// asks you to sign in yourself in the window it opens. See
    /// `specs/Credential-Automation.md` and `specs/CLI/credentials.md`.
    Login(crate::credentials::login::LoginArgs),
    /// Survey this machine's personal browser profiles (read-only): per
    /// profile, its directory, display name, signed-in email, and the
    /// AI-provider and web-mail sessions it holds. Never reads cookie values,
    /// never unlocks the OS keystore, never opens saved-password stores. See
    /// `specs/Credential-Minting-and-Sync.md` § "Browser Scan".
    Scan {
        /// Scan installed personal browsers (the only scan source today).
        #[arg(long)]
        browsers: bool,
        /// Resolve browser locations under this directory instead of the
        /// user's home (env: `AH_PERSONAL_BROWSER_HOME`; the flag wins).
        #[arg(long, value_name = "DIR")]
        browser_home: Option<PathBuf>,
        /// Emit the `ah-browser-scan/v1` JSON document. Accepted here as well
        /// as before the subcommand, like `resolve --json`.
        #[arg(long)]
        json: bool,
    },
    /// Acquire and store credentials for an agent, or (with `--service`) seal a
    /// named service credential — a secret beyond the agent logins, e.g. a Figma
    /// PAT — into the vault, keyed by `(--credential, --service)`.
    Add {
        /// Agent to acquire credentials for (omit when using `--service`)
        #[arg(value_enum)]
        agent: Option<AgentKind>,
        /// Account name/label (auto-generated when omitted)
        name: Option<String>,
        /// Store credentials encrypted at rest
        #[arg(long)]
        encrypted: bool,
        /// Passphrase to use for encryption (falls back to prompt)
        #[arg(long)]
        passphrase: Option<String>,
        /// Seal a named service credential for this service (e.g. `figma`)
        /// instead of an agent login. Requires `--credential` and `--kind`.
        #[arg(long, conflicts_with = "agent")]
        service: Option<String>,
        /// The service credential's name (e.g. `figma-pat`), with `--service`.
        #[arg(long)]
        credential: Option<String>,
        /// The service credential kind (with `--service`).
        #[arg(long, value_enum)]
        kind: Option<crate::credentials::service_credentials::ServiceKindArg>,
        /// The secret material (with `--service`); falls back to `AH_SERVICE_SECRET` / prompt.
        #[arg(long)]
        secret: Option<String>,
        /// Vault passphrase for the service-credential seal (flag → AH_VAULT_PASSPHRASE → prompt).
        #[arg(long)]
        vault_passphrase: Option<String>,
        /// OAuth sign-in options for the OAuth connector services (with `--service`).
        #[command(flatten)]
        oauth: crate::credentials::service_oauth::OAuthAcquireArgs,
        #[command(flatten)]
        same_account: SameAccountArg,
    },
    /// Import existing credentials from the system (home directory, keychain,
    /// etc.), or (with `--service`) seal a named service credential read from a
    /// file/env into the vault.
    Import {
        /// The options (their own struct: see [`ImportArgs`]).
        #[command(flatten)]
        args: ImportArgs,
    },
    /// Resolve the repository LLM policy for this checkout (`RAR6`): which
    /// repositories govern the session, which providers and accounts their
    /// intersected policy permits, and which account a launch would bind.
    Resolve {
        /// Resolve as this agent, so an agent-qualified account is ranked for
        /// it. Omitted: rank across every configured agent.
        #[arg(long)]
        agent: Option<String>,
        /// Restrict the governed set to these repositories, as a launch's
        /// `repositories` grant would. Repeatable; omitted means every member.
        #[arg(long = "repo")]
        repos: Vec<String>,
        /// Resolve against this execution profile's grant rather than the
        /// checkout's members.
        #[arg(long)]
        profile: Option<String>,
        /// Also report where each repository's constraints come from.
        #[arg(long)]
        explain: bool,
        /// Emit JSON instead of human output.
        ///
        /// `CredentialsArgs::json` is not `global`, so it only parses before
        /// the subcommand (`ah credentials --json resolve`). The documented
        /// spelling is `ah credentials resolve --json`, so accept it here and
        /// take either. Making the parent flag global would be the uniform
        /// fix, and is left alone deliberately: it would change how every
        /// other `credentials` subcommand parses.
        #[arg(long)]
        json: bool,
    },
    /// List stored credential accounts, or (with `--services`) the named service
    /// credentials sealed in the vault.
    List {
        /// List the named service credentials sealed in the vault instead of the
        /// agent-login accounts.
        #[arg(long)]
        services: bool,
    },
    /// Show usage-limit windows, reset times, availability and credential
    /// expiry for every account (or one): the hub's fleet view, or this
    /// device's local copy, marked, when the hub cannot be read (exit status
    /// 3); without a hub, the local daemon's store. Never prints a secret
    /// (`specs/Account-Limits-Dashboard.md` § CLI).
    Status {
        /// One account: `<agent>:<name>`, a registry name or an alias.
        account: Option<String>,
        /// Only accounts of this limit provider (`anthropic`, `openai-chatgpt`, …).
        #[arg(long)]
        provider: Option<String>,
        /// Only accounts of this agent (`claude`, `codex`, …).
        #[arg(long)]
        agent: Option<String>,
        /// The order of the accounts.
        #[arg(long, value_enum, default_value_t = crate::credentials::status::StatusSort::Provider)]
        sort: crate::credentials::status::StatusSort,
        /// The hub and the local copy (milestone AL42).
        #[command(flatten)]
        hub: crate::credentials::hub_view::HubArgs,
        /// Machine-readable output (the REST list shape); with `--watch`, one
        /// JSON event per line (NDJSON).
        #[arg(long)]
        json: bool,
        /// Keep the view live over the daemon's event stream until Ctrl-C.
        #[arg(long)]
        watch: bool,
        /// Ask the daemon to refresh the listed accounts from their providers
        /// first (even with unattended refresh off), wait for it, then print
        /// the refreshed view. Says per account why one was not refreshed.
        #[arg(long)]
        refresh: bool,
        /// The longest wait for `--refresh`, in seconds.
        #[arg(long, default_value_t = 120, value_parser = clap::value_parser!(u64).range(1..=3600))]
        timeout_seconds: u64,
        /// Print the stored history of one window of ACCOUNT instead of the
        /// view: a window kind (`5h` or `rolling_5h`, `weekly`, `daily`,
        /// `monthly`, `per_minute`, `credits`, `overage`, `other`).
        #[arg(
            long,
            value_name = "WINDOW",
            requires = "account",
            conflicts_with_all = ["watch", "refresh"]
        )]
        history: Option<String>,
        /// With `--history`: only rows observed since then, a duration back
        /// from now (`7d`, `36h`, `90m`, `2w`) or an RFC 3339 time.
        #[arg(long, value_name = "DURATION|RFC3339", requires = "history")]
        since: Option<String>,
        /// With `--history`: the window's scope (`opus`, `sonnet`, …); the
        /// account-wide window when omitted.
        #[arg(long, requires = "history")]
        scope: Option<String>,
        /// With `--history`: at most this many rows, the newest (1-5000).
        #[arg(
            long,
            requires = "history",
            default_value_t = ah_rest_api_contract::ACCOUNT_LIMIT_HISTORY_DEFAULT_LIMIT,
            value_parser = clap::value_parser!(i64).range(1..=ah_rest_api_contract::ACCOUNT_LIMIT_HISTORY_MAX_LIMIT)
        )]
        limit: i64,
    },
    /// Remove an account and its credentials, or (with `--service`) a named
    /// service credential from the vault. An account whose login mailbox was
    /// set up with `email-forwarding setup` has it revoked on its server
    /// first; a failed revoke stops the removal unless `--force`.
    #[command(visible_alias = "delete")]
    Remove {
        /// Account name or alias, `<agent>:<name>`, or one credential of an
        /// account `<agent>:<name>/<credential>` (label or id); with
        /// `--service`, the service credential name
        account: String,
        /// Remove the named service credential for this service from the vault.
        #[arg(long)]
        service: Option<String>,
        /// Remove the account even when its login mailbox cannot be revoked
        /// (prints the `revoke` command to run later), and a login another
        /// device holds without a confirmation on a terminal.
        #[arg(long)]
        force: bool,
        /// Emit JSON (also accepted before the subcommand).
        #[arg(long)]
        json: bool,
    },
    /// Retire an account, or one credential of it (`<agent>:<name>/<credential>`),
    /// from any device: it stays listed, and no device keeps its secret (each
    /// holder deletes it at its next sync). A login held by another device is
    /// destroyed only after a confirmation on a terminal, or with `--force`.
    Retire(RetireArgs),
    /// Take an account out of use with a recorded reason, as `ah accounts
    /// disable`: the standing every device and the hub read. Unlike
    /// `retire`, it deletes no credential.
    Disable(crate::credentials::standing_cmd::DisableArgs),
    /// Put an account back in use, as `ah accounts enable`.
    Enable(crate::credentials::standing_cmd::EnableArgs),
    /// Merge two accounts the operator confirms are one provider account
    /// (never done automatically): ACCOUNT's credentials move into `--into`,
    /// and its name becomes an alias of it. Refused when their identities,
    /// read from claims, differ.
    Merge(MergeArgs),
    /// Verify an account by reading its stored credentials
    Verify {
        /// Account name or alias
        account: String,
        /// Passphrase for encrypted accounts
        #[arg(long)]
        passphrase: Option<String>,
        /// Emit JSON instead of human output
        #[arg(long)]
        json: bool,
        /// Verification workflow to use
        #[arg(long, value_enum, default_value_t = ReauthMethod::Native)]
        method: ReauthMethod,
        /// Agent Harbor browser profile used by the web workflow
        #[arg(long, default_value = "default")]
        browser_profile: String,
        /// Maximum time to wait for the web verification flow
        #[arg(long, default_value_t = 1800)]
        timeout_seconds: u64,
    },
    /// Store a short note on an account of this host's registry (typically
    /// why the provider refuses it and who resolves it), or remove it with
    /// `--clear`. `ah credentials status` shows it. At most 500 characters;
    /// never put a secret in it.
    Note(NoteArgs),
    /// Refresh the usage limits of every account (or one) now: an alias of
    /// `ah credentials status --refresh [ACCOUNT]`.
    #[command(name = "refresh-usage")]
    RefreshUsage {
        /// Optional account: `<agent>:<name>`, a registry name or an alias
        account: Option<String>,
        /// Accepted for compatibility and ignored: a refresh is always one pass
        #[arg(long)]
        once: bool,
        /// UsageRecord fixture JSON: records the fixture's readings as a
        /// browser reading would (tests only; makes no refresh)
        #[arg(long, hide = true)]
        fixture_json: Option<PathBuf>,
        /// Emit JSON instead of human output
        #[arg(long)]
        json: bool,
        /// The longest wait for the refresh, in seconds.
        #[arg(long, default_value_t = 120, value_parser = clap::value_parser!(u64).range(1..=3600))]
        timeout_seconds: u64,
    },
    /// Re-login a held Claude full login without the operator: mint it again
    /// in the account's managed browser profile, signing the profile in to
    /// claude.ai through the email magic-link channel first when it is signed
    /// out, and store it as a re-authentication (Cloud Sessions CLD-M1).
    Relogin {
        /// The Claude account (a held full login of this device).
        account: String,
        /// The re-login's options (boxed: they make the variant large).
        #[command(flatten)]
        args: Box<crate::credentials::full_login::ReloginArgs>,
        /// Clear the wait after failed re-logins first (the operator's
        /// override; the daily login-mail cap still applies). Not offered by
        /// `materialize`, so a launcher never resets it.
        #[arg(long)]
        reset_backoff: bool,
    },
    /// Write a held Claude full login into the account's own Claude Code
    /// configuration directory for one launch (the access token and a
    /// placeholder refresh token; refreshed first under the held lock when it
    /// expires soon), re-logging in first with `--relogin` when it is dead.
    Materialize {
        /// The Claude account (a held full login of this device).
        account: String,
        /// The materialization's options (boxed: they make the variant large).
        #[command(flatten)]
        args: Box<crate::credentials::full_login::MaterializeArgs>,
    },
    /// Re-authenticate an account by re-running acquisition
    Reauth {
        /// Account name or alias
        account: String,
        /// Passphrase for encrypted accounts
        #[arg(long)]
        passphrase: Option<String>,
        /// Re-authentication workflow to use
        #[arg(long, value_enum, default_value_t = ReauthMethod::Native)]
        method: ReauthMethod,
        /// Agent Harbor browser profile used by the web workflow
        #[arg(long, default_value = "default")]
        browser_profile: String,
        /// Maximum time to wait for the login flow
        #[arg(long, default_value_t = 1800)]
        timeout_seconds: u64,
        /// Replace a Claude setup token with a regular Claude login (a
        /// rotating, executor-scoped credential that cannot be shared).
        /// Without it a setup-token account is re-minted as a setup token.
        #[arg(long)]
        allow_kind_change: bool,
        /// Claude Code binary for the setup-token mint and the Claude login
        /// (defaults to `claude` on PATH).
        #[arg(long, default_value = "claude")]
        claude_bin: String,
    },
    /// Refresh an account's credential by driving its provider-login adapter (M8).
    ///
    /// Runs the per-agent refresh adapter to mint a fresh credential, writes it
    /// through the normal registry path (the locally refreshed token becomes the
    /// authoritative copy), and — when the account is shared to a team — signs +
    /// re-wraps the new version (M7) and queues it for sync.
    ///
    /// With `--remote --executor <id>` (M9) the adapter runs on the named
    /// executor instead of locally; the user drives its login viewport through
    /// the WebUI remote desktop and the refreshed credential is captured from the
    /// executor, then signed by the authorized refresher and pushed to the vault.
    Refresh {
        /// The options (their own struct: see [`RefreshArgs`]).
        #[command(flatten)]
        args: RefreshArgs,
    },
    /// Encrypt an existing plaintext account
    Encrypt {
        /// Account name or alias
        account: String,
        /// Passphrase to encrypt with
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Decrypt an encrypted account into plaintext
    Decrypt {
        /// Account name or alias
        account: String,
        /// Passphrase to decrypt with
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Show encryption status for accounts
    EncryptStatus {
        /// Optional account filter
        account: Option<String>,
    },
    /// Manage the vault's enrolled devices (M3)
    Device {
        #[command(subcommand)]
        command: DeviceCommands,
    },
    /// Inspect or change the vault's unlock method(s) (M5).
    ///
    /// Each method is an alternative wrapping of the UMK; several may be
    /// co-enrolled so any one unlocks the vault. `auto` selects the strongest
    /// available (passkey > os-keychain > tpm > password).
    UnlockMethod {
        #[command(subcommand)]
        command: UnlockMethodCommands,
    },
    /// Create (enroll) a new local vault on this device from a passphrase (M3).
    ///
    /// This is the first-device bootstrap every other credential command
    /// requires: `mint`, `add`, `import`, `sync`, and `share` all fail with
    /// "no vault on this device" until a vault exists. It wraps the UMK +
    /// identity keys under the passphrase and registers this host as the
    /// vault's first enrolled device, leaving the session unlocked.
    Init {
        /// Vault passphrase: flag → AH_VAULT_PASSPHRASE → prompt.
        #[arg(long)]
        passphrase: Option<String>,
        /// Human-readable name for this device (default: this host's hostname).
        #[arg(long)]
        device_name: Option<String>,
    },
    /// Unlock the vault for this session via a co-enrolled backend (M5).
    ///
    /// With `--method auto` (default) this uses the same order as every command
    /// that opens the vault: `--passphrase` / `AH_VAULT_PASSPHRASE` when given,
    /// else the OS keystore when `os-keychain` is enrolled (and the preferred
    /// method is not `password`), else an interactive passphrase prompt. An
    /// explicit `--method` uses exactly that backend.
    Unlock {
        /// Which unlock method to use (auto|password|os-keychain|tpm|passkey).
        #[arg(long, default_value = "auto")]
        method: String,
        /// Passphrase (password method): flag → AH_VAULT_PASSPHRASE → prompt.
        #[arg(long)]
        passphrase: Option<String>,
        /// How long to keep the session unlocked (e.g. `15m`, `1h`). Advisory:
        /// the in-process session cache TTL; persistent agents re-unlock as
        /// needed.
        #[arg(long)]
        remember: Option<String>,
    },
    /// Lock the vault session (zeroize the cached UMK + keys) (M5).
    Lock,
    /// The vault passphrase of this device (CRED-AREQ12).
    Passphrase {
        #[command(subcommand)]
        command: PassphraseCommands,
    },
    /// Zero-knowledge account recovery: Emergency Kit, Shamir social-recovery
    /// shards, and opt-in organizational escrow (M11). Every path is another
    /// parallel wrapping of the UMK — the server never decrypts.
    Recovery {
        #[command(subcommand)]
        command: RecoveryCommands,
    },
    /// Share a credential with a team under authorized-refresher provenance (M7).
    ///
    /// Seals the account's credential into a team-shared object (DEK wrapped to
    /// the team's Team Key, so every member decrypts) and signs
    /// `(secret-id, version, ciphertext, timestamp)` with the authorized
    /// refresher's Ed25519 identity key. Members verify that signature before
    /// trusting a version. The default refresher is the sharer.
    ///
    /// The hosted platform keeps team objects in a store of the team. A
    /// self-hosted multi-tenant server keeps each account's objects apart and
    /// has no team store, so there it reaches only your own devices.
    Share {
        /// Account name or alias to share.
        account: String,
        /// The team to share with (must already exist; you must be a member).
        #[arg(long)]
        team: String,
        /// The authorized refresher member id (default: the sharer). A non-self
        /// member is resolved against the platform team membership directory
        /// (M15): their published Ed25519 key is fetched and bound to the
        /// designation, so members verify the refresher's signed versions
        /// against the right key.
        #[arg(long)]
        refresher: Option<String>,
        /// Platform server (NAME from config or raw http(s) URL) used to resolve
        /// a non-self `--refresher`'s published key from the membership
        /// directory; defaults to the same resolution `ah login` uses.
        #[arg(long)]
        server: Option<String>,
        /// Vault passphrase (falls back to AH_VAULT_PASSPHRASE / prompt).
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Stop sharing a credential with a team (M7): removes the shared object and
    /// its per-secret refresher override. The Team Key is untouched.
    Unshare {
        /// Account name or alias to unshare.
        account: String,
        /// The team to unshare from.
        #[arg(long)]
        team: String,
    },
    /// Sync the vault's credential objects with the platform (M4).
    ///
    /// With no direction flag, runs a full bidirectional sync (push then pull).
    /// `--push`/`--pull` restrict the direction; `--status` reports the local vs
    /// remote object versions without changing anything; `--dry-run` previews the
    /// actions a sync would take.
    Sync {
        /// Upload local objects only.
        #[arg(long, conflicts_with_all = ["pull", "status"])]
        push: bool,
        /// Download remote objects only.
        #[arg(long, conflicts_with_all = ["push", "status"])]
        pull: bool,
        /// Report local vs remote object versions; make no changes.
        #[arg(long, conflicts_with_all = ["push", "pull"])]
        status: bool,
        /// Preview the actions a sync would take without changing anything.
        #[arg(long)]
        dry_run: bool,
        /// Platform server (NAME from config or raw http(s) URL); defaults to the
        /// same resolution `ah login` uses.
        #[arg(long)]
        server: Option<String>,
        /// Vault passphrase (falls back to AH_VAULT_PASSPHRASE / prompt) used to
        /// unlock the vault so pulled objects can be decrypted/verified.
        #[arg(long)]
        passphrase: Option<String>,
        /// Hand rotating OAuth accounts over to the LLM proxy host (see
        /// `ah credentials push --help`).
        #[arg(long)]
        include_rotating: bool,
        /// Limit the push direction to this account (`<agent>:<name>`, or
        /// `<name>` for every agent); repeatable (see `ah credentials push
        /// --help`).
        #[arg(long, value_name = "ACCOUNT")]
        account: Vec<String>,
    },
    /// Push the local vault's sealed objects to a server — the discoverable
    /// one-command form of `sync --push` ("upload my credentials to this
    /// server"). Ciphertext only; the server never sees the unseal key.
    ///
    /// Before uploading, every registry account whose sealed object is missing
    /// or out of date is (re)sealed, so credentials minted, imported or
    /// refreshed since are included. Rotating OAuth accounts (refresh-token
    /// based, e.g. a Claude/Codex/grok login) are never sealed or uploaded for
    /// every device, however they were stored, because two machines
    /// refreshing one such token invalidate it. `--include-rotating` hands
    /// one over to the LLM proxy host of this vault, and refuses it when
    /// there is none or the proxy cannot hold it.
    Push {
        /// Server (NAME from the `[servers.<name>]` catalog or a raw http(s)
        /// URL); defaults to the same resolution `ah login` uses.
        #[arg(long)]
        server: Option<String>,
        /// Vault passphrase (flag → AH_VAULT_PASSPHRASE → prompt).
        #[arg(long)]
        passphrase: Option<String>,
        /// Preview the push without changing anything.
        #[arg(long)]
        dry_run: bool,
        /// Hand rotating OAuth accounts over to the LLM proxy host of this
        /// vault; without one they are refused, never sealed for every device.
        /// Run on the LLM proxy's own credential store, it adopts the rotating
        /// logins already stored there (custody in place; asks on a terminal
        /// when the vault holds a copy sealed for every device).
        #[arg(long)]
        include_rotating: bool,
        /// Limit the push to this registry account (`<agent>:<name>`, or
        /// `<name>` for every agent): only it is sealed, handed over or
        /// adopted, and only its objects are uploaded. Repeatable.
        #[arg(long, value_name = "ACCOUNT")]
        account: Vec<String>,
        /// Seal a credential of this kind from standard input, then push. For
        /// `aws-provisioner`: `--account <label>` names the vault credential
        /// and `--from-stdin` is required; stdin carries one JSON document
        /// (see `specs/Cloud-VM-AWS-Account-Contract.md`, Credential
        /// details). The secret is never read from a file or an argument.
        #[arg(long, value_enum, requires = "from_stdin")]
        kind: Option<crate::credentials::aws_provisioner_cmd::PushKind>,
        /// Read the credential's JSON document from standard input.
        #[arg(long, requires = "kind")]
        from_stdin: bool,
    },
    /// Pull sealed objects from a server into the local vault — the
    /// discoverable one-command form of `sync --pull` — and add the pulled
    /// accounts to this device's credential registry, so `ah credentials list`
    /// shows them and `ah agent start --account` can use them. A local account
    /// changed since the last sync is only replaced when the pulled copy is
    /// fresher (last-writer-wins on `last_refresh` → expiry → mtime).
    Pull {
        /// Server (NAME from the `[servers.<name>]` catalog or a raw http(s) URL).
        #[arg(long)]
        server: Option<String>,
        /// Vault passphrase (flag → AH_VAULT_PASSPHRASE → prompt).
        #[arg(long)]
        passphrase: Option<String>,
        /// Preview the pull without changing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Enroll and manage per-account unattended-authentication factors (M3):
    /// TOTP seeds and AH-managed login passkeys, sealed under
    /// `SecretTier::TwoFactor` and synced fleet-wide. Never prints a seed/code.
    #[command(name = "2fa", subcommand)]
    Twofa(TwofaCommands),
    /// The `aws-provisioner` vault credential (an IAM user's access key or a
    /// Roles Anywhere certificate) from which launches mint short-lived AWS
    /// sessions: `add`, `show` and `rotate`. `push` and `pull` sync it like any
    /// sealed vault object. See `specs/Cloud-VM-AWS-Account-Contract.md`.
    #[command(name = "aws", subcommand)]
    Aws(crate::credentials::aws_provisioner_cmd::AwsCommands),
    /// Login mailboxes for forwarded provider login mail (Inbound Email M3B):
    /// `setup --mode manual`, `status`, `rotate`, `revoke` and `receive`.
    /// See `specs/Email-Login-Link-Forwarding.md`.
    #[command(name = "email-forwarding", subcommand)]
    EmailForwarding(crate::credentials::email_forwarding::EmailForwardingCommands),
    /// Establish the hard credentials a completed Add-account login asked
    /// for (Credential-Automation M17): an AH-managed passkey created at the
    /// provider and a TOTP seed captured from its authenticator setup — both
    /// in a browser window over the account's Agent Browser Profile, sealed
    /// in the vault — and the account's login mailbox. Consumes the login
    /// request's recorded intent only when every credential was established.
    /// Never prints a seed or key. See
    /// `specs/Hard-Credential-Enrollment-and-Transfer.md` § 1.5.1.
    Enroll {
        /// The options (boxed: they make the variant large).
        #[command(flatten)]
        args: Box<crate::credentials::enroll::EnrollArgs>,
    },
    /// Import passkeys into the vault and inspect the passkey policy
    /// (`specs/Passkey-Credential-Importer.md`). Off by default; never prints
    /// key material.
    #[command(subcommand)]
    Passkey(crate::credentials::passkey::PasskeyCommands),
}

/// The options of `ah credentials import`.
///
/// `ah credentials retire` (`specs/Vault-Account-Credentials-Operations.md`
/// § Retire and remove at both levels, decision Q89). Its own struct, so
/// that clap builds it in a separate stack frame.
#[derive(Debug, Clone, Args)]
pub struct RetireArgs {
    /// `<agent>:<name>` (or `<name>`, an alias too) for an account,
    /// `<agent>:<name>/<credential>` (its label or id) for one credential.
    pub selector: String,
    /// Retire a login another device holds without a confirmation on a
    /// terminal.
    #[arg(long)]
    pub force: bool,
    /// Emit JSON (also accepted before the subcommand).
    #[arg(long)]
    pub json: bool,
}

/// `ah credentials note` (RLP-AREQ7, `specs/CLI/credentials.md` § `ah
/// credentials note`). Its own struct, so that clap builds it in a separate
/// stack frame: the derived `augment_subcommands` of `CredentialCommands` is
/// the largest frame of the whole-CLI parse, and every option added inline to
/// it spends the debug test thread's 2 MiB stack budget
/// (`issues/2026-10-22-ah-cli-parsing-tests-overflow-their-test-thread-stack.org`).
#[derive(Debug, Clone, Args)]
pub struct NoteArgs {
    /// Account: `<agent>:<name>`, a registry name or an alias
    pub account: String,
    /// The note: one line of at most 500 characters. A new note replaces the
    /// old one.
    #[arg(required_unless_present = "clear", conflicts_with = "clear")]
    pub text: Option<String>,
    /// Remove the account's note
    #[arg(long)]
    pub clear: bool,
    /// Emit JSON instead of human output
    #[arg(long)]
    pub json: bool,
}

/// `ah credentials merge` (`specs/Vault-Account-Credentials.md` § Account
/// identity, rule 5 of decision Q82). Its own struct, so that clap builds it
/// in a separate stack frame.
#[derive(Debug, Clone, Args)]
pub struct MergeArgs {
    /// The account that is absorbed (`<agent>:<name>`); its name becomes an
    /// alias of the other.
    pub account: String,
    /// The account it is merged into.
    #[arg(long, value_name = "ACCOUNT")]
    pub into: String,
    /// Assert, without a terminal, that the two are one account when the
    /// identity of either is not read from claims.
    #[arg(long)]
    pub same_account: bool,
    /// Emit JSON (also accepted before the subcommand).
    #[arg(long)]
    pub json: bool,
}

/// `--same-account` of `add` and `login`
/// (`specs/Vault-Account-Credentials.md` § Account identity, rule 3 of
/// decision Q82), flattened so that clap builds it in a frame of its own.
#[derive(Debug, Clone, Default, Args)]
pub struct SameAccountArg {
    /// When NAME is an existing account and its identity, or the new
    /// login's, is not read from claims: assert, without a terminal, that
    /// the login is a sign-in to that account.
    #[arg(long)]
    pub same_account: bool,
}

/// What `mint` adds for an existing account (decision Q85), flattened so
/// that clap builds it in a frame of its own.
#[derive(Debug, Clone, Default, Args)]
pub struct MintIntoArgs {
    /// When `--account` is an existing account and its identity, or the new
    /// login's, is not read from claims: assert, without a terminal, that
    /// the login is a sign-in to that account.
    #[arg(long)]
    pub same_account: bool,
    /// Sign in with Codex's device-code flow (`--provider codex`): prints a
    /// verification URL and a one-time code to confirm on any device with a
    /// browser, and the token is issued to this device (for a device without
    /// a browser, the proxy host above all).
    #[arg(long)]
    pub device_code: bool,
}

/// A struct of its own, not inline variant fields, so that clap builds these
/// options in a separate stack frame (see the comment on `CredentialCommands`).
#[derive(Debug, Clone, Args)]
pub struct ImportArgs {
    /// Agent to import credentials for (omit when using `--service`)
    #[arg(value_enum)]
    pub agent: Option<AgentKind>,
    /// Account name/label (auto-generated when omitted)
    pub name: Option<String>,
    /// Store credentials encrypted at rest
    #[arg(long)]
    pub encrypted: bool,
    /// Passphrase to use for encryption (falls back to prompt)
    #[arg(long)]
    pub passphrase: Option<String>,
    /// Seal a named service credential for this service (e.g. `figma`)
    /// instead of an agent login. Requires `--credential` and `--kind`.
    #[arg(long, conflicts_with = "agent")]
    pub service: Option<String>,
    /// The service credential's name (e.g. `figma-pat`), with `--service`.
    #[arg(long)]
    pub credential: Option<String>,
    /// The service credential kind (with `--service`).
    #[arg(long, value_enum)]
    pub kind: Option<crate::credentials::service_credentials::ServiceKindArg>,
    /// Read the service secret from this file (with `--service`), or, with
    /// `import muse`, the Muse `auth.json` to import instead of Muse's own
    /// (`${XDG_CONFIG_HOME:-~/.config}/muse/auth.json`).
    #[arg(long)]
    pub secret_file: Option<PathBuf>,
    /// The secret material inline (with `--service`); falls back to
    /// `--secret-file` / `AH_SERVICE_SECRET` / prompt.
    #[arg(long)]
    pub secret: Option<String>,
    /// Vault passphrase for the service-credential seal (flag → AH_VAULT_PASSPHRASE → prompt).
    #[arg(long)]
    pub vault_passphrase: Option<String>,
    /// OAuth sign-in options for the OAuth connector services (with `--service`).
    #[command(flatten)]
    pub oauth: crate::credentials::service_oauth::OAuthAcquireArgs,

    /// Bulk-import authenticated personal browser profiles into distinct
    /// Agent Harbor accounts and managed Agent Browser Profiles (M20).
    /// With no value, pass `--all-profiles` or `--provider` to pick what to
    /// import; with a value, import one `Browser:Profile` (e.g.
    /// `--from-browser Chrome:Default`). See
    /// `specs/Credential-Minting-and-Sync.md`.
    #[arg(long, value_name = "BROWSER:PROFILE", num_args = 0..=1, default_missing_value = "")]
    pub from_browser: Option<String>,
    /// With `--from-browser`: import every discovered profile's importable
    /// provider sessions.
    #[arg(long)]
    pub all_profiles: bool,
    /// With `--from-browser`: restrict to one provider
    /// (`claude`, `chatgpt`, `cursor`, `gemini`, `grok`).
    #[arg(long, conflicts_with = "service")]
    pub provider: Option<String>,
    /// With `--from-browser`: re-read the recorded `sourceBrowserProfile`
    /// of every browser-imported profile and refresh its sealed session.
    #[arg(long)]
    pub refresh: bool,
    /// With `--from-browser`: resolve browser locations under this directory
    /// instead of the user's home (env: `AH_PERSONAL_BROWSER_HOME`).
    #[arg(long, value_name = "DIR")]
    pub browser_home: Option<PathBuf>,
    /// With `--from-browser`: show what would be imported without writing.
    #[arg(long)]
    pub dry_run: bool,
    /// With `--from-browser`: after the import, mint a CLI token for each
    /// newly imported claude pair by driving the consent page in that
    /// pair's own managed profile over CDP (one profile at a time), probe
    /// it, and report duplicate organizations. Needs `--consent-url`.
    #[arg(long)]
    pub mint_tokens: bool,
    #[command(flatten)]
    pub mint_cdp: crate::credentials::cdp_consent::CdpMintSettings,
    /// With `--from-browser`: emit the `ah-browser-import/v1` JSON document.
    /// Accepted here as well as before the subcommand, like `scan --json`.
    #[arg(long)]
    pub json: bool,
}

/// The options of `ah credentials refresh`.
///
/// A struct of its own, not inline variant fields, so that clap builds these
/// options in a separate stack frame (see the comment on `CredentialCommands`).
#[derive(Debug, Clone, Args)]
pub struct RefreshArgs {
    /// Account name or alias (omit when using `--service`)
    pub account: Option<String>,
    /// Refresh a **named service credential** (EX1) for this service (e.g.
    /// `figma`) instead of an agent login: drive the service's provider
    /// login through the real `ah browser`/`ah desktop` primitive to mint a
    /// fresh secret and seal it back into the vault via
    /// `seal_service_credential`. Requires `--credential`.
    #[arg(long, conflicts_with_all = ["account", "remote"])]
    pub service: Option<String>,
    /// The service credential's name to seal the refreshed secret under
    /// (e.g. `figma-pat`), with `--service`.
    #[arg(long)]
    pub credential: Option<String>,
    /// Username/email submitted to the service login page (with `--service`);
    /// falls back to `AH_SERVICE_LOGIN_USERNAME` / prompt.
    #[arg(long)]
    pub login_username: Option<String>,
    /// Password/secret submitted to the service login page (with `--service`);
    /// falls back to `AH_SERVICE_LOGIN_PASSWORD` / prompt.
    #[arg(long)]
    pub login_password: Option<String>,
    /// Login flow to drive (`native` runs the agent's own login; `web`
    /// routes the browser through an Agent Harbor browser profile).
    #[arg(long, value_enum, default_value_t = ReauthMethod::Native)]
    pub mode: ReauthMethod,
    /// Agent Harbor browser profile used by the web flow
    #[arg(long, default_value = "default")]
    pub browser_profile: String,
    /// Maximum time to wait for the login flow
    #[arg(long, default_value_t = 1800)]
    pub timeout_seconds: u64,
    /// Passphrase for encrypted accounts (credential at-rest encryption)
    #[arg(long)]
    pub passphrase: Option<String>,
    /// Vault passphrase used to unlock for the shared-credential re-sign +
    /// re-wrap (falls back to AH_VAULT_PASSPHRASE / prompt). Only needed when
    /// the account is shared to a team.
    #[arg(long)]
    pub vault_passphrase: Option<String>,
    /// Run the refresh adapter on a remote executor and drive it through the
    /// WebUI remote desktop (M9). Requires `--executor`.
    #[arg(long)]
    pub remote: bool,
    /// The executor id to run the adapter on (with `--remote`).
    #[arg(long)]
    pub executor: Option<String>,
    /// Base URL of the executor's refresh surface (with `--remote`). Falls
    /// back to `AH_EXECUTOR_REFRESH_URL`.
    #[arg(long)]
    pub executor_url: Option<String>,
}

/// `ah credentials 2fa …` — unattended-authentication factor enrollment (M3).
#[derive(Debug, Clone, Subcommand)]
pub enum TwofaCommands {
    /// Enroll a TOTP seed (Base32) for an account, sealed as a shared vault
    /// object. The seed is validated but never echoed.
    AddTotp {
        /// Account name or alias.
        account: String,
        /// A label distinguishing this factor (default: `totp`).
        #[arg(long, default_value = "totp")]
        label: String,
        /// The Base32 TOTP seed. Falls back to `AH_TOTP_SECRET` / an interactive
        /// prompt so it never lands in shell history.
        #[arg(long)]
        secret: Option<String>,
        /// Vault passphrase (flag → AH_VAULT_PASSPHRASE → prompt).
        #[arg(long)]
        vault_passphrase: Option<String>,
    },
    /// Mint an AH-managed login passkey for an account: seal the PRIVATE key and
    /// print the PUBLIC key + credential id for the user to register on their
    /// provider account ("add a passkey"). The private key never leaves the vault.
    AddPasskey {
        /// Account name or alias.
        account: String,
        /// A label distinguishing this factor (default: `passkey`).
        #[arg(long, default_value = "passkey")]
        label: String,
        /// The provider's relying-party id (e.g. `example.com`).
        #[arg(long)]
        rp_id: String,
        /// The origin bound into the ceremony (default: `https://<rp-id>`).
        #[arg(long)]
        origin: Option<String>,
        /// Vault passphrase (flag → AH_VAULT_PASSPHRASE → prompt).
        #[arg(long)]
        vault_passphrase: Option<String>,
    },
    /// List an account's enrolled factors (metadata only — never a seed/code).
    List {
        /// Account name or alias.
        account: String,
    },
    /// Remove an enrolled factor from an account.
    Remove {
        /// Account name or alias.
        account: String,
        /// The factor label to remove.
        label: String,
    },
}

/// `ah credentials device …` — vault device management (milestone M3).
#[derive(Debug, Clone, Subcommand)]
pub enum DeviceCommands {
    /// Enroll THIS host as a device of the vault that already exists on your
    /// other machines: generate this device's keys, ask the server's blind
    /// relay for an approval, wait for you to approve it on an enrolled device
    /// (`device approve <FINGERPRINT>`), then join, unlock and pull. Needs
    /// `ah login` (or a catalog server) first. The vault stays protected by a
    /// passphrase of this device's own. A host holding only a copy of the
    /// vault (`umk.json`, no device record) enrolls into that vault the same
    /// way.
    Enroll {
        /// Server to enroll against (a `[servers.<name>]` entry or URL)
        #[arg(long)]
        server: Option<String>,
        /// Human-readable name of this device (default: this host's hostname)
        #[arg(long)]
        device_name: Option<String>,
        /// Passphrase to protect the vault on this device (falls back to
        /// AH_VAULT_PASSPHRASE / prompt)
        #[arg(long)]
        passphrase: Option<String>,
        /// Seconds to wait for the approval
        #[arg(long, default_value_t = 900)]
        wait: u64,
        /// The vault fingerprint to require (as `device list` shows it on an
        /// enrolled device); a grant from another vault is refused
        #[arg(long)]
        vault_fingerprint: Option<String>,
        /// Join only: skip the pull of the vault's credentials
        #[arg(long)]
        no_pull: bool,
    },
    /// List the device enrollment requests waiting for approval
    Pending {
        /// Server whose relay to read
        #[arg(long)]
        server: Option<String>,
    },
    /// Approve a pending device enrollment by the fingerprint the joining
    /// device shows. Run on an enrolled device; this wraps the vault key to the
    /// new device, so compare the fingerprint with the joining screen first.
    Approve {
        /// The joining device's fingerprint (at least its first 16 hex digits)
        fingerprint: String,
        /// Server whose relay to use
        #[arg(long)]
        server: Option<String>,
        /// Vault passphrase (falls back to AH_VAULT_PASSPHRASE / OS keystore / prompt)
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// List the enrolled devices for this vault
    List,
    /// Rename an enrolled device (metadata only)
    Rename {
        /// Device id (as shown by `list`)
        id: String,
        /// New human-readable name
        name: String,
    },
    /// Revoke an enrolled device. This drops the device's wrapped UMK AND
    /// rotates the UMK (re-wrapping every secret + the remaining devices), so a
    /// passphrase is required to re-derive the unlock key.
    Revoke {
        /// Device id (as shown by `list`)
        id: String,
        /// Vault passphrase (falls back to AH_VAULT_PASSPHRASE / prompt)
        #[arg(long)]
        passphrase: Option<String>,
    },
}

/// `ah credentials unlock-method …` — manage the co-enrolled unlock backends
/// (milestone M5).
#[derive(Debug, Clone, Subcommand)]
pub enum UnlockMethodCommands {
    /// Show the enrolled unlock methods + the recommended `auto` selection on
    /// this host.
    Show,
    /// Enroll (or re-enroll) an additional unlock backend, or record `auto`/
    /// `password` as the preferred method. Co-enrolling `passkey` requires a
    /// non-hardware fallback (the passphrase path) to remain enrolled.
    ///
    /// Once `os-keychain` is enrolled, commands that open the vault unlock it
    /// from the OS keystore (macOS Keychain, Windows Credential Manager, or the
    /// Linux Secret Service in builds with the `vault-os-keychain` feature)
    /// without prompting. `set password` keeps the enrollment but makes the
    /// passphrase the preferred path again.
    Set {
        /// Method to set/enroll (auto|password|os-keychain|tpm|passkey).
        method: String,
        /// Vault passphrase (needed to unlock so the UMK can be re-wrapped to
        /// the new backend). Flag → AH_VAULT_PASSPHRASE → prompt.
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Rotate a backend's wrapping key (mint a fresh RUK for the keystore/TPM,
    /// or a fresh PRF salt for passkey) and re-wrap the UMK under it.
    Rotate {
        /// Method to rotate (os-keychain|tpm|passkey).
        method: String,
        /// Vault passphrase to unlock for the re-wrap.
        #[arg(long)]
        passphrase: Option<String>,
    },
}

/// `ah credentials passphrase …` — the vault passphrase of this device
/// (CRED-AREQ12, `specs/CLI/credentials.md` § ah credentials passphrase change).
#[derive(Debug, Clone, Subcommand)]
pub enum PassphraseCommands {
    /// Change the passphrase that protects this device's copy of the vault.
    ///
    /// Re-wraps everything on this store the current passphrase protects (the
    /// vault key, this device's keys, the 2FA factors and the credentials
    /// encrypted under it) under the new one, all or nothing. The vault's
    /// contents, its other unlock methods, the server and the other devices
    /// are not changed. The new passphrase is typed twice without echo, or
    /// read from a file or stdin; never from an argument. Never writes a
    /// passphrase source: one that supplied the current passphrase is
    /// reported as stale.
    Change {
        /// The current passphrase (step 1 of the VAULT UNLOCK ORDER; else
        /// AH_VAULT_PASSPHRASE, AH_VAULT_PASSPHRASE_FILE, the systemd
        /// credential, the default file without AH_HOME, then the prompt).
        #[arg(long)]
        passphrase: Option<String>,
        /// Read the new passphrase from this file (trailing line terminators
        /// removed).
        #[arg(long, value_name = "PATH", conflicts_with = "new_passphrase_stdin")]
        new_passphrase_file: Option<PathBuf>,
        /// Read the new passphrase from the first line of stdin (refused on a
        /// terminal).
        #[arg(long)]
        new_passphrase_stdin: bool,
        /// Print the report as JSON (also accepted before the subcommand).
        #[arg(long)]
        json: bool,
    },
}

/// `ah credentials recovery …` — Emergency Kit, Shamir shards, org escrow (M11).
#[derive(Debug, Clone, Subcommand)]
pub enum RecoveryCommands {
    /// Generate + show the Emergency Kit recovery key (ONCE) and wrap the UMK
    /// under it. Store the printed recovery key offline; it lets a fresh device
    /// recover access with no server-side decryption.
    Export {
        /// Vault passphrase to unlock for the export (flag → AH_VAULT_PASSPHRASE
        /// → prompt).
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Roll the recovery key: re-wrap the UMK under a fresh recovery key,
    /// invalidate the old Emergency Kit, and drop any prior Shamir shards.
    Rotate {
        /// Vault passphrase to unlock for the rotation.
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Split the recovery key into `n` Shamir shares (threshold `k`) and encrypt
    /// each to a custodian's X25519 public key. Any `k` custodians reconstruct;
    /// `k-1` reveal nothing.
    Shard {
        /// Reconstruction threshold `k`.
        #[arg(long)]
        threshold: u8,
        /// Total number of custodian shares `n`.
        #[arg(long = "of")]
        of: u8,
        /// A custodian as `label=hex-x25519-public`, repeated `n` times.
        #[arg(long = "custodian", value_name = "LABEL=HEXPUB")]
        custodians: Vec<String>,
        /// The recovery key (Emergency Kit hex string). Flag →
        /// AH_VAULT_RECOVERY_KEY → prompt.
        #[arg(long)]
        recovery_key: Option<String>,
    },
    /// Enable opt-in organizational escrow (wrap the UMK to an org recovery
    /// public key). This CHANGES THE TRUST MODEL: the org admin becomes a
    /// decryption path. Off by default; the action is audited.
    OrgEscrowEnable {
        /// A label for the org / policy owning the escrow key.
        #[arg(long)]
        org_id: String,
        /// The org recovery X25519 public key (hex).
        #[arg(long)]
        org_public: String,
        /// Vault passphrase to unlock for the wrap.
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Disable organizational escrow (remove the admin decryption path).
    OrgEscrowDisable,
    /// Show the current recovery status (Emergency Kit id, shard policy, whether
    /// org escrow is enabled) and the audit trail.
    Status,
}

#[derive(Debug, Clone, ValueEnum)]
pub enum AgentKind {
    Codex,
    Claude,
    Cursor,
    Gemini,
    Grok,
    #[value(name = "agy")]
    Agy,
    #[value(name = "antigravity")]
    Antigravity,
    /// OpenCode: `import` reads its `auth.json` (or `OPENCODE_AUTH_CONTENT`)
    /// and stores one account per login it can serve; `add` is not
    /// supported (sign in with `opencode auth login`, then import).
    Opencode,
    /// Amp: `add` stores an API key (`sgamp_…`, from `AMP_API_KEY` or typed
    /// on a terminal); `import` reads Amp's `secrets.json` (an OAuth login
    /// only on the remote LLM proxy host, which takes it into custody).
    Amp,
    /// Goose: `add` stores one API-key provider's key from the environment
    /// (`GOOSE_PROVIDER`, `<PROVIDER>_API_KEY`, `GOOSE_MODEL`); `import` reads
    /// Goose's configured provider and its key (environment, `secrets.yaml`,
    /// OS keyring).
    Goose,
    /// Qwen Code: `add` stores `OPENAI_API_KEY` for `OPENAI_BASE_URL`
    /// (default DashScope's); `import` reads `settings.json` `security.auth`.
    Qwen,
    /// GitHub Copilot CLI: `add` stores the GitHub token of
    /// `COPILOT_GITHUB_TOKEN` / `GH_TOKEN` / `GITHUB_TOKEN`; `import` reads
    /// Copilot's plaintext `config.json` login.
    Copilot,
    /// Muse Code: `add` stores a Meta API key read from stdin (or typed
    /// without echo); `import` reads Muse's file-backend `auth.json`
    /// (`${XDG_CONFIG_HOME:-~/.config}/muse/auth.json`, or `--secret-file`):
    /// an API key, or a Meta-account login that stays on this device.
    Muse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ReauthMethod {
    /// Run the agent's native login flow as before
    Native,
    /// Route browser-based login through an Agent Harbor browser profile
    Web,
}

impl From<ReauthMethod> for crate::credentials::refresh_adapter::RefreshMode {
    fn from(m: ReauthMethod) -> Self {
        match m {
            ReauthMethod::Native => Self::Native,
            ReauthMethod::Web => Self::Web,
        }
    }
}

/// The credentials configuration of a resolved CLI configuration, shared by
/// `ah credentials` and `ah accounts`.
pub(crate) fn credentials_config_for(config: &ConfigResult) -> Result<CredentialsConfig> {
    let mut credentials_config = CredentialsConfig::from_resolved_config(
        &config.resolved_json,
        &config.provenance,
        config::base_config_dir(&config.paths),
    )?;

    // Ensure AH_HOME override in tests still works for storage resolution
    if credentials_config.base_config_dir.is_none() {
        credentials_config.base_config_dir = Some(config::base_config_dir(&config.paths));
    }

    refuse_real_credential_store_under_test_harness(&config.paths, &credentials_config)?;

    Ok(credentials_config)
}

/// CRED-AREQ10 (`specs/Credential-Automation.md`), extended to the CLI entry
/// point `ah_credentials::CredentialsConfig::storage_dir()`'s own guard
/// cannot see.
///
/// That guard only fires on `storage_dir()`'s *fourth* priority branch,
/// reached only when nothing at all (no `storage_path`, no `AH_HOME`, no
/// `base_config_dir`) was supplied. [`credentials_config_for`] — every real
/// `ah credentials`/`ah accounts` invocation's entry point — always supplies
/// a `base_config_dir` ([`config::base_config_dir`], derived from
/// config-core's resolved user config path), so it always lands on the
/// *third* priority instead and never reaches that guard. This was CSTI1's
/// own documented gap
/// (`milestones/2026-11-05-Fleet-Credential-Store-Test-Isolation.milestones.org`):
/// closing it from inside `ah-credentials` itself would need a literal
/// comparison against the real OS user's home, which that crate cannot reach
/// without a dependency cycle on `ah-core` (`ah-core` already depends on
/// `ah-credentials`). No such cycle exists here: `ah-cli` already depends on
/// both `ah-domain-types` (the harness detection) and `config-core` (the
/// classification of *why* the user config path resolved where it did), so
/// the same refusal can be applied at this call site instead.
///
/// Refuses exactly when nothing redirected the resolution away from the real,
/// on-device default: no `credentials.storage-path`, no `AH_HOME`, and
/// config-core's own reason for `paths`'s user config location is
/// [`PlatformDefault`][config_core::paths::UserConfigLocationReason::PlatformDefault]
/// — neither `AH_USER_CONFIG_LOCATION` nor the system config's
/// `user-config-location` key chose it. That mirrors exactly what
/// `storage_dir()`'s own guard means by "nothing isolated this call": a
/// caller that redirected any one of these made a deliberate resolution
/// decision this does not second-guess, same as the narrower branch.
fn refuse_real_credential_store_under_test_harness(
    paths: &config_core::paths::Paths,
    credentials_config: &CredentialsConfig,
) -> Result<()> {
    if !ah_domain_types::test_harness::under_test_harness() {
        return Ok(());
    }
    if std::env::var(ah_credentials::config::REAL_CREDENTIAL_STORE_TEST_OVERRIDE_ENV).as_deref()
        == Ok(ah_credentials::config::REAL_CREDENTIAL_STORE_TEST_OVERRIDE_SENTINEL)
    {
        return Ok(());
    }
    if credentials_config.storage_path.is_some() {
        return Ok(()); // an explicit storage path is a deliberate redirect
    }
    if std::env::var("AH_HOME").is_ok_and(|v| !v.is_empty()) {
        return Ok(()); // AH_HOME already redirects storage_dir() itself
    }
    let (_, reason) = config_core::paths::resolve_user_config_path_with_reason(&paths.system);
    if !matches!(
        reason,
        config_core::paths::UserConfigLocationReason::PlatformDefault
    ) {
        return Ok(()); // AH_USER_CONFIG_LOCATION / the system key redirected it
    }
    anyhow::bail!(
        "refusing to resolve the real, on-device credential store \
         (~/.config/agent-harbor/credentials or its platform equivalent) from what looks like a \
         test/automation harness (CRED-AREQ10, specs/Credential-Automation.md). Nothing isolated \
         this call: set `credentials.storage-path`, `AH_HOME`, or `AH_USER_CONFIG_LOCATION` so the \
         real on-device store is never touched by an unattended run. If this run genuinely means to \
         use the real on-device store, set \
         `{env}={sentinel}`.",
        env = ah_credentials::config::REAL_CREDENTIAL_STORE_TEST_OVERRIDE_ENV,
        sentinel = ah_credentials::config::REAL_CREDENTIAL_STORE_TEST_OVERRIDE_SENTINEL,
    )
}

impl CredentialsArgs {
    /// Execute the credential command set.
    pub async fn run(self, config: &ConfigResult) -> Result<()> {
        let credentials_config = credentials_config_for(config)?;

        match self.command {
            CredentialCommands::Mint {
                provider,
                account,
                vault_passphrase,
                claude_bin,
                from_stdin,
                from_file,
                encrypted,
                browser_cmd,
                browser_profile,
                profile_dir,
                cdp,
                full_login,
                expect_account_fingerprint,
                full_login_endpoints,
                into,
            } => {
                let cdp = match (browser_profile, profile_dir) {
                    (Some(name), _) => Some(crate::credentials::mint::CdpMintRequest {
                        source: crate::credentials::cdp_consent::ProfileSource::Managed(name),
                        settings: cdp,
                    }),
                    (None, Some(dir)) => Some(crate::credentials::mint::CdpMintRequest {
                        source: crate::credentials::cdp_consent::ProfileSource::Dir(dir),
                        settings: cdp,
                    }),
                    (None, None) => None,
                };
                crate::credentials::mint::run_mint(
                    &credentials_config,
                    crate::credentials::mint::MintArgs {
                        provider,
                        account,
                        vault_passphrase,
                        claude_bin,
                        from_stdin,
                        from_file,
                        encrypted,
                        browser_cmd,
                        cdp,
                        full_login: full_login.then_some(crate::credentials::mint::FullLoginMint {
                            expect_account_fingerprint,
                            endpoints: full_login_endpoints,
                        }),
                        same_account: into.same_account,
                        device_code: into.device_code,
                        ui_to_stderr: false,
                    },
                )
                .await?;
                Ok(())
            }
            CredentialCommands::Login(login_args) => {
                crate::credentials::login::run_login(&credentials_config, login_args, self.json)
                    .await
            }
            CredentialCommands::Scan {
                browsers,
                browser_home,
                json,
            } => crate::credentials::scan::run_scan(crate::credentials::scan::ScanArgs {
                browsers,
                browser_home,
                json: self.json || json,
            }),
            CredentialCommands::Add {
                agent,
                name,
                encrypted,
                passphrase,
                service,
                credential,
                kind,
                secret,
                vault_passphrase,
                oauth,
                same_account,
            } => {
                if let Some(service) = service {
                    if crate::credentials::service_credentials::is_oauth_sign_in(
                        &service, kind, &secret, &None,
                    ) {
                        return crate::credentials::service_credentials::acquire_oauth_service_credential(
                            &credentials_config,
                            oauth_request(service, credential, oauth)?,
                            vault_passphrase,
                            self.json,
                            "added",
                        )
                        .await;
                    }
                    let input = resolve_service_input(
                        service,
                        credential,
                        kind,
                        resolve_service_secret(secret, None)?,
                        oauth.egress_hosts,
                    )?;
                    crate::credentials::service_credentials::add_service_credential(
                        &credentials_config,
                        input,
                        vault_passphrase,
                        self.json,
                        "added",
                    )
                } else {
                    let agent = agent.ok_or_else(|| {
                        anyhow::anyhow!(
                            "`add` requires an agent (or `--service <name>` for a service credential)"
                        )
                    })?;
                    let pass =
                        maybe_prompt_passphrase(passphrase, encrypted, "Enter passphrase: ")?;
                    add_account(
                        agent,
                        name,
                        encrypted,
                        pass.as_deref(),
                        vault_passphrase,
                        &credentials_config,
                        self.json,
                        same_account.same_account,
                    )
                    .await
                }
            }
            CredentialCommands::Import {
                args:
                    ImportArgs {
                        agent,
                        name,
                        encrypted,
                        passphrase,
                        service,
                        credential,
                        kind,
                        secret_file,
                        secret,
                        vault_passphrase,
                        oauth,
                        from_browser,
                        all_profiles,
                        provider,
                        refresh,
                        browser_home,
                        dry_run,
                        mint_tokens,
                        mint_cdp,
                        json,
                    },
            } => {
                if let Some(from_browser) = from_browser {
                    if agent.is_some() || name.is_some() || service.is_some() {
                        anyhow::bail!(
                            "`import --from-browser` imports browser sessions; it takes no agent, \
                             account name or `--service`"
                        );
                    }
                    // `--from-browser` with a value is the `Browser:Profile`
                    // selector; the empty default value means "no selector".
                    let selector = (!from_browser.is_empty()).then_some(from_browser);
                    return crate::credentials::import_browser::run_import_from_browser(
                        &credentials_config,
                        crate::credentials::import_browser::ImportFromBrowserArgs {
                            selector,
                            all_profiles,
                            provider,
                            refresh,
                            browser_home,
                            vault_passphrase,
                            dry_run,
                            mint_tokens,
                            mint_cdp,
                            json: json || self.json,
                        },
                    )
                    .await;
                }
                if let Some(service) = service {
                    if crate::credentials::service_credentials::is_oauth_sign_in(
                        &service,
                        kind,
                        &secret,
                        &secret_file,
                    ) {
                        return crate::credentials::service_credentials::acquire_oauth_service_credential(
                            &credentials_config,
                            oauth_request(service, credential, oauth)?,
                            vault_passphrase,
                            self.json,
                            "imported",
                        )
                        .await;
                    }
                    let input = resolve_service_input(
                        service,
                        credential,
                        kind,
                        resolve_service_secret(secret, secret_file)?,
                        oauth.egress_hosts,
                    )?;
                    crate::credentials::service_credentials::add_service_credential(
                        &credentials_config,
                        input,
                        vault_passphrase,
                        self.json,
                        "imported",
                    )
                } else {
                    let agent = agent.ok_or_else(|| {
                        anyhow::anyhow!(
                            "`import` requires an agent (or `--service <name>` for a service credential)"
                        )
                    })?;
                    // `--secret-file` names Muse's `auth.json` for `import muse`;
                    // any other agent reads its own login, so the flag would
                    // be ignored there: refuse it rather than import another
                    // login than the one the operator named.
                    if secret_file.is_some() && !matches!(agent, AgentKind::Muse) {
                        anyhow::bail!(
                            "`--secret-file` is read with `--service`, or as Muse's auth.json \
                             with `import muse`; `import {}` reads the agent's own login",
                            agent_kind_to_software(&agent).cli_arg()
                        );
                    }
                    let pass =
                        maybe_prompt_passphrase(passphrase, encrypted, "Enter passphrase: ")?;
                    import_account(
                        agent,
                        name,
                        ImportOptions {
                            encrypted,
                            passphrase: pass.as_deref(),
                            vault_passphrase,
                            json_output: self.json,
                            source_file: secret_file.as_deref(),
                        },
                        &credentials_config,
                    )
                    .await
                }
            }
            CredentialCommands::Resolve {
                agent,
                repos,
                profile,
                explain,
                json,
            } => {
                resolve_repo_llm_policy(
                    &credentials_config,
                    agent.as_deref(),
                    &repos,
                    profile.as_deref(),
                    explain,
                    json || self.json,
                )
                .await
            }
            CredentialCommands::List { services } => {
                if services {
                    crate::credentials::service_credentials::list_service_credentials(
                        &credentials_config,
                        self.json,
                    )
                } else {
                    list_accounts(&credentials_config, self.json, self.compact).await
                }
            }
            CredentialCommands::Status {
                account,
                provider,
                agent,
                sort,
                hub,
                json,
                watch,
                refresh,
                timeout_seconds,
                history,
                since,
                scope,
                limit,
            } => {
                let history = history
                    .map(|window| {
                        crate::credentials::status::HistoryRequest::parse(
                            &window,
                            scope,
                            since.as_deref(),
                            limit,
                            chrono::Utc::now().timestamp_millis(),
                        )
                    })
                    .transpose()?;
                crate::credentials::status::run_status(
                    &credentials_config,
                    crate::credentials::status::StatusOptions {
                        account,
                        provider,
                        agent,
                        sort: sort.into(),
                        hub,
                        dense: false,
                        json: json || self.json,
                        watch,
                        refresh,
                        refresh_timeout: std::time::Duration::from_secs(timeout_seconds),
                        history,
                    },
                )
                .await
            }
            CredentialCommands::Remove {
                account,
                service,
                force,
                json,
            } => {
                if let Some(service) = service {
                    crate::credentials::service_credentials::remove_service_credential(
                        &credentials_config,
                        &account,
                        &service,
                        self.json || json,
                    )
                } else {
                    remove_account_revoking_first(
                        config,
                        &credentials_config,
                        &account,
                        force,
                        self.json || json,
                    )
                    .await
                }
            }
            CredentialCommands::Retire(RetireArgs {
                selector,
                force,
                json,
            }) => {
                crate::credentials::vault_accounts::run_lifecycle_command(
                    &credentials_config,
                    &selector,
                    ah_credentials::vault_account::EntryState::Retired,
                    force,
                    self.json || json,
                )
                .await?;
                Ok(())
            }
            CredentialCommands::Disable(args) => {
                crate::credentials::standing_cmd::run_disable(
                    config,
                    &credentials_config,
                    args,
                    self.json,
                )
                .await
            }
            CredentialCommands::Enable(args) => {
                crate::credentials::standing_cmd::run_enable(
                    config,
                    &credentials_config,
                    args,
                    self.json,
                )
                .await
            }
            CredentialCommands::Merge(MergeArgs {
                account,
                into,
                same_account,
                json,
            }) => {
                crate::credentials::vault_accounts::run_merge_command(
                    &credentials_config,
                    &account,
                    &into,
                    same_account,
                    self.json || json,
                )
                .await
            }
            CredentialCommands::EmailForwarding(command) => {
                crate::credentials::email_forwarding::run_email_forwarding(
                    config,
                    &credentials_config,
                    command,
                    self.json,
                )
                .await
            }
            CredentialCommands::Enroll { mut args } => {
                args.json |= self.json;
                crate::credentials::enroll::run_enroll(config, &credentials_config, *args).await
            }
            CredentialCommands::Passkey(command) => {
                crate::credentials::passkey::run_passkey(&credentials_config, command, self.json)
                    .await
            }
            CredentialCommands::Verify {
                account,
                passphrase,
                json,
                method,
                browser_profile,
                timeout_seconds,
            } => {
                verify_account(
                    &credentials_config,
                    &account,
                    passphrase.as_deref(),
                    method,
                    &browser_profile,
                    timeout_seconds,
                    self.json || json,
                )
                .await
            }
            CredentialCommands::Note(NoteArgs {
                account,
                text,
                clear,
                json,
            }) => {
                note_account(
                    &credentials_config,
                    &account,
                    if clear { None } else { text.as_deref() },
                    self.json || json,
                )
                .await
            }
            CredentialCommands::RefreshUsage {
                account,
                // Accepted and ignored (`specs/Account-Limits-Dashboard.md`
                // § CLI): the foreground loop it selected against is gone.
                once: _,
                fixture_json,
                json,
                timeout_seconds,
            } => match fixture_json {
                Some(fixture_json) => {
                    crate::credentials::usage_refresh::record_fixture_usage(
                        &credentials_config,
                        account.as_deref(),
                        &fixture_json,
                        self.json || json,
                    )
                    .await
                }
                None => {
                    crate::credentials::status::run_status(
                        &credentials_config,
                        crate::credentials::status::StatusOptions {
                            account,
                            provider: None,
                            agent: None,
                            sort: crate::credentials::status::LimitsSort::Provider,
                            hub: Default::default(),
                            dense: false,
                            json: self.json || json,
                            watch: false,
                            refresh: true,
                            refresh_timeout: std::time::Duration::from_secs(timeout_seconds),
                            history: None,
                        },
                    )
                    .await
                }
            },
            CredentialCommands::Relogin {
                account,
                args,
                reset_backoff,
            } => {
                crate::credentials::full_login::run_relogin_command(
                    config,
                    &credentials_config,
                    &account,
                    *args,
                    reset_backoff,
                    self.json,
                )
                .await
            }
            CredentialCommands::Materialize { account, args } => {
                crate::credentials::full_login::run_materialize_command(
                    config,
                    &credentials_config,
                    &account,
                    *args,
                    self.json,
                )
                .await
            }
            CredentialCommands::Reauth {
                account,
                passphrase,
                method,
                browser_profile,
                timeout_seconds,
                allow_kind_change,
                claude_bin,
            } => {
                reauth_account(
                    &credentials_config,
                    &account,
                    passphrase.as_deref(),
                    method,
                    &browser_profile,
                    timeout_seconds,
                    ReauthOptions {
                        allow_kind_change,
                        claude_bin: &claude_bin,
                        json: self.json,
                    },
                )
                .await
            }
            CredentialCommands::Refresh {
                args:
                    RefreshArgs {
                        account,
                        service,
                        credential,
                        login_username,
                        login_password,
                        mode,
                        browser_profile,
                        timeout_seconds,
                        passphrase,
                        vault_passphrase,
                        remote,
                        executor,
                        executor_url,
                    },
            } => {
                if let Some(service) = service {
                    // Service-keyed refresh (EX1): mint a named service secret via
                    // the provider login and seal it back into the vault.
                    let name = credential.ok_or_else(|| {
                        anyhow::anyhow!(
                            "--service requires --credential <name> (e.g. --credential figma-pat)"
                        )
                    })?;
                    let input = crate::credentials::refresh_adapter::LoginInput {
                        username: resolve_login_field(
                            login_username,
                            "AH_SERVICE_LOGIN_USERNAME",
                            "Service login username: ",
                            LoginField::Username,
                        )?,
                        password: resolve_login_field(
                            login_password,
                            "AH_SERVICE_LOGIN_PASSWORD",
                            "Service login password: ",
                            LoginField::Password,
                        )?,
                    };
                    return crate::credentials::refresh::run_service_refresh(
                        &credentials_config,
                        &service,
                        &name,
                        &browser_profile,
                        input,
                        vault_passphrase.as_deref(),
                        self.json,
                    )
                    .await;
                }
                let account = account.ok_or_else(|| {
                    anyhow::anyhow!(
                        "`refresh` requires an account (or `--service <name>` for a service credential)"
                    )
                })?;
                if remote {
                    let executor_id = executor
                        .ok_or_else(|| anyhow::anyhow!("--remote requires --executor <id>"))?;
                    let base_url = executor_url
                        .or_else(|| std::env::var("AH_EXECUTOR_REFRESH_URL").ok())
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "--remote requires --executor-url or AH_EXECUTOR_REFRESH_URL"
                            )
                        })?;
                    let bearer = ah_proc_contain::server_secrets::var("AH_PLATFORM_TOKEN").ok();
                    let endpoint = crate::credentials::remote_refresh::HttpExecutorEndpoint::new(
                        executor_id.clone(),
                        base_url,
                        bearer,
                    );
                    crate::credentials::remote_refresh::run_remote_refresh(
                        &credentials_config,
                        &endpoint,
                        &account,
                        &executor_id,
                        mode.into(),
                        passphrase.as_deref(),
                        vault_passphrase.as_deref(),
                        self.json,
                    )
                    .await
                } else {
                    crate::credentials::refresh::run_refresh(
                        &credentials_config,
                        &account,
                        mode.into(),
                        &browser_profile,
                        timeout_seconds,
                        passphrase.as_deref(),
                        vault_passphrase.as_deref(),
                        self.json,
                    )
                    .await
                }
            }
            CredentialCommands::Encrypt {
                account,
                passphrase,
            } => {
                let pass = maybe_prompt_passphrase(passphrase, true, "Encryption passphrase: ")?;
                encrypt_account(&credentials_config, &account, pass.as_deref(), self.json).await
            }
            CredentialCommands::Decrypt {
                account,
                passphrase,
            } => {
                let pass = maybe_prompt_passphrase(passphrase, true, "Decryption passphrase: ")?;
                decrypt_account(&credentials_config, &account, pass.as_deref(), self.json).await
            }
            CredentialCommands::EncryptStatus { account } => {
                encrypt_status(
                    &credentials_config,
                    account.as_deref(),
                    self.json,
                    self.compact,
                )
                .await
            }
            CredentialCommands::Device { command } => {
                run_device_command(config, &credentials_config, command, self.json).await
            }
            CredentialCommands::Sync {
                push,
                pull,
                status,
                dry_run,
                server,
                passphrase,
                include_rotating,
                account,
            } => {
                crate::credentials::sync::run_sync_command(
                    config,
                    &credentials_config,
                    crate::credentials::sync::SyncArgs {
                        push,
                        pull,
                        status,
                        dry_run,
                        server,
                        passphrase,
                        json: self.json,
                        include_rotating,
                        accounts: account,
                    },
                )
                .await
            }
            CredentialCommands::Push {
                server,
                passphrase,
                dry_run,
                include_rotating,
                account,
                kind,
                from_stdin,
            } => {
                if let (Some(kind), true) = (kind, from_stdin) {
                    // Seal the credential from stdin first (nothing is sealed
                    // by a dry run), then push as usual.
                    crate::credentials::aws_provisioner_cmd::seal_for_push(
                        &credentials_config,
                        kind,
                        &account,
                        passphrase.clone(),
                        dry_run,
                        self.json,
                    )?;
                }
                crate::credentials::sync::run_sync_command(
                    config,
                    &credentials_config,
                    crate::credentials::sync::SyncArgs {
                        push: true,
                        pull: false,
                        status: false,
                        dry_run,
                        server,
                        passphrase,
                        json: self.json,
                        include_rotating,
                        // With `--kind` the `--account` is the new credential's
                        // vault label, not a registry account to filter on.
                        accounts: if kind.is_some() { Vec::new() } else { account },
                    },
                )
                .await
            }
            CredentialCommands::Pull {
                server,
                passphrase,
                dry_run,
            } => {
                crate::credentials::sync::run_sync_command(
                    config,
                    &credentials_config,
                    crate::credentials::sync::SyncArgs {
                        push: false,
                        pull: true,
                        status: false,
                        dry_run,
                        server,
                        passphrase,
                        json: self.json,
                        include_rotating: false,
                        accounts: Vec::new(),
                    },
                )
                .await
            }
            CredentialCommands::UnlockMethod { command } => {
                run_unlock_method_command(&credentials_config, command, self.json)
            }
            CredentialCommands::Init {
                passphrase,
                device_name,
            } => run_init_command(&credentials_config, passphrase, device_name, self.json),
            CredentialCommands::Unlock {
                method,
                passphrase,
                remember,
            } => run_unlock_command(
                &credentials_config,
                &method,
                passphrase,
                remember,
                self.json,
            ),
            CredentialCommands::Lock => run_lock_command(&credentials_config, self.json),
            CredentialCommands::Passphrase {
                command:
                    PassphraseCommands::Change {
                        passphrase,
                        new_passphrase_file,
                        new_passphrase_stdin,
                        json,
                    },
            } => {
                use crate::credentials::passphrase_change::{
                    NewPassphraseFrom, run_passphrase_change,
                };
                let new_from = match (new_passphrase_file, new_passphrase_stdin) {
                    (Some(path), _) => NewPassphraseFrom::File(path),
                    (None, true) => NewPassphraseFrom::Stdin,
                    (None, false) => NewPassphraseFrom::Prompt,
                };
                run_passphrase_change(&credentials_config, passphrase, new_from, self.json || json)
            }
            CredentialCommands::Recovery { command } => {
                run_recovery_command(&credentials_config, command, self.json)
            }
            CredentialCommands::Share {
                account,
                team,
                refresher,
                server,
                passphrase,
            } => {
                crate::credentials::share::run_share(
                    config,
                    &credentials_config,
                    &account,
                    &team,
                    refresher.as_deref(),
                    server.as_deref(),
                    passphrase,
                    self.json,
                )
                .await
            }
            CredentialCommands::Unshare { account, team } => {
                crate::credentials::share::run_unshare(
                    &credentials_config,
                    &account,
                    &team,
                    self.json,
                )
                .await
            }
            CredentialCommands::Twofa(command) => {
                run_twofa_command(&credentials_config, command, self.json).await
            }
            CredentialCommands::Aws(command) => {
                crate::credentials::aws_provisioner_cmd::run(
                    &credentials_config,
                    command,
                    self.json,
                )
                .await
            }
        }
    }
}

/// Dispatch `ah credentials 2fa add-totp|add-passkey|list|remove` against the
/// vault-backed factor store (M3).
async fn run_twofa_command(
    config: &CredentialsConfig,
    command: TwofaCommands,
    json: bool,
) -> Result<()> {
    use ah_credentials::two_factor::{ManagedPasskeyCredential, VaultTwoFactorStore};

    match command {
        TwofaCommands::AddTotp {
            account,
            label,
            secret,
            vault_passphrase,
        } => {
            validate_account_name(&account)
                .map_err(|e| anyhow::anyhow!("invalid account name '{account}': {e}"))?;
            // The 2FA factor store encrypts each factor under the passphrase
            // itself (not the vault UMK), so an OS-keystore unlock cannot open
            // it: the passphrase is genuinely required here.
            let passphrase = resolve_vault_passphrase(vault_passphrase)?;
            let seed = match secret {
                Some(s) => s,
                None => match ah_proc_contain::server_secrets::var("AH_TOTP_SECRET") {
                    Ok(v) if !v.is_empty() => v,
                    _ => {
                        prompt_secret_text("TOTP seed (Base32): ", "TOTP seed")?.trim().to_string()
                    }
                },
            };
            let store = VaultTwoFactorStore::new(config.clone(), passphrase);
            store
                .enroll_totp(&account, &label, &seed)
                .await
                .map_err(|e| anyhow::anyhow!("enroll TOTP factor: {e}"))?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "enrolled": true, "account": account, "label": label, "kind": "totp"
                    }))?
                );
            } else {
                println!(
                    "Enrolled TOTP factor {} for account {}.",
                    label.clone().green(),
                    account.green()
                );
            }
            Ok(())
        }
        TwofaCommands::AddPasskey {
            account,
            label,
            rp_id,
            origin,
            vault_passphrase,
        } => {
            validate_account_name(&account)
                .map_err(|e| anyhow::anyhow!("invalid account name '{account}': {e}"))?;
            // Passphrase-encrypted factor store; see `AddTotp` above.
            let passphrase = resolve_vault_passphrase(vault_passphrase)?;
            let origin = origin.unwrap_or_else(|| format!("https://{rp_id}"));
            // Mint a fresh soft-passkey; the credential id is a random handle AH
            // controls (the user registers the public key on their provider).
            let credential = ManagedPasskeyCredential::generate()
                .map_err(|e| anyhow::anyhow!("mint soft-passkey: {e}"))?;
            let credential_id = uuid::Uuid::now_v7().into_bytes().to_vec();
            let store = VaultTwoFactorStore::new(config.clone(), passphrase);
            store
                .enroll_passkey(
                    &account,
                    &label,
                    &credential,
                    &credential_id,
                    &rp_id,
                    &origin,
                )
                .await
                .map_err(|e| anyhow::anyhow!("enroll passkey factor: {e}"))?;
            let public_key_b64 = base64::Engine::encode(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                &credential.public_key_sec1,
            );
            let credential_id_b64 = base64::Engine::encode(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                &credential_id,
            );
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "enrolled": true,
                        "account": account,
                        "label": label,
                        "kind": "passkey",
                        "rp_id": rp_id,
                        "origin": origin,
                        "credential_id": credential_id_b64,
                        "public_key_sec1": public_key_b64,
                    }))?
                );
            } else {
                println!(
                    "Enrolled AH-managed login passkey {} for account {}.",
                    label.clone().green(),
                    account.green()
                );
                println!("Register this PUBLIC key on your provider account (rp_id {rp_id}):");
                println!("  credential id: {}", credential_id_b64.green());
                println!("  public key (SEC1, base64url): {}", public_key_b64.green());
                println!(
                    "The private key is sealed in the vault and never leaves it; revoke by deleting the passkey on the provider."
                );
            }
            Ok(())
        }
        TwofaCommands::List { account } => {
            let passphrase =
                ah_proc_contain::server_secrets::var("AH_VAULT_PASSPHRASE").unwrap_or_default();
            let store = VaultTwoFactorStore::new(config.clone(), passphrase);
            let factors =
                store.list(&account).await.map_err(|e| anyhow::anyhow!("list factors: {e}"))?;
            if json {
                let items: Vec<_> = factors
                    .iter()
                    .map(|f| {
                        json!({
                            "label": f.label,
                            "kind": f.kind,
                            "enrolled_at": f.enrolled_at.to_rfc3339(),
                            "rp_id": f.rp_id,
                            "credential_id": f.credential_id,
                        })
                    })
                    .collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "account": account, "factors": items }))?
                );
            } else if factors.is_empty() {
                println!("No 2FA factors enrolled for account {}.", account.green());
            } else {
                println!("2FA factors for account {}:", account.green());
                for f in &factors {
                    match f.rp_id.as_deref() {
                        Some(rp) => {
                            println!("  {} ({}, rp {})", f.label.clone().green(), f.kind, rp)
                        }
                        None => println!("  {} ({})", f.label.clone().green(), f.kind),
                    }
                }
            }
            Ok(())
        }
        TwofaCommands::Remove { account, label } => {
            let passphrase =
                ah_proc_contain::server_secrets::var("AH_VAULT_PASSPHRASE").unwrap_or_default();
            let store = VaultTwoFactorStore::new(config.clone(), passphrase);
            let removed = store
                .remove(&account, &label)
                .await
                .map_err(|e| anyhow::anyhow!("remove factor: {e}"))?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "removed": removed, "account": account, "label": label
                    }))?
                );
            } else if removed {
                println!(
                    "Removed 2FA factor {} from account {}.",
                    label.clone().green(),
                    account.green()
                );
            } else {
                println!(
                    "No 2FA factor {} enrolled for account {}.",
                    label.clone().yellow(),
                    account.green()
                );
            }
            Ok(())
        }
    }
}

/// Open the local vault, erroring out if no vault is enrolled on this host.
fn open_vault(config: &CredentialsConfig) -> Result<ah_vault::Vault> {
    let credentials_dir = config
        .storage_dir()
        .map_err(|e| anyhow::anyhow!("resolve credentials storage dir: {e}"))?;
    let vault = ah_vault::Vault::open(&credentials_dir);
    if !vault.is_initialized() {
        anyhow::bail!(
            "no vault on this device (run `ah login` first); unlock management requires an enrolled vault"
        );
    }
    Ok(vault)
}

/// The operator-privacy half of the `ah credentials unlock-method show` report
/// (TPWI **M9**, deliverable 6).
///
/// `specs/Platform-Login-and-Credential-Sync.md` §Unlock Paths tells a user with
/// a pre-M9 passkey enrollment that their vault "is reported as **not
/// operator-private** by `ah credentials unlock-method show`". That sentence was
/// false as shipped: `show` rendered preferred / enrolled / auto-resolution /
/// capabilities and nothing about defects. This type is what makes it true.
///
/// It is **pure reporting over [`ah_vault::UnlockConfig`]** — no WebAuthn
/// driver, no unlocked session, nothing that waits on M23 — and it is data
/// rather than `println!`s so both output modes render the same facts and the
/// rendering can be asserted without a terminal or a vault on disk.
struct OperatorPrivacyReport {
    /// Whether every enrolled path can support an operator-private claim. This
    /// is the predicate the `local_native_operator_private` consent copy is
    /// gated on, so a wrong `true` here is a false claim shown to a user.
    operator_private: bool,
    /// One rendered defect per problem, across **every** enrolled entry. Empty
    /// exactly when `operator_private` is true.
    defects: Vec<String>,
}

impl OperatorPrivacyReport {
    fn of(config: &ah_vault::UnlockConfig) -> Self {
        let defects: Vec<String> =
            config.operator_privacy_defects().iter().map(ToString::to_string).collect();
        Self {
            // Derived from the same sweep rather than from a second call, so
            // the flag and the list cannot disagree.
            operator_private: defects.is_empty(),
            defects,
        }
    }
}

/// `ah credentials unlock-method show|set|rotate`.
fn run_unlock_method_command(
    config: &CredentialsConfig,
    command: UnlockMethodCommands,
    json: bool,
) -> Result<()> {
    use ah_vault::{CapabilityProbe, RealCapabilityProbe, UnlockMethod};

    let mut vault = open_vault(config)?;

    match command {
        UnlockMethodCommands::Show => {
            let cfg = vault.read_unlock_config()?;
            let methods = cfg.all_methods();
            // The keystore probe needs a default store installed, or it always
            // reports the OS keystore unavailable. A build without a native
            // keystore just reports it unavailable, so the error is moot here.
            let _ = ah_vault::ensure_keystore_installed();
            let caps = RealCapabilityProbe.probe();
            let resolved = UnlockMethod::Auto.resolve_auto(&caps);
            let privacy = OperatorPrivacyReport::of(&cfg);
            let defects = &privacy.defects;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "preferred": cfg.preferred.as_str(),
                        "enrolled": methods.iter().map(|m| m.as_str()).collect::<Vec<_>>(),
                        "auto_resolves_to": resolved.as_str(),
                        "capabilities": {
                            "passkey": caps.passkey,
                            "os_keychain": caps.os_keychain,
                            "tpm": caps.tpm,
                            "password": caps.password,
                        },
                        "operator_private": privacy.operator_private,
                        "operator_privacy_defects": defects,
                    }))?
                );
            } else {
                println!(
                    "Preferred unlock method: {}",
                    cfg.preferred.as_str().green()
                );
                println!(
                    "Enrolled methods: {}",
                    methods.iter().map(|m| m.as_str()).collect::<Vec<_>>().join(", ")
                );
                println!(
                    "`auto` resolves to: {} on this host",
                    resolved.as_str().green()
                );
                if privacy.operator_private {
                    println!("Operator-private: {}", "yes".green());
                } else {
                    println!("Operator-private: {}", "NO".red());
                    for defect in defects {
                        println!("  - {}", defect.as_str().yellow());
                    }
                }
            }
            Ok(())
        }
        UnlockMethodCommands::Set { method, passphrase } => {
            let m = UnlockMethod::parse(&method)
                .map_err(|e| anyhow::anyhow!("invalid --method: {e}"))?;
            match m {
                UnlockMethod::Auto | UnlockMethod::Password => {
                    vault.set_preferred_unlock_method(m)?;
                    report_set(m, json, "preferred")
                }
                UnlockMethod::OsKeychain => {
                    // Enrolling adds a new decryption path (the UMK wrapped under
                    // a keystore-held key), so it requires the passphrase as
                    // proof of the knowledge factor, never the ambient keystore.
                    let pass = resolve_vault_passphrase(passphrase)?;
                    vault.unlock(&pass)?;
                    ah_vault::ensure_keystore_installed()?;
                    vault.enroll_os_keychain()?;
                    vault.set_preferred_unlock_method(m)?;
                    report_set(m, json, "enrolled")
                }
                UnlockMethod::Tpm => {
                    anyhow::bail!(
                        "TPM enrollment requires a build with the ah-vault `tpm` feature and a reachable TPM; not available in this CLI build"
                    )
                }
                UnlockMethod::Passkey => {
                    anyhow::bail!(
                        "passkey-PRF enrollment requires an interactive WebAuthn authenticator, which this CLI build does not yet drive; co-enroll via the library API"
                    )
                }
            }
        }
        UnlockMethodCommands::Rotate { method, passphrase } => {
            let m = UnlockMethod::parse(&method)
                .map_err(|e| anyhow::anyhow!("invalid --method: {e}"))?;
            match m {
                UnlockMethod::OsKeychain => {
                    // Rotation re-wraps the UMK under a fresh keystore key; like
                    // enrollment it requires the passphrase (see `Set`).
                    let pass = resolve_vault_passphrase(passphrase)?;
                    vault.unlock(&pass)?;
                    ah_vault::ensure_keystore_installed()?;
                    // Re-enrolling mints a fresh RUK and re-wraps (rotation).
                    vault.enroll_os_keychain()?;
                    report_set(m, json, "rotated")
                }
                _ => anyhow::bail!(
                    "rotate is only wired for os-keychain in this CLI build (tpm/passkey need hardware-driven enrollment)"
                ),
            }
        }
    }
}

fn report_set(method: ah_vault::UnlockMethod, json: bool, action: &str) -> Result<()> {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "action": action, "method": method.as_str() }))?
        );
    } else {
        println!("{action} unlock method: {}", method.as_str().green());
    }
    Ok(())
}

/// `ah credentials unlock [--method <m>] [--remember <dur>]`.
/// `ah credentials init` — first-device vault enrollment.
///
/// Wires [`ah_vault::Vault::create_first_device`], the only production path that
/// creates the local vault (`umk.json` + identity keys + sync-state ledger)
/// that `mint`/`add`/`import`/`sync`/`share` all require. Fails if a vault
/// already exists on this device.
fn run_init_command(
    config: &CredentialsConfig,
    passphrase: Option<String>,
    device_name: Option<String>,
    json: bool,
) -> Result<()> {
    let credentials_dir = config
        .storage_dir()
        .map_err(|e| anyhow::anyhow!("resolve credentials storage dir: {e}"))?;
    let mut vault = ah_vault::Vault::open(&credentials_dir);
    if vault.is_initialized() {
        anyhow::bail!(
            "a vault already exists on this device at {}; use `ah credentials unlock` to open it",
            credentials_dir.display()
        );
    }
    // Creating the vault wraps the new UMK under this passphrase: it must be
    // supplied, there is nothing to unlock yet.
    let pass = resolve_vault_passphrase(passphrase)?;
    let device = device_name
        .unwrap_or_else(|| gethostname::gethostname().to_string_lossy().trim().to_string());
    let device = if device.is_empty() {
        "this-device".to_string()
    } else {
        device
    };
    // Discard the EnrollmentUpload: local-only bootstrap does not register the
    // device with a server here (that is the second-machine enrollment step).
    let _upload = vault
        .create_first_device(&pass, &device)
        .map_err(|e| anyhow::anyhow!("create vault: {e}"))?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "initialized": true,
                "deviceName": device,
                "vaultDir": credentials_dir.display().to_string(),
            }))?
        );
    } else {
        println!(
            "{} Created a new vault on this device ('{}') at {}.",
            "✓".green(),
            device.green(),
            credentials_dir.display()
        );
        println!(
            "  Unlocked for this session — `ah credentials mint`/`add`/`sync` can now use it."
        );
    }
    Ok(())
}

fn run_unlock_command(
    config: &CredentialsConfig,
    method: &str,
    passphrase: Option<String>,
    remember: Option<String>,
    json: bool,
) -> Result<()> {
    use ah_vault::{CapabilityProbe, RealCapabilityProbe, UnlockMethod};

    let credentials_dir = config
        .storage_dir()
        .map_err(|e| anyhow::anyhow!("resolve credentials storage dir: {e}"))?;

    let ttl = match remember.as_deref() {
        Some(s) => Some(parse_duration(s)?),
        None => None,
    };
    let mut vault = match ttl {
        Some(d) => ah_vault::Vault::open_with_ttl(&credentials_dir, d),
        None => ah_vault::Vault::open(&credentials_dir),
    };
    if !vault.is_initialized() {
        anyhow::bail!("no vault on this device (run `ah login` first)");
    }

    let requested =
        UnlockMethod::parse(method).map_err(|e| anyhow::anyhow!("invalid --method: {e}"))?;

    // `auto` (the default) is the same flow every other vault-opening command
    // uses: a passphrase flag/env wins, else the enrolled OS keystore, else the
    // prompt. Probing host capabilities would pick a backend that may not be
    // enrolled on this vault.
    if requested == UnlockMethod::Auto {
        let how = unlock_vault(&mut vault, passphrase)?;
        return report_unlocked(how.method(), remember.as_deref(), json);
    }

    let caps = RealCapabilityProbe.probe();
    let resolved = requested.resolve_auto(&caps);

    match resolved {
        UnlockMethod::Password => {
            let pass = resolve_vault_passphrase(passphrase)?;
            vault.unlock(&pass)?;
        }
        UnlockMethod::OsKeychain => {
            ah_vault::ensure_keystore_installed()?;
            vault.unlock_with_method(UnlockMethod::OsKeychain, None)?;
        }
        UnlockMethod::Tpm => {
            vault.unlock_with_method(UnlockMethod::Tpm, None)?;
        }
        UnlockMethod::Passkey => {
            anyhow::bail!(
                "passkey unlock requires an interactive WebAuthn authenticator not driven by this CLI build"
            );
        }
        UnlockMethod::Auto => {
            // `resolve_auto` never returns `Auto`; treat defensively rather than
            // panicking.
            anyhow::bail!("internal: auto unlock method did not resolve to a concrete backend");
        }
    }

    report_unlocked(resolved, remember.as_deref(), json)
}

fn report_unlocked(
    method: ah_vault::UnlockMethod,
    remember: Option<&str>,
    json: bool,
) -> Result<()> {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "unlocked": true,
                "method": method.as_str(),
                "remember": remember,
            }))?
        );
    } else {
        println!("Vault unlocked via {}.", method.as_str().green());
    }
    Ok(())
}

/// `ah credentials lock`.
///
/// The unlock session lives in the in-process [`ah_vault::SessionCache`]; a CLI
/// invocation does not share that cache across processes, so `lock` is primarily
/// meaningful for long-lived embeddings. We surface it for surface-completeness
/// and to confirm no vault is left unlocked in this process.
fn run_lock_command(config: &CredentialsConfig, json: bool) -> Result<()> {
    let mut vault = open_vault(config)?;
    vault.lock();
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "locked": true }))?
        );
    } else {
        println!("Vault session locked.");
    }
    Ok(())
}

/// Dispatch `ah credentials recovery export|rotate|shard|org-escrow-*|status`
/// against the local vault (M11).
fn run_recovery_command(
    config: &CredentialsConfig,
    command: RecoveryCommands,
    json: bool,
) -> Result<()> {
    use ah_vault::RecoveryKey;

    let mut vault = open_vault(config)?;

    match command {
        // Recovery-kit export/rotation and org escrow each create a new way to
        // decrypt the vault (a recovery key or an org key wrapping the UMK), so
        // they require the passphrase as step-up proof rather than accepting
        // the ambient OS-keystore unlock.
        RecoveryCommands::Export { passphrase } => {
            let pass = resolve_vault_passphrase(passphrase)?;
            vault.unlock(&pass)?;
            let kit = vault.recovery_export()?;
            print_emergency_kit(&kit, json, "exported")?;
        }
        RecoveryCommands::Rotate { passphrase } => {
            let pass = resolve_vault_passphrase(passphrase)?;
            vault.unlock(&pass)?;
            let kit = vault.recovery_rotate()?;
            print_emergency_kit(&kit, json, "rotated")?;
        }
        RecoveryCommands::Shard {
            threshold,
            of,
            custodians,
            recovery_key,
        } => {
            if custodians.len() != of as usize {
                anyhow::bail!(
                    "expected {of} --custodian entries (one per share), got {}",
                    custodians.len()
                );
            }
            let parsed = parse_custodians(&custodians)?;
            let key = resolve_recovery_key(recovery_key)?;
            let key = RecoveryKey::from_emergency_kit_string(&key)
                .map_err(|e| anyhow::anyhow!("invalid recovery key: {e}"))?;
            let shares = vault.recovery_shard(&key, threshold, &parsed)?;
            if json {
                let out: Vec<_> = shares
                    .iter()
                    .map(|s| {
                        json!({
                            "custodian": s.custodian,
                            "custodian_public": ah_vault::hex::encode(&s.custodian_public),
                            "x": s.x,
                        })
                    })
                    .collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "threshold": threshold,
                        "of": of,
                        "shares": out,
                    }))?
                );
            } else {
                println!(
                    "Recovery key sharded {}-of-{} to {} custodians:",
                    threshold.to_string().green(),
                    of,
                    shares.len()
                );
                for s in &shares {
                    println!("  {} (x={})", s.custodian.clone().green(), s.x);
                }
                println!(
                    "Distribute each encrypted share to its custodian; any {threshold} reconstruct the key."
                );
            }
        }
        RecoveryCommands::OrgEscrowEnable {
            org_id,
            org_public,
            passphrase,
        } => {
            let pub_bytes = parse_x25519_public(&org_public)?;
            // Step-up passphrase: see the recovery comment above.
            let pass = resolve_vault_passphrase(passphrase)?;
            vault.unlock(&pass)?;
            vault.recovery_enable_org_escrow(&org_id, pub_bytes)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "org_escrow_enabled": true,
                        "org_id": org_id,
                        "trust_model_change": "org admin is now a decryption path",
                    }))?
                );
            } else {
                println!(
                    "{}",
                    "WARNING: organizational escrow ENABLED — this changes the trust model:"
                        .yellow()
                );
                println!(
                    "  the org admin holding the recovery key for '{}' can now decrypt your vault.",
                    org_id.clone().green()
                );
            }
        }
        RecoveryCommands::OrgEscrowDisable => {
            let was = vault.recovery_disable_org_escrow()?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "org_escrow_enabled": false,
                        "was_enabled": was,
                    }))?
                );
            } else if was {
                println!("Organizational escrow disabled (admin decryption path removed).");
            } else {
                println!("Organizational escrow was not enabled.");
            }
        }
        RecoveryCommands::Status => {
            let cfg = vault.read_recovery_config()?;
            match cfg {
                None => {
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({ "emergency_kit": false }))?
                        );
                    } else {
                        println!(
                            "No Emergency Kit exported yet. Run `ah credentials recovery export`."
                        );
                    }
                }
                Some(cfg) => {
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "emergency_kit": true,
                                "recovery_key_id": cfg.recovery_key_id,
                                "shards": cfg.shards.as_ref().map(|s| json!({
                                    "threshold": s.threshold,
                                    "of": s.total,
                                    "custodians": s.shares.iter().map(|c| c.custodian.clone()).collect::<Vec<_>>(),
                                })),
                                "org_escrow_enabled": cfg.org_escrow_enabled(),
                                "org_id": cfg.org_escrow.as_ref().map(|e| e.org_id.clone()),
                                "audit": cfg.audit.iter().map(|e| json!({
                                    "kind": format!("{:?}", e.kind),
                                    "timestamp": e.timestamp,
                                    "detail": e.detail,
                                })).collect::<Vec<_>>(),
                            }))?
                        );
                    } else {
                        println!(
                            "Emergency Kit recovery key id: {}",
                            cfg.recovery_key_id.clone().green()
                        );
                        match &cfg.shards {
                            Some(s) => println!(
                                "Shamir shards: {}-of-{} ({} custodians)",
                                s.threshold,
                                s.total,
                                s.shares.len()
                            ),
                            None => println!("Shamir shards: none"),
                        }
                        if cfg.org_escrow_enabled() {
                            let org =
                                cfg.org_escrow.as_ref().map(|e| e.org_id.as_str()).unwrap_or("");
                            println!(
                                "{} (org '{}' admin is a decryption path)",
                                "Org escrow: ENABLED".yellow(),
                                org
                            );
                        } else {
                            println!("Org escrow: disabled (default)");
                        }
                        println!("Audit trail ({} events):", cfg.audit.len());
                        for e in &cfg.audit {
                            println!("  [{}] {:?} — {}", e.timestamp, e.kind, e.detail);
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// Print a freshly minted [`ah_vault::EmergencyKit`], showing the recovery key
/// exactly once.
fn print_emergency_kit(kit: &ah_vault::EmergencyKit, json: bool, action: &str) -> Result<()> {
    let key_string = kit.recovery_key.to_emergency_kit_string();
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "action": action,
                "recovery_key": key_string,
                "recovery_key_id": kit.key_id,
            }))?
        );
    } else {
        println!("Emergency Kit {action}. SAVE THIS RECOVERY KEY OFFLINE — shown ONCE:");
        println!("  {}", key_string.green());
        println!("  (id: {})", kit.key_id);
    }
    Ok(())
}

/// Parse `--custodian label=hexpub` entries into `(label, [u8;32])` pairs.
fn parse_custodians(entries: &[String]) -> Result<Vec<(String, [u8; 32])>> {
    let mut out = Vec::with_capacity(entries.len());
    for e in entries {
        let (label, hexpub) = e
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("--custodian must be label=hex-x25519-public: {e}"))?;
        let bytes = parse_x25519_public(hexpub)?;
        out.push((label.to_string(), bytes));
    }
    Ok(out)
}

/// Parse a hex-encoded X25519 public key into 32 bytes.
fn parse_x25519_public(hex: &str) -> Result<[u8; 32]> {
    let bytes = ah_vault::hex::decode(hex.trim())
        .map_err(|e| anyhow::anyhow!("invalid X25519 public key hex: {e}"))?;
    bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("X25519 public key must be 32 bytes"))
}

/// Resolve the recovery key string: flag → AH_VAULT_RECOVERY_KEY → prompt.
fn resolve_recovery_key(provided: Option<String>) -> Result<String> {
    if let Some(p) = provided {
        return Ok(p);
    }
    if let Ok(v) = ah_proc_contain::server_secrets::var("AH_VAULT_RECOVERY_KEY") {
        if !v.is_empty() {
            return Ok(v);
        }
    }
    Ok(
        prompt_secret_text("Recovery key (Emergency Kit): ", "recovery key")?
            .trim()
            .to_string(),
    )
}

/// Parse a coarse duration like `15m`, `1h`, `30s`, or a bare number of seconds.
fn parse_duration(s: &str) -> Result<std::time::Duration> {
    let s = s.trim();
    let (num, mult) = if let Some(p) = s.strip_suffix('h') {
        (p, 3600)
    } else if let Some(p) = s.strip_suffix('m') {
        (p, 60)
    } else if let Some(p) = s.strip_suffix('s') {
        (p, 1)
    } else {
        (s, 1)
    };
    let n: u64 = num
        .trim()
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid --remember duration: {s} (try 15m, 1h, 30s)"))?;
    Ok(std::time::Duration::from_secs(n * mult))
}

/// Dispatch `ah credentials device …` against the local vault.
async fn run_device_command(
    cli_config: &ConfigResult,
    config: &CredentialsConfig,
    command: DeviceCommands,
    json: bool,
) -> Result<()> {
    // The three relay-backed commands (Self-Hosted-Fleet M7, G2) do their own
    // vault checks: `enroll` needs NO vault yet, the other two need an
    // unlocked one.
    match command {
        DeviceCommands::Enroll {
            server,
            device_name,
            passphrase,
            wait,
            vault_fingerprint,
            no_pull,
        } => {
            crate::credentials::device_enrollment::run_enroll(
                cli_config,
                config,
                crate::credentials::device_enrollment::EnrollArgs {
                    server,
                    device_name,
                    passphrase,
                    wait: std::time::Duration::from_secs(wait),
                    vault_fingerprint,
                    pull: !no_pull,
                    json,
                },
            )
            .await
        }
        DeviceCommands::Pending { server } => {
            crate::credentials::device_enrollment::run_pending(cli_config, config, server, json)
                .await
        }
        DeviceCommands::Approve {
            fingerprint,
            server,
            passphrase,
        } => {
            crate::credentials::device_enrollment::run_approve(
                cli_config,
                config,
                &fingerprint,
                server,
                passphrase,
                json,
            )
            .await
        }
        other => run_local_device_command(config, other, json),
    }
}

fn run_local_device_command(
    config: &CredentialsConfig,
    command: DeviceCommands,
    json: bool,
) -> Result<()> {
    let credentials_dir = config
        .storage_dir()
        .map_err(|e| anyhow::anyhow!("resolve credentials storage dir: {e}"))?;
    let mut vault = ah_vault::Vault::open(&credentials_dir);

    if !vault.is_initialized() {
        anyhow::bail!(
            "no vault on this device (run `ah login` first); device management requires an enrolled vault"
        );
    }

    match command {
        DeviceCommands::Enroll { .. }
        | DeviceCommands::Pending { .. }
        | DeviceCommands::Approve { .. } => {
            anyhow::bail!("relay-backed device commands are dispatched by run_device_command")
        }
        DeviceCommands::List => {
            let roster = vault.read_devices()?;
            let this_id = vault.read_this_device().ok().map(|d| d.id);
            // The vault identity fingerprint: what a joining device pins with
            // `device enroll --vault-fingerprint`.
            let vault_fingerprint = vault.read_wrapped().ok().map(|w| {
                ah_vault::Fingerprint::from_public_keys(&w.x25519_public, &w.ed25519_public).short
            });
            if json {
                let devices: Vec<_> = roster
                    .devices
                    .iter()
                    .map(|d| {
                        let fp = d.fingerprint();
                        json!({
                            "id": d.id,
                            "name": d.name,
                            "this_device": Some(&d.id) == this_id.as_ref(),
                            "fingerprint": fp.short,
                            "fingerprint_phrase": fp.phrase,
                        })
                    })
                    .collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "umk_epoch": roster.umk_epoch,
                        "vault_fingerprint": vault_fingerprint,
                        "devices": devices,
                    }))?
                );
            } else if roster.devices.is_empty() {
                println!("No enrolled devices.");
            } else {
                println!("Enrolled devices (UMK epoch {}):", roster.umk_epoch);
                if let Some(fp) = &vault_fingerprint {
                    println!("  vault fingerprint: {fp}");
                }
                for d in &roster.devices {
                    let marker = if Some(&d.id) == this_id.as_ref() {
                        " (this device)"
                    } else {
                        ""
                    };
                    println!(
                        "  {} {}{}  fp:{}",
                        d.id.as_str().green(),
                        d.name,
                        marker,
                        d.fingerprint().short
                    );
                }
            }
            Ok(())
        }
        DeviceCommands::Rename { id, name } => {
            vault.rename_device(&id, &name)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "renamed": id, "name": name }))?
                );
            } else {
                println!("Renamed device {} to {}", id.as_str().green(), name);
            }
            Ok(())
        }
        DeviceCommands::Revoke { id, passphrase } => {
            // Revocation rotates the UMK, which needs the passphrase to
            // re-derive the Root Unlock Key. Unlock first, then revoke.
            // Revocation rotates the UMK and re-wraps the passphrase path under
            // the new one, which needs the passphrase itself (an OS-keystore
            // unlock leaves none in hand).
            let passphrase = resolve_vault_passphrase(passphrase)?;
            vault.unlock(&passphrase)?;
            vault.revoke_device(&id)?;
            let roster = vault.read_devices()?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "revoked": id,
                        "umk_epoch": roster.umk_epoch,
                        "remaining_devices": roster.devices.len(),
                    }))?
                );
            } else {
                println!(
                    "Revoked device {} and rotated the UMK (epoch {}, {} device(s) remain).",
                    id.as_str().green(),
                    roster.umk_epoch,
                    roster.devices.len()
                );
            }
            Ok(())
        }
    }
}

/// Assemble a [`ServiceCredentialInput`](crate::credentials::service_credentials::ServiceCredentialInput)
/// from the `--service` path's flags, erroring when a required flag is missing.
fn resolve_service_input(
    service: String,
    credential: Option<String>,
    kind: Option<crate::credentials::service_credentials::ServiceKindArg>,
    secret: String,
    allowed_egress_hosts: Vec<String>,
) -> Result<crate::credentials::service_credentials::ServiceCredentialInput> {
    let name = credential.ok_or_else(|| {
        anyhow::anyhow!("--service requires --credential <name> (e.g. --credential figma-pat)")
    })?;
    let kind = kind.ok_or_else(|| {
        anyhow::anyhow!("--service requires --kind <bearer_token|oauth_subscription|api_key>")
    })?;
    let mut input = crate::credentials::service_credentials::ServiceCredentialInput::new(
        name,
        service,
        kind.into(),
        secret,
    );
    input.allowed_egress_hosts = allowed_egress_hosts;
    Ok(input)
}

/// The request for an OAuth sign-in from the `--service` path's flags.
fn oauth_request(
    service: String,
    credential: Option<String>,
    args: crate::credentials::service_oauth::OAuthAcquireArgs,
) -> Result<crate::credentials::service_credentials::OAuthRequest> {
    let credential = credential.ok_or_else(|| {
        anyhow::anyhow!("--service requires --credential <name> (e.g. --credential qbo-oauth)")
    })?;
    Ok(crate::credentials::service_credentials::OAuthRequest {
        service,
        credential,
        args,
    })
}

/// Resolve the service secret material: `--secret` → `--secret-file` →
/// `AH_SERVICE_SECRET` → interactive prompt. The value is trimmed of a trailing
/// newline only (secrets may legitimately contain other whitespace).
fn resolve_service_secret(secret: Option<String>, secret_file: Option<PathBuf>) -> Result<String> {
    if let Some(s) = secret {
        return Ok(s);
    }
    if let Some(path) = secret_file {
        let raw = std::fs::read_to_string(&path)
            .map_err(|e| anyhow::anyhow!("read secret file {}: {e}", path.display()))?;
        return Ok(raw.trim_end_matches(['\n', '\r']).to_string());
    }
    if let Ok(v) = ah_proc_contain::server_secrets::var("AH_SERVICE_SECRET") {
        if !v.is_empty() {
            return Ok(v);
        }
    }
    prompt_secret_text("Service secret: ", "service secret")
}

/// Whether a service-login field is a secret: the password is read through
/// the no-echo prompt, the username with its echo (CRED-AREQ11).
#[derive(Clone, Copy, PartialEq, Eq)]
enum LoginField {
    Username,
    Password,
}

/// Resolve a service-login field (username/password submitted to the provider
/// login page during `refresh --service`): explicit flag → env var → interactive
/// prompt. Only the line terminator is removed.
fn resolve_login_field(
    provided: Option<String>,
    env_var: &str,
    prompt: &str,
    field: LoginField,
) -> Result<String> {
    if let Some(v) = provided {
        return Ok(v);
    }
    if let Ok(v) = std::env::var(env_var) {
        if !v.is_empty() {
            return Ok(v);
        }
    }
    if field == LoginField::Password {
        return prompt_secret_text(prompt, "service login password");
    }
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    let mut buf = String::new();
    std::io::stdin().read_line(&mut buf)?;
    Ok(buf.trim_end_matches(['\n', '\r']).to_string())
}

/// Ask for the secret `what` with `prompt` through the shared secret prompt
/// (CRED-AREQ11, [`ah_secret_prompt::prompt_secret`]): no echo on a terminal,
/// one line with only its terminator removed from a piped stdin. An empty
/// answer is an error naming `what`.
fn prompt_secret_text(prompt: &str, what: &str) -> Result<String> {
    let answer = ah_secret_prompt::prompt_secret(prompt)
        .map_err(|error| anyhow::anyhow!("read the {what}: {error}"))?;
    if answer.is_empty() {
        anyhow::bail!("no {what} provided");
    }
    Ok(answer.as_str().to_owned())
}

/// The passphrase of a legacy encrypted account: the flag's when given, else
/// the secret prompt's (no echo on a terminal; from a pipe, the line without
/// its terminator and nothing else trimmed).
fn maybe_prompt_passphrase(
    provided: Option<String>,
    needed: bool,
    prompt: &str,
) -> Result<Option<String>> {
    if !needed {
        return Ok(None);
    }

    if let Some(pass) = provided {
        return Ok(Some(pass));
    }

    prompt_secret_text(prompt, "passphrase").map(Some)
}

#[allow(clippy::too_many_arguments)]
async fn add_account(
    agent: AgentKind,
    name: Option<String>,
    encrypted: bool,
    passphrase: Option<&str>,
    vault_passphrase: Option<String>,
    config: &CredentialsConfig,
    json_output: bool,
    same_account: bool,
) -> Result<()> {
    use crate::credentials::vault_accounts::MintTarget;
    let explicit_name = name.is_some();
    let account_name = name.unwrap_or_else(|| auto_name(&agent));
    validate_account_name(&account_name)
        .map_err(|e| anyhow::anyhow!("Invalid account name '{}': {}", account_name, e))?;

    // Convert AgentKind to AgentSoftware for validation
    let agent_software = agent_kind_to_software(&agent);

    // A name the vault lists as an active account mints a credential in it
    // (decision Q85); a retired or removed one starts a new generation.
    if explicit_name {
        match crate::credentials::vault_accounts::mint_target(
            config,
            &account_name,
            agent_software,
            vault_passphrase.clone(),
        )
        .await?
        {
            MintTarget::Existing(existing) => {
                return add_into_existing(
                    agent,
                    *existing,
                    encrypted,
                    vault_passphrase,
                    config,
                    json_output,
                    same_account,
                )
                .await;
            }
            MintTarget::HeldHere => anyhow::bail!(
                "Account '{}' already exists for {} agent, and this device holds a credential of \
                 it (`ah credentials reauth {}` replaces it)",
                account_name,
                agent_software.cli_arg(),
                account_name
            ),
            MintTarget::New => {
                forget_listing_of_inactive_account(config, &account_name, agent_software).await?
            }
        }
    }
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;

    // Check for (name, agent) conflict - same name allowed for different agents
    if !registry.is_name_available_for_agent(&account_name, &agent_software).await {
        anyhow::bail!(
            "Account '{}' already exists for {} agent",
            account_name,
            agent_software.cli_arg()
        );
    }

    // Check if the name is used as an alias (aliases must be globally unique)
    if registry.is_alias_taken(&account_name).await {
        anyhow::bail!("'{}' is already used as an alias", account_name);
    }
    refuse_family_name_conflict(&registry, &account_name, agent_software).await?;

    // On the remote LLM proxy's credential store a Codex ChatGPT or Grok
    // OIDC login is taken into custody (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § How a
    // login reaches the proxy host); the proxy cannot open an encrypted one.
    let proxy_device = proxy_store_device_for(config, agent_software);
    refuse_encrypted_on_proxy_store(proxy_device.as_deref(), encrypted, agent_software)?;

    // `add cursor` stores a user API key when `CURSOR_API_KEY` holds one.
    let cursor_key = if matches!(agent, AgentKind::Cursor) {
        cursor_api_key_from_env()?
    } else {
        None
    };
    let acquisition = match agent {
        // OpenCode has no login flow Agent Harbor drives: its logins are made
        // with OpenCode's own `opencode auth login` and imported
        // (`specs/Remote-LLM-Proxy-Coverage.md` G5).
        AgentKind::Opencode => anyhow::bail!(
            "`ah credentials add opencode` is not supported: sign in with `opencode auth login` \
             (or `/connect` in OpenCode), then run `ah credentials import opencode`"
        ),
        // G9 (decisions Q53-Q55): a Goose or Qwen Code API key with its
        // endpoint, or Copilot's GitHub token, supplied by the operator in the
        // environment; no login flow runs.
        AgentKind::Goose | AgentKind::Qwen | AgentKind::Copilot => {
            use crate::credentials::endpoint_accounts as endpoint;
            let payload = match agent {
                AgentKind::Goose => endpoint::goose_add_payload(&endpoint::process_env)?,
                AgentKind::Qwen => endpoint::qwen_add_payload(&endpoint::process_env)?,
                _ => endpoint::copilot_add_payload(&endpoint::process_env)?,
            };
            crate::credentials::AcquisitionService::new(config.clone())
                .store_supplied(
                    &account_name,
                    agent_software,
                    payload,
                    encrypted,
                    passphrase,
                )
                .await?
        }
        // A Meta API key for Muse Code, read from stdin or typed without
        // echo (CRED-AREQ14, CRED-AREQ11): no login flow runs. It is a static
        // key, sealed for every device below.
        AgentKind::Muse => {
            let payload = crate::credentials::muse::api_key_payload_for_add()?;
            crate::credentials::AcquisitionService::new(config.clone())
                .store_supplied(
                    &account_name,
                    agent_software,
                    payload,
                    encrypted,
                    passphrase,
                )
                .await?
        }
        // An Amp API key, supplied by the operator (G6): no login flow runs.
        AgentKind::Amp => {
            let payload = crate::credentials::amp::api_key_payload_for_add()?;
            crate::credentials::AcquisitionService::new(config.clone())
                .store_supplied(
                    &account_name,
                    agent_software,
                    payload,
                    encrypted,
                    passphrase,
                )
                .await?
        }
        AgentKind::Codex => {
            acquire(
                &CodexAgent::new(),
                &account_name,
                encrypted,
                passphrase,
                config,
            )
            .await?
        }
        AgentKind::Claude => {
            acquire(
                &ClaudeAgent::new(),
                &account_name,
                encrypted,
                passphrase,
                config,
            )
            .await?
        }
        // A Cursor user API key from `CURSOR_API_KEY` is stored as supplied
        // (static and shareable; the remote LLM proxy exchanges it itself,
        // decision Q45). Without it, the Cursor login is acquired as before.
        AgentKind::Cursor if cursor_key.is_some() => {
            let key = cursor_key.unwrap_or_default();
            crate::credentials::AcquisitionService::new(config.clone())
                .store_supplied(
                    &account_name,
                    agent_software,
                    serde_json::json!({
                        ah_credentials::provider_login::CURSOR_API_KEY_ENV: key,
                        "token_kind": "issued-token",
                    }),
                    encrypted,
                    passphrase,
                )
                .await?
        }
        AgentKind::Cursor => {
            acquire(
                &CursorAgent::new(),
                &account_name,
                encrypted,
                passphrase,
                config,
            )
            .await?
        }
        AgentKind::Gemini => {
            acquire(
                &GeminiAgent::new(),
                &account_name,
                encrypted,
                passphrase,
                config,
            )
            .await?
        }
        AgentKind::Grok => {
            acquire(
                &GrokAgent::new(),
                &account_name,
                encrypted,
                passphrase,
                config,
            )
            .await?
        }
        AgentKind::Agy | AgentKind::Antigravity => {
            acquire(
                &AntiGravityAgent::new(),
                &account_name,
                encrypted,
                passphrase,
                config,
            )
            .await?
        }
    };

    // Decision Q82 rule 2: a sign-in to an account the vault records under
    // another name is minted in that account, never made a second account
    // whose limits would be counted twice. Nothing of this one stays.
    if let Ok(payload) = read_account_credentials(config, &acquisition.account, passphrase).await {
        if let Err(error) =
            crate::credentials::vault_accounts::refuse_new_account_of_existing_identity(
                config,
                &account_name,
                agent_software,
                &payload,
                vault_passphrase.clone(),
            )
            .await
        {
            vault_bridge::remove_local_account(config, &acquisition.account).await?;
            return Err(error);
        }
        // The credential is recorded as this device's sign-in (Q83).
        crate::credentials::vault_accounts::record_minted_in_registry(
            config,
            &account_name,
            agent_software,
            &payload,
            ah_credentials::vault_account::MintedBy::SignIn,
        )
        .await?;
    }

    if let Some(device) = proxy_device.as_deref() {
        let payload = read_account_credentials(config, &acquisition.account, passphrase).await?;
        if crate::credentials::custody::holdable_login(agent_software, &payload) {
            let mut account = acquisition.account.clone();
            crate::credentials::vault_accounts::record_minted_here(
                config,
                &mut account,
                &payload,
                ah_credentials::vault_account::MintedBy::SignIn,
            );
            return finish_with_custody(
                config,
                account,
                payload,
                device,
                vault_passphrase,
                "added",
                json_output,
            )
            .await;
        }
    }
    record_google_oauth_client(
        config,
        &acquisition.account,
        passphrase,
        RecordGoogleClient::Always,
    )
    .await;

    // `add` seals a shareable login on a vault-enrolled device for sync, as
    // `mint` does. A single-holder (rotating) login is never sealed for every
    // device, on any store (decision Q59): it stays on this device, like an
    // `import`, until `push --include-rotating` hands it over to the LLM
    // proxy host; `seal_after_store` reports it as `KeptLocal`. On the proxy
    // store such a login was taken into custody above. The account's
    // `credential_kind` was recorded by `acquire_and_store`.
    let seal = vault_bridge::seal_after_store(
        config,
        &acquisition.account.name,
        &acquisition.account.agent,
        vault_passphrase,
        passphrase,
    )
    .await;
    let account = &acquisition.account;
    if json_output {
        let vault_object = match &seal {
            vault_bridge::SealAfterStore::Sealed(id) => Some(id.clone()),
            _ => None,
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "action": "added",
                "account": account.name,
                "agent": format!("{:?}", agent),
                "encrypted": encrypted,
                "credential_file": acquisition.credential_file.display().to_string(),
                "credential_kind": account.credential_kind.map(|kind| kind.as_str()),
                "vault_object": vault_object,
            }))?
        );
    } else {
        print_add_output(account, &acquisition.credential_file, false);
    }
    // The seal note goes to stderr in both modes, so `--json` stdout stays a
    // single JSON document; a login kept local also gets the concurrent-use
    // warning, as an `import` of one does.
    if !json_output || seal == vault_bridge::SealAfterStore::KeptLocal {
        eprintln!("  {}", vault_bridge::seal_after_store_note(&seal));
    }
    if seal == vault_bridge::SealAfterStore::KeptLocal {
        eprintln!(
            "  Note: {}",
            vault_bridge::rotating_credential_warning(&vault_bridge::account_label(
                &account.name,
                &account.agent
            ))
        );
    }
    Ok(())
}

/// Remove this device's listing of `(name, agent)` when it is a metadata
/// entry of a retired or removed account: a new login under that name starts
/// a new generation (decision Q73), and the listing is only the vault's.
async fn forget_listing_of_inactive_account(
    config: &CredentialsConfig,
    name: &str,
    agent: AgentSoftware,
) -> Result<()> {
    let mut registry = ah_credentials::storage::load_registry(config).await?;
    let inactive_listing =
        registry.find_account_by_name_and_agent(name, &agent).is_some_and(|account| {
            account.is_metadata_entry()
                && account.vault.as_ref().is_some_and(|view| {
                    view.state != ah_credentials::vault_account::EntryState::Active
                })
        });
    if inactive_listing {
        registry.remove_account_by_name_and_agent(name, &agent);
        ah_credentials::storage::save_registry(config, &registry).await?;
    }
    Ok(())
}

/// Run `agent`'s own sign-in in an isolated temporary HOME and return the
/// login, storing nothing (minting a credential in an existing account,
/// decision Q85: nothing is stored before the account's checks pass).
async fn acquire_login_only(
    agent: AgentKind,
    config: &CredentialsConfig,
) -> Result<serde_json::Value> {
    let options = AcquisitionOptions::with_temp_root(config.temp_dir()?);
    let result = match agent {
        AgentKind::Codex => ah_agents::run_acquisition(&CodexAgent::new(), options).await,
        AgentKind::Claude => ah_agents::run_acquisition(&ClaudeAgent::new(), options).await,
        AgentKind::Grok => ah_agents::run_acquisition(&GrokAgent::new(), options).await,
        AgentKind::Cursor => ah_agents::run_acquisition(&CursorAgent::new(), options).await,
        other => anyhow::bail!(
            "`ah credentials add {}` stores a shareable credential, which this release does not \
             mint into an existing account; add it under another name (nothing was stored)",
            agent_kind_to_software(&other).cli_arg()
        ),
    }?;
    let _ = cleanup_temp_dirs(config, 24 * 3600).await;
    Ok(result.credentials)
}

/// `ah credentials add <AGENT> <EXISTING-ACCOUNT>`: run the agent's own
/// sign-in and mint a credential of this device in the account the vault
/// already lists (`specs/Vault-Account-Credentials-Operations.md` § Minting a
/// credential in an existing account, decision Q85, path 1). The identity in
/// the new login's claims must be the account's (`account_identity_mismatch`
/// otherwise; an unknown one needs the assertion, `--same-account` without a
/// terminal), and its refresh token must not be one the account records.
/// On the LLM proxy's store the credential is held for the proxy.
#[allow(clippy::too_many_arguments)]
async fn add_into_existing(
    agent: AgentKind,
    existing: crate::credentials::vault_accounts::ExistingAccount,
    encrypted: bool,
    vault_passphrase: Option<String>,
    config: &CredentialsConfig,
    json_output: bool,
    same_account: bool,
) -> Result<()> {
    use ah_credentials::vault_account::{HolderServes, MintedBy};
    if encrypted {
        anyhow::bail!(
            "'{}' is an existing account; a credential minted in it is stored like its others, \
             never encrypted at rest (omit --encrypted)",
            existing.name
        );
    }
    let label = vault_bridge::account_label(&existing.name, &existing.agent);
    eprintln!(
        "{label} is an account of the vault; signing in mints a credential of it on this device \
         (a new token family, shared limits)."
    );
    let payload = acquire_login_only(agent, config).await?;
    store_in_existing(
        config,
        &existing,
        payload,
        MintedBy::SignIn,
        same_account,
        vault_passphrase,
        json_output,
        "added",
        HolderServes::Device,
    )
    .await
}

/// Check `payload` against `existing`, store it as a new credential of the
/// account on this device (held for the proxy on its store), record it in
/// the vault when the vault opens, and report it. Shared by `add`, `import`
/// and `mint` into an existing account (decision Q85).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn store_in_existing(
    config: &CredentialsConfig,
    existing: &crate::credentials::vault_accounts::ExistingAccount,
    payload: serde_json::Value,
    minted_by: ah_credentials::vault_account::MintedBy,
    same_account: bool,
    vault_passphrase: Option<String>,
    json_output: bool,
    action: &str,
    serves: ah_credentials::vault_account::HolderServes,
) -> Result<()> {
    use crate::credentials::vault_accounts as accounts;
    use ah_credentials::vault_account::{HolderServes, MintedBy};
    let authorization = accounts::authorize_attach(existing, &payload, minted_by, same_account)?;
    let proxy_device = proxy_store_device_for(config, existing.agent)
        .filter(|_| crate::credentials::custody::holdable_login(existing.agent, &payload));
    let serves = if proxy_device.is_some() {
        HolderServes::LlmProxy
    } else {
        serves
    };
    let account = accounts::attached_account(
        config,
        existing,
        &payload,
        minted_by,
        &authorization,
        serves,
    );
    if let Some(device) = proxy_device {
        return finish_with_custody(
            config,
            account,
            payload,
            &device,
            vault_passphrase,
            action,
            json_output,
        )
        .await;
    }
    // An import retires the agent's own copy, as every import of a rotating
    // login does (Q85 path 4): the agent's native home and Agent Harbor never
    // refresh one family twice. Native files move only on confirmation.
    let copies = if minted_by == MintedBy::Import && !authorization.refresh_sha.is_empty() {
        let copies = crate::credentials::custody::find_local_copies(
            existing.agent,
            &authorization.refresh_sha,
        );
        crate::credentials::custody::confirm_native_copies(&copies, "ah credentials import")?;
        copies
    } else {
        Vec::new()
    };
    let (credential_file, recorded) =
        accounts::store_attached(config, &account, &payload, vault_passphrase).await?;
    let retired = crate::credentials::custody::retire_copies(&copies)?;
    let credential_id = account
        .credentials
        .iter()
        .find(|credential| credential.key_path.is_some())
        .map(|credential| credential.id.clone())
        .unwrap_or_default();
    let label = vault_bridge::account_label(&account.name, &account.agent);
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "action": action,
                "account": account.name,
                "agent": account.agent.cli_arg(),
                "encrypted": false,
                "credential_file": credential_file.display().to_string(),
                "credential_kind": account.credential_kind.map(|kind| kind.as_str()),
                "credential": credential_id,
                "minted_by": minted_by.as_str(),
                "existing_account": true,
                "identity_asserted": authorization.asserted,
                "in_vault": recorded,
                "vault_object": serde_json::Value::Null,
            }))?
        );
    } else {
        println!(
            "Minted credential {credential_id} of the existing account {label} on this device \
             ({})",
            credential_file.display()
        );
    }
    for (from, to) in &retired {
        eprintln!("  Retired {} -> {}", from.display(), to.display());
    }
    if !recorded {
        eprintln!(
            "  Not yet in the vault: the next unlocked `ah credentials push` or `sync` records it."
        );
    }
    Ok(())
}

async fn acquire<A: CredentialAcquirer>(
    acquirer: &A,
    account_name: &str,
    encrypted: bool,
    passphrase: Option<&str>,
    config: &CredentialsConfig,
) -> Result<crate::credentials::StoredAcquisition> {
    let opts = AcquisitionOptions::with_temp_root(config.temp_dir()?);
    acquire_with_options(acquirer, account_name, encrypted, passphrase, config, opts).await
}

async fn acquire_with_options<A: CredentialAcquirer>(
    acquirer: &A,
    account_name: &str,
    encrypted: bool,
    passphrase: Option<&str>,
    config: &CredentialsConfig,
    opts: AcquisitionOptions,
) -> Result<crate::credentials::StoredAcquisition> {
    let service = crate::credentials::AcquisitionService::new(config.clone());
    let stored = service
        .acquire_and_store(acquirer, account_name, encrypted, passphrase, Some(opts))
        .await?;

    // Cleanup stale temp dirs opportunistically
    let _ = cleanup_temp_dirs(config, 24 * 3600).await;
    Ok(stored)
}

/// The Cursor user API key `add cursor` stores, from `CURSOR_API_KEY`
/// (`None` when unset or blank, so the login is acquired instead). The remote
/// LLM proxy's placeholder is refused: the proxy host holds the real key
/// (`specs/Remote-LLM-Proxy-Cursor.md`).
fn cursor_api_key_from_env() -> anyhow::Result<Option<String>> {
    use ah_credentials::cursor_login::PLACEHOLDER_API_KEY;
    let key = std::env::var(ah_credentials::provider_login::CURSOR_API_KEY_ENV)
        .ok()
        .map(|key| key.trim().to_string())
        .filter(|key| !key.is_empty());
    if key.as_deref() == Some(PLACEHOLDER_API_KEY) {
        anyhow::bail!(
            "{} holds the remote LLM proxy's placeholder (`{PLACEHOLDER_API_KEY}`), not a Cursor \
             API key: the proxy host holds the real one",
            ah_credentials::provider_login::CURSOR_API_KEY_ENV
        );
    }
    Ok(key)
}

/// Refuse a new `agent` account named `name` that a held login of a family
/// would shadow, or be shadowed by, for the sessions it serves: a Goose
/// account and a held Codex or grok login of one name both serve Goose
/// sessions, which name their account by name only (decisions Q39 and Q57,
/// [`ah_credentials::held::family_name_conflict`]). Nothing is stored before
/// this check.
async fn refuse_family_name_conflict(
    registry: &AccountRegistry,
    name: &str,
    agent: ah_credentials::AgentSoftware,
) -> Result<()> {
    if !ah_credentials::held::serves_held_families(agent) {
        return Ok(());
    }
    if let Some(other) = ah_credentials::held::family_name_conflict(
        &registry.all_accounts().await,
        name,
        agent,
        false,
    ) {
        anyhow::bail!(
            "Account '{}' already exists for {} agent, and both would serve {} sessions, which \
             name their account by name only; pass another NAME (nothing was stored)",
            name,
            other.agent.cli_arg(),
            agent.cli_arg()
        );
    }
    Ok(())
}

/// The note `ah credentials import muse` prints for a Meta-account login,
/// which stays on this device (`specs/Credential-Automation.md` CRED-AREQ14).
fn muse_login_kept_local_note(label: &str) -> String {
    format!(
        "{label} is a Muse Meta-account login. Each holder of it mints its own Meta API key from \
         its access token, and whether a mint on one host revokes another host's key is not \
         measured yet, so it is kept on this device and not sealed for the other devices of the \
         vault (CRED-AREQ14). `ah muse` on this device uses it; another host needs a Meta API \
         key (`ah credentials add muse`, which is synced to every device) or its own login."
    )
}

/// Convert CLI AgentKind to AgentSoftware
fn agent_kind_to_software(agent: &AgentKind) -> ah_credentials::AgentSoftware {
    match agent {
        AgentKind::Codex => ah_credentials::AgentSoftware::Codex,
        AgentKind::Claude => ah_credentials::AgentSoftware::Claude,
        AgentKind::Cursor => ah_credentials::AgentSoftware::CursorCli,
        AgentKind::Gemini => ah_credentials::AgentSoftware::Gemini,
        AgentKind::Grok => ah_credentials::AgentSoftware::Grok,
        AgentKind::Agy => ah_credentials::AgentSoftware::AntiGravity,
        AgentKind::Antigravity => ah_credentials::AgentSoftware::Antigravity,
        AgentKind::Opencode => ah_credentials::AgentSoftware::Opencode,
        AgentKind::Amp => ah_credentials::AgentSoftware::Amp,
        AgentKind::Goose => ah_credentials::AgentSoftware::Goose,
        AgentKind::Qwen => ah_credentials::AgentSoftware::Qwen,
        AgentKind::Copilot => ah_credentials::AgentSoftware::Copilot,
        AgentKind::Muse => ah_credentials::AgentSoftware::Muse,
    }
}

/// `ah credentials import <agent> <name>` for the onboarding backend: the same
/// import, which seals the stored credential into the vault.
pub(crate) async fn import_for_onboarding(
    config: &CredentialsConfig,
    agent: AgentKind,
    account_name: &str,
) -> Result<()> {
    // Onboarding reports through its own response, so the JSON form keeps the
    // daemon's stdout free of the text rendering.
    import_account(
        agent,
        Some(account_name.to_owned()),
        ImportOptions {
            encrypted: false,
            passphrase: None,
            vault_passphrase: None,
            json_output: true,
            source_file: None,
        },
        config,
    )
    .await
}

/// `ah credentials reauth <account> --method web` for the onboarding backend.
/// `account` is an account selector (`<agent>:<name>` or a bare name).
pub(crate) async fn reauth_for_onboarding(
    config: &CredentialsConfig,
    account: &str,
    browser_profile: &str,
    timeout_seconds: u64,
) -> Result<()> {
    reauth_account(
        config,
        account,
        None,
        ReauthMethod::Web,
        browser_profile,
        timeout_seconds,
        ReauthOptions {
            allow_kind_change: false,
            claude_bin: "claude",
            json: true,
        },
    )
    .await
}

/// The options of one `ah credentials import <agent>`.
struct ImportOptions<'a> {
    /// Store the credential encrypted at rest.
    encrypted: bool,
    /// The at-rest passphrase, with `encrypted`.
    passphrase: Option<&'a str>,
    /// The vault passphrase for the seal (flag, else the usual sources).
    vault_passphrase: Option<String>,
    /// Print the JSON report.
    json_output: bool,
    /// The file to import instead of the agent's own (`--secret-file`; read
    /// by `import muse` only).
    source_file: Option<&'a Path>,
}

/// Import existing credentials from the system without re-authenticating.
///
/// This reads credentials from the user's home directory, keychain, or environment
/// variables (depending on the agent) and stores them in AH's credential storage.
async fn import_account(
    agent: AgentKind,
    name: Option<String>,
    options: ImportOptions<'_>,
    config: &CredentialsConfig,
) -> Result<()> {
    use ah_credentials::{Account, storage::write_account_credentials};
    let ImportOptions {
        encrypted,
        passphrase,
        vault_passphrase,
        json_output,
        source_file,
    } = options;

    if matches!(agent, AgentKind::Opencode) {
        return crate::credentials::import_opencode::import_opencode(
            name,
            encrypted,
            passphrase,
            vault_passphrase,
            config,
            json_output,
        )
        .await;
    }

    let explicit_name = name.is_some();
    let account_name = name.unwrap_or_else(|| auto_name(&agent));
    validate_account_name(&account_name)
        .map_err(|e| anyhow::anyhow!("Invalid account name '{}': {}", account_name, e))?;

    // Convert AgentKind to AgentSoftware for validation
    let agent_software = agent_kind_to_software(&agent);

    // An import into an account the vault already lists records the login
    // as a new credential of it, on the operator's confirmation that it was
    // signed in on this device (decisions Q84, Q85, path 4).
    let mut existing = None;
    if explicit_name {
        match crate::credentials::vault_accounts::mint_target(
            config,
            &account_name,
            agent_software,
            vault_passphrase.clone(),
        )
        .await?
        {
            crate::credentials::vault_accounts::MintTarget::Existing(account) => {
                existing = Some(*account);
            }
            crate::credentials::vault_accounts::MintTarget::HeldHere => anyhow::bail!(
                "Account '{}' already exists for {} agent, and this device holds a credential of \
                 it",
                account_name,
                agent_software.cli_arg()
            ),
            crate::credentials::vault_accounts::MintTarget::New => {
                forget_listing_of_inactive_account(config, &account_name, agent_software).await?;
            }
        }
    }

    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;
    if existing.is_none() {
        // Check for (name, agent) conflict - same name allowed for different agents
        if !registry.is_name_available_for_agent(&account_name, &agent_software).await {
            anyhow::bail!(
                "Account '{}' already exists for {} agent",
                account_name,
                agent_software.cli_arg()
            );
        }

        // Check if the name is used as an alias (aliases must be globally unique)
        if registry.is_alias_taken(&account_name).await {
            anyhow::bail!("'{}' is already used as an alias", account_name);
        }
        refuse_family_name_conflict(&registry, &account_name, agent_software).await?;
    }

    // Read credentials from the system using agent-specific logic
    let proxy_device = proxy_store_device_for(config, agent_software);
    refuse_encrypted_on_proxy_store(proxy_device.as_deref(), encrypted, agent_software)?;

    let (credentials, agent_software) = match agent {
        AgentKind::Codex => {
            let agent = CodexAgent::new();
            let creds = agent.read_system_credentials().await.map_err(|e| {
                anyhow::anyhow!(
                    "Failed to read Codex credentials from system: {}\n\
                     Hint: Ensure you are logged in via 'codex login' or CODEX_HOME is set correctly.",
                    e
                )
            })?;
            (creds, ah_credentials::AgentSoftware::Codex)
        }
        AgentKind::Claude => {
            let agent = ClaudeAgent::new();
            let creds = agent.read_system_credentials().await.map_err(|e| {
                anyhow::anyhow!(
                    "Failed to read Claude credentials from system: {}\n\
                     Hint: On macOS, credentials are in Keychain. On Linux, check ~/.claude/.credentials.json",
                    e
                )
            })?;
            (creds, ah_credentials::AgentSoftware::Claude)
        }
        AgentKind::Cursor => {
            let agent = CursorAgent::new();
            let creds = agent.read_system_credentials().await.map_err(|e| {
                anyhow::anyhow!(
                    "Failed to read Cursor credentials from system: {}\n\
                     Hint: Ensure you are logged into Cursor IDE.",
                    e
                )
            })?;
            (creds, ah_credentials::AgentSoftware::CursorCli)
        }
        AgentKind::Gemini => {
            let agent = GeminiAgent::new();
            let creds = agent.read_system_credentials().await.map_err(|e| {
                anyhow::anyhow!(
                    "Failed to read Gemini credentials from system: {}\n\
                     Hint: Ensure you are logged in via 'gemini' using Sign in with Google.",
                    e
                )
            })?;
            (creds, ah_credentials::AgentSoftware::Gemini)
        }
        AgentKind::Grok => {
            let agent = GrokAgent::new();
            let creds = agent.read_system_credentials().await.map_err(|e| {
                anyhow::anyhow!(
                    "Failed to read Grok credentials from system: {}\n\
                     Hint: Ensure you are logged in via 'grok login', GROK_HOME points to a directory with auth.json, ~/.grok/auth.json exists, or XAI_API_KEY/GROK_CODE_XAI_API_KEY is set.",
                    e
                )
            })?;
            (creds, ah_credentials::AgentSoftware::Grok)
        }
        AgentKind::Agy | AgentKind::Antigravity => {
            let agent = AntiGravityAgent::new();
            // The error lists every location checked (keyring entry and both
            // token files) with the reason each was not used.
            let creds = agent.read_system_credentials().await.map_err(|e| {
                anyhow::anyhow!(
                    "Failed to read AntiGravity credentials from system: {}\n\
                     Hint: run `agy` once and sign in; agy keeps its login in the OS \
                     keyring, or in a token file when the keyring is unavailable.",
                    e
                )
            })?;
            (creds, agent_software)
        }
        // Imported above, one account per login (`import_opencode`).
        AgentKind::Opencode => anyhow::bail!("OpenCode logins are imported per login"),
        // G9 (decisions Q53-Q55): the key or token the agent itself holds.
        // Goose's ChatGPT and SuperGrok logins become held Codex and grok
        // logins on the proxy's store (decision Q57).
        AgentKind::Goose => {
            crate::credentials::endpoint_accounts::goose_import_payload_here(
                ah_credentials::proxy_store::proxy_store_device(config).is_some(),
            )
            .await?
        }
        AgentKind::Qwen => (
            crate::credentials::endpoint_accounts::qwen_import_payload_here()?,
            ah_credentials::AgentSoftware::Qwen,
        ),
        AgentKind::Copilot => (
            crate::credentials::endpoint_accounts::copilot_import_payload_here()?,
            ah_credentials::AgentSoftware::Copilot,
        ),
        // Amp's login for its server; an OAuth login only on the proxy's
        // store, which takes it into custody below (G6).
        AgentKind::Amp => (
            crate::credentials::amp::import_payload(proxy_device.is_some()).await?,
            ah_credentials::AgentSoftware::Amp,
        ),
        // Muse's file-backend `auth.json` (CRED-AREQ14): its Meta entry,
        // verbatim. The proxy does not serve Muse, so no custody applies.
        AgentKind::Muse => (
            crate::credentials::muse::import_payload(source_file, &account_name)?,
            ah_credentials::AgentSoftware::Muse,
        ),
    };

    // `import goose` of Goose's ChatGPT or SuperGrok login stores a Codex or
    // grok login (decision Q57): the proxy store's custody applies to the
    // agent the account becomes.
    let proxy_device = if agent_software == agent_kind_to_software(&agent) {
        proxy_device
    } else {
        // The name was checked for the agent asked for; the account becomes
        // another agent's, so it is checked again before custody retires
        // anything.
        if !registry.is_name_available_for_agent(&account_name, &agent_software).await {
            anyhow::bail!(
                "Account '{}' already exists for {} agent; pass another NAME (nothing was \
                 imported)",
                account_name,
                agent_software.cli_arg()
            );
        }
        let device = proxy_store_device_for(config, agent_software);
        refuse_encrypted_on_proxy_store(device.as_deref(), encrypted, agent_software)?;
        device
    };

    // A remote-proxy placeholder login carries no credential: the proxy host
    // holds the real one (`specs/Remote-LLM-Proxy-Placeholder-Logins.md` § What the device's
    // agent sees, "The placeholder is never imported").
    if ah_credentials::held_placeholder::is_placeholder_login(agent_software, &credentials) {
        anyhow::bail!(
            "the {} login found on this system is a remote LLM proxy placeholder \
             (refresh token `{}`), not a credential: the proxy host holds the real login. Import \
             the login on the proxy host instead.",
            agent_software.cli_arg(),
            ah_credentials::held_placeholder::PLACEHOLDER_REFRESH_TOKEN
        );
    }

    if let Some(existing) = existing {
        if existing.agent != agent_software {
            anyhow::bail!(
                "the login found is a {} login, and '{}' is an account of {}; nothing was stored",
                agent_software.cli_arg(),
                existing.name,
                existing.agent.cli_arg()
            );
        }
        if encrypted {
            anyhow::bail!(
                "'{}' is an existing account; a credential imported into it is stored like its \
                 others, never encrypted at rest (omit --encrypted)",
                existing.name
            );
        }
        return store_in_existing(
            config,
            &existing,
            credentials,
            ah_credentials::vault_account::MintedBy::Import,
            false,
            vault_passphrase,
            json_output,
            "imported",
            ah_credentials::vault_account::HolderServes::Device,
        )
        .await;
    }
    // Decision Q82 rule 2: a login of an account the vault records under
    // another name is imported there, never as a second account.
    crate::credentials::vault_accounts::refuse_new_account_of_existing_identity(
        config,
        &account_name,
        agent_software,
        &credentials,
        vault_passphrase.clone(),
    )
    .await?;

    // Create account metadata
    let mut account = Account::new(account_name.clone(), agent_software);
    account.encrypted = encrypted;
    account.status = AccountStatus::Active;
    account.last_used = Utc::now();
    // Record a rotating login as executor-scoped; other payloads keep an
    // unrecorded kind (see `recorded_login_kind`).
    account.credential_kind =
        crate::credentials::acquisition_service::recorded_login_kind(&agent_software, &credentials);
    // The credential is recorded as an import (Q83).
    crate::credentials::vault_accounts::record_minted_here(
        config,
        &mut account,
        &credentials,
        ah_credentials::vault_account::MintedBy::Import,
    );
    // On the remote LLM proxy's credential store a Codex ChatGPT or Grok
    // OIDC login is taken into custody instead of being stored for sync. The
    // file it was imported from is the other copy: it is moved aside only on
    // the operator's confirmation, asked before anything is stored.
    if let Some(device) = proxy_device.as_deref() {
        if crate::credentials::custody::holdable_login(agent_software, &credentials) {
            return finish_with_custody(
                config,
                account,
                credentials,
                device,
                vault_passphrase,
                "imported",
                json_output,
            )
            .await;
        }
    }

    let executor_scoped = account.credential_kind.is_some();

    // Store in registry
    registry.add_account(account.clone()).await?;
    registry.save().await?;
    // The name is stored again: a removal of it recorded while the vault was
    // locked must not be sealed over the imported account.
    vault_bridge::drop_pending_removal(config, &account.name, &account.agent)?;

    // Write credential file
    let kdf = if encrypted {
        Some(config.kdf_params()?)
    } else {
        None
    };

    let credential_file =
        write_account_credentials(config, &account, &credentials, passphrase, kdf).await?;
    record_google_oauth_client(config, &account, passphrase, RecordGoogleClient::Always).await;

    // Seal the imported credential for sync when this device has a vault,
    // unless it is executor-scoped (a rotating OAuth login). Sealing it here
    // would opt it into every later `push` reconcile, which skips rotating
    // accounts only while they have no vault object. Two machines refreshing
    // one rotating token can invalidate it (refresh-token reuse detection), so
    // it stays on this device until the user pushes it with
    // `--include-rotating`.
    let seal = if executor_scoped {
        None
    } else {
        Some(
            vault_bridge::seal_after_store(
                config,
                &account.name,
                &account.agent,
                vault_passphrase,
                passphrase,
            )
            .await,
        )
    };
    let label = vault_bridge::account_label(&account.name, &account.agent);

    if json_output {
        let vault_object = match &seal {
            Some(vault_bridge::SealAfterStore::Sealed(id)) => Some(id.clone()),
            _ => None,
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "action": "imported",
                "account": account_name,
                "agent": format!("{:?}", agent),
                "encrypted": encrypted,
                "credential_file": credential_file.display().to_string(),
                "credential_kind": account.credential_kind.map(|kind| kind.as_str()),
                "vault_object": vault_object,
            }))?
        );
    } else {
        print_add_output(&account, &credential_file, true);
        if let Some(seal) =
            seal.as_ref().filter(|seal| **seal != vault_bridge::SealAfterStore::KeptLocal)
        {
            eprintln!("  {}", vault_bridge::seal_after_store_note(seal));
        }
    }
    // The rotating notice goes to stderr in both modes, so `--json` stdout
    // stays a single JSON document. A Muse Meta-account login has no
    // refresh-token hazard and no LLM proxy custody, so its note says what
    // keeps it on this device instead (CRED-AREQ14).
    let muse_login = agent_software == ah_credentials::AgentSoftware::Muse
        && ah_credentials::muse_login::is_account_login(&credentials);
    if muse_login && matches!(seal, None | Some(vault_bridge::SealAfterStore::KeptLocal)) {
        eprintln!("  Note: {}", muse_login_kept_local_note(&label));
    } else if matches!(seal, None | Some(vault_bridge::SealAfterStore::KeptLocal)) {
        eprintln!(
            "  Note: {}",
            vault_bridge::rotating_credential_warning(&label)
        );
        eprintln!(
            "  {}",
            vault_bridge::rotating_import_kept_local_note(&label)
        );
    }

    Ok(())
}

/// `ah credentials resolve` (`RAR6`): report the repository LLM policy this
/// checkout resolves to.
///
/// The resolution itself is `RAR3`'s -- `preview_policy_inputs` reads the
/// governed repositories, their `[repo.llm-policy]` layers, the routing layers
/// and the configured accounts exactly as a launch does, and
/// `resolve_session_llm_policy` intersects them. This command formats that
/// answer; it must never compute a second one, or `resolve` and a real launch
/// could disagree, which is the one thing it exists to rule out.
async fn resolve_repo_llm_policy(
    config: &CredentialsConfig,
    agent: Option<&str>,
    repos: &[String],
    profile: Option<&str>,
    explain: bool,
    json: bool,
) -> Result<()> {
    use ah_execution_profiles::session_policy::resolve_session_llm_policy;

    if let Some(profile) = profile {
        // The grant lives in the profile's contract, which this command does
        // not resolve; saying so beats quietly ignoring the flag.
        anyhow::bail!(
            "--profile {profile} is not resolved yet: pass the repositories with --repo, or \
             use `ah execution-profile preview --profile {profile}`"
        );
    }

    let start = std::env::current_dir()
        .map_err(|error| anyhow::anyhow!("cannot read the current directory: {error}"))?;
    let Some(inputs) = crate::agent::repo_llm_policy::preview_policy_inputs(&start, config).await?
    else {
        if json {
            println!(
                "{}",
                json!({ "governedRepositories": [], "policy": serde_json::Value::Null })
            );
        } else {
            println!(
                "No repository LLM policy applies here: no governed repository constrains \
                 providers or accounts, and no account is configured."
            );
        }
        return Ok(());
    };

    let grant: Option<Vec<String>> = (!repos.is_empty()).then(|| repos.to_vec());
    let resolved = match resolve_session_llm_policy(&inputs, grant.as_deref(), agent) {
        Ok(resolved) => resolved,
        Err(error) => {
            // A disjoint policy names the repositories that conflict, which is
            // the answer here rather than a failure to produce one.
            if json {
                println!("{}", json!({ "error": error.to_string() }));
            } else {
                println!("Refused: {error}");
            }
            return Ok(());
        }
    };

    let policy = &resolved.policy;
    if json {
        let mut payload = json!({
            "governedRepositories": policy.governed_repositories,
            "remainingRepositories": resolved.remaining_repositories,
            "historyExposedRepositories": resolved.history_exposed_repositories,
            "parkedRepositories": resolved.parked_repositories,
            "allowedProviders": policy.allowed_providers,
            "providersRestricted": policy.providers_restricted,
            "allowedAccounts": policy.allowed_accounts,
            "preferredAccounts": policy.preferred_accounts,
            "associatedAccount": resolved.associated_account,
            "manifestOnlyTriage": resolved.manifest_only_triage,
        });
        if explain {
            let origins: Vec<serde_json::Value> = inputs
                .workspace_repositories
                .iter()
                .map(|repo| {
                    json!({
                        "repository": repo.id,
                        "remoteUrl": repo.remote_url,
                        "path": repo.path,
                        "policyLayers": repo
                            .policy_layers
                            .iter()
                            .map(|layer| layer.scope.to_string())
                            .collect::<Vec<_>>(),
                    })
                })
                .collect();
            payload["origins"] = serde_json::Value::Array(origins);
            payload["ignoredRoutingScopes"] = json!(policy.ignored_routing_scopes);
        }
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }

    println!(
        "Governed repositories: {}",
        join_or_dash(&policy.governed_repositories)
    );
    println!(
        "  remaining:       {}",
        join_or_dash(&resolved.remaining_repositories)
    );
    if !resolved.history_exposed_repositories.is_empty() {
        println!(
            "  history exposes: {}",
            join_or_dash(&resolved.history_exposed_repositories)
        );
    }
    if !resolved.parked_repositories.is_empty() {
        println!(
            "  parked:          {}",
            join_or_dash(&resolved.parked_repositories)
        );
    }
    println!(
        "Allowed providers: {}{}",
        join_or_dash(&policy.allowed_providers),
        if policy.providers_restricted {
            " (restricted)"
        } else {
            ""
        }
    );
    println!(
        "Allowed accounts:  {}",
        join_or_dash(&policy.allowed_accounts)
    );
    println!(
        "Preferred order:   {}",
        join_or_dash(&policy.preferred_accounts)
    );
    match &resolved.associated_account {
        Some(account) => println!("Would bind:        {account}"),
        None => println!("Would bind:        (ambient credentials)"),
    }
    if resolved.manifest_only_triage {
        println!("Manifest-only triage: yes");
    }
    if explain {
        println!("\nWhere the constraints come from:");
        for repo in &inputs.workspace_repositories {
            let scopes: Vec<String> =
                repo.policy_layers.iter().map(|layer| layer.scope.to_string()).collect();
            println!("  {}: {}", repo.id, join_or_dash(&scopes));
        }
        if !policy.ignored_routing_scopes.is_empty() {
            println!(
                "  ignored (untrusted) routing scopes: {}",
                join_or_dash(&policy.ignored_routing_scopes)
            );
        }
    }
    Ok(())
}

/// A comma-separated list, or `-` when there is nothing to list -- so an empty
/// set reads as an answer rather than as a missing line.
fn join_or_dash(values: &[String]) -> String {
    if values.is_empty() {
        "-".to_string()
    } else {
        values.join(", ")
    }
}

async fn list_accounts(config: &CredentialsConfig, json: bool, compact: bool) -> Result<()> {
    let registry = load_registry(config).await?;
    // An account merged into another (decision Q82 rule 5) is listed under
    // that account: its entry here only keeps the key file where it is.
    let accounts: Vec<_> = registry
        .all_accounts()
        .await
        .into_iter()
        .filter(|account| account.vault.as_ref().is_none_or(|view| view.merged_into.is_none()))
        .collect();
    let this_device = ah_credentials::held::this_host_device_id(config);

    if json {
        let accounts = accounts
            .iter()
            .map(|account| list_account_json(config, account, this_device.as_deref()))
            .collect::<Result<Vec<_>>>()?;
        let payload = json!({ "accounts": accounts });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }

    if accounts.is_empty() {
        println!("No stored credentials.");
        return Ok(());
    }

    // The custodian holds the logins the LLM proxy serves; one it holds
    // without serving it is listed "not served" (migration step 4).
    let custodians = ah_credentials::vault_account::custodian_devices(
        accounts.iter(),
        ah_credentials::proxy_store::proxy_store_device(config).as_deref(),
    );
    let mut grouped: BTreeMap<String, Vec<_>> = BTreeMap::new();
    for acct in &accounts {
        let key = format!("{:?}", acct.agent);
        grouped.entry(key).or_default().push(acct);
    }

    for (agent, list) in grouped {
        println!("{} Accounts:", agent);
        for acct in list {
            if compact {
                println!("- {} [{}]", acct.name, list_status_label(acct, true));
            } else {
                let fields = ah_credentials::vault_account::AccountListFields::of(acct);
                let mut notes = Vec::new();
                if let Some(plan) = &fields.plan {
                    notes.push(plan.clone());
                }
                if fields.unclaimed {
                    notes.push(
                        "unclaimed (sealed by an older release; no holder recorded)".to_string(),
                    );
                }
                if !fields.in_vault {
                    notes.push("not yet in the vault".to_string());
                }
                if !fields.identity_shared_with.is_empty() {
                    notes.push(format!(
                        "shares its identity with {} (`ah credentials merge` joins them)",
                        fields.identity_shared_with.join(", ")
                    ));
                }
                println!(
                    "  {} {} (aliases: {}){}",
                    acct.name,
                    list_status_label(acct, false),
                    if acct.aliases.is_empty() {
                        "-".to_string()
                    } else {
                        acct.aliases.join(", ")
                    },
                    if notes.is_empty() {
                        String::new()
                    } else {
                        format!("  {}", notes.join(" · "))
                    }
                );
                let legacy = legacy_key_present(config, acct);
                let on_disk = with_secrets_on_disk(config, acct);
                for credential in ah_credentials::vault_account::credential_list_entries(
                    &on_disk,
                    this_device.as_deref(),
                    legacy,
                ) {
                    println!("     {}", credential_line(&credential, &custodians));
                }
            }
        }
        println!();
    }

    Ok(())
}

/// `account` as listed: a credential whose secret file is no longer in the
/// store (deleted by hand, lost with a restored backup) has no secret here,
/// whatever its recorded `key_path` says (Q76: `secret missing`).
fn with_secrets_on_disk(
    config: &CredentialsConfig,
    account: &ah_credentials::Account,
) -> ah_credentials::Account {
    let mut listed = account.clone();
    let Ok(dir) = config.storage_dir() else {
        return listed;
    };
    for credential in &mut listed.credentials {
        let gone = credential.key_path.as_deref().is_some_and(|path| {
            let path = std::path::Path::new(path);
            let encrypted = path.with_extension("enc");
            !dir.join(path).is_file() && !dir.join(encrypted).is_file()
        });
        if gone {
            credential.key_path = None;
        }
    }
    listed
}

/// Whether the login a registry entry stores before the vault recorded it
/// (`keys/<name>/<agent>.{json,enc}`) is on this device.
fn legacy_key_present(config: &CredentialsConfig, account: &ah_credentials::Account) -> bool {
    credential_file_path(config, &account.name, &account.agent, account.encrypted)
        .is_ok_and(|path| path.is_file())
}

/// One account of `ah credentials list --json`: the registry fields it
/// always had, and the fields of the vault account registry
/// (`specs/Vault-Account-Credentials-Operations.md` § CLI presentation,
/// decision Q90): `state`, `identity` (its source, never the hash), `plan`,
/// `limits`, `in_vault`, `identity_shared_with` and `credentials`. No field
/// carries a secret.
fn list_account_json(
    config: &CredentialsConfig,
    account: &ah_credentials::Account,
    this_device: Option<&str>,
) -> Result<serde_json::Value> {
    let mut value = serde_json::to_value(account)?;
    let fields = ah_credentials::vault_account::AccountListFields::of(account);
    let credentials = ah_credentials::vault_account::credential_list_entries(
        &with_secrets_on_disk(config, account),
        this_device,
        legacy_key_present(config, account),
    );
    if let Some(object) = value.as_object_mut() {
        // The registry's own view tables are rendered below, not as stored.
        object.remove("vault");
        object.insert("state".into(), serde_json::to_value(fields.state)?);
        object.insert("identity".into(), serde_json::to_value(fields.identity)?);
        object.insert("plan".into(), serde_json::to_value(&fields.plan)?);
        object.insert("limits".into(), serde_json::to_value(&fields.limits)?);
        object.insert("in_vault".into(), serde_json::to_value(fields.in_vault)?);
        object.insert(
            "identity_shared_with".into(),
            serde_json::to_value(&fields.identity_shared_with)?,
        );
        object.insert("credentials".into(), serde_json::to_value(&credentials)?);
        // Every key of the record, `null` when it has none (spec
        // `Account-Onboarding.md` § Shown), in place of the stored table.
        object.insert(
            "standing".into(),
            crate::credentials::standing_cmd::account_standing_json(account),
        );
    }
    Ok(value)
}

/// The indented line of one credential in `ah credentials list`: label,
/// kind, holder (and whether the proxy serves it), state, and whether its
/// secret is here (`specs/Vault-Account-Credentials-Operations.md` § CLI
/// presentation).
fn credential_line(
    credential: &ah_credentials::vault_account::CredentialListEntry,
    custodians: &std::collections::BTreeSet<String>,
) -> String {
    use ah_credentials::vault_account::{CredentialReuse, EntryState, HolderServes};
    let holder = match (&credential.holder, credential.kind) {
        (_, CredentialReuse::Reusable) => "every device".to_string(),
        (Some(holder), _) => {
            let mut phrase = if holder.this_device {
                "held here".to_string()
            } else {
                format!(
                    "held by {}",
                    holder.device_name.as_deref().unwrap_or(&holder.device)
                )
            };
            if holder.serves == HolderServes::LlmProxy {
                phrase.push_str(", served by the LLM proxy");
            } else if custodians.contains(&holder.device) {
                phrase.push_str(", not served");
            }
            phrase
        }
        (None, _) => "no holder recorded".to_string(),
    };
    let state = match (&credential.holder_state, credential.state) {
        (_, EntryState::Retired) => "retired".to_string(),
        (_, EntryState::Removed) => "removed".to_string(),
        (Some(reported), _) => reported.state.replace('_', " "),
        (None, _) => "active".to_string(),
    };
    let secret = if credential.state != EntryState::Active {
        "none"
    } else if credential.secret_here {
        "here"
    } else {
        "not here"
    };
    let mut line = format!(
        "{:<14} {:<13} {holder} · {state}   secret: {secret}",
        if credential.label.is_empty() {
            "-"
        } else {
            &credential.label
        },
        credential.kind.as_str()
    );
    if !credential.in_vault {
        line.push_str("   (not yet in the vault)");
    }
    if credential.local_copy.is_some() {
        line.push_str("   retired copy here (`ah credentials remove` deletes it)");
    }
    if let Some(conflict) = &credential.conflict {
        line.push_str(&format!("   conflict: {conflict}"));
    }
    line
}

/// `ah credentials remove <ACCOUNT>`: revoke the account's login mailbox on
/// its recorded server first — a registration left behind would never expire
/// on the server (`specs/Email-Login-Link-Forwarding.md` § "CLI") — then
/// remove the account. A failed revoke stops here unless `force`.
pub(crate) async fn remove_account_revoking_first(
    cli_config: &ConfigResult,
    config: &CredentialsConfig,
    identifier: &str,
    force: bool,
    json: bool,
) -> Result<()> {
    use crate::credentials::vault_accounts::{LifecycleCommandOutcome, run_lifecycle_command};
    use ah_credentials::vault_account::{EntryState, Selector};
    let selector = Selector::parse(identifier).map_err(|error| anyhow::anyhow!("{error}"))?;
    // The registry entry this device keeps of the account (a name, an alias,
    // or `<agent>:<name>`), when it has one.
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;
    let local = match selector.agent {
        Some(agent) => registry
            .all_accounts()
            .await
            .into_iter()
            .find(|account| selector.matches_account(account) && account.agent == agent),
        None => registry.find_account(&selector.account).await,
    };
    if !selector.is_credential() {
        if let Some(target) = &local {
            crate::credentials::email_forwarding::revoke_before_remove(
                cli_config, config, target, force,
            )
            .await?;
        }
    }
    // An account of the vault, or one credential of it, is removed from any
    // device (decision Q89); anything else as before.
    match run_lifecycle_command(config, identifier, EntryState::Removed, force, json).await? {
        LifecycleCommandOutcome::Done => Ok(()),
        LifecycleCommandOutcome::RetiredCopy | LifecycleCommandOutcome::NotInVault => {
            let name = local.as_ref().map_or(selector.account.as_str(), |account| &account.name);
            remove_account(config, name, json).await
        }
    }
}

async fn remove_account(config: &CredentialsConfig, identifier: &str, json: bool) -> Result<()> {
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;

    let target = registry
        .find_account(identifier)
        .await
        .ok_or_else(|| anyhow::anyhow!("Account '{}' not found", identifier))?;

    // A retired copy (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § Retiring the other copies):
    // removing it is the operator's confirmation, so its renamed key file and
    // the AH-managed home copies carrying the handed-over token go too. A
    // held login's refresh journal goes with it; its vault tombstone stays.
    let mut removed_retired = Vec::new();
    if target.status == AccountStatus::Retired {
        // The retired copy is the restorable one while a handover of it from
        // this device is under way (decision Q72).
        crate::credentials::vault_accounts::refuse_retired_copy_removal(config, &target).await?;
        let mut files = ah_credentials::custody::retired_key_files(config, &target);
        if let (Some(holder), Some(managed)) = (
            target.holder.as_ref(),
            crate::credentials::custody::managed_home_file(target.agent),
        ) {
            for file in ah_credentials::custody::retired_siblings(
                &managed,
                ah_credentials::custody::RETIRED_SUFFIX,
            ) {
                let same = std::fs::read(&file)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                    .and_then(|payload| {
                        ah_credentials::custody::refresh_token_sha256(target.agent, &payload)
                    })
                    .is_some_and(|sha| sha == holder.handed_over_refresh_token_sha256);
                if same {
                    files.push(file);
                }
            }
        }
        for file in files {
            tokio::fs::remove_file(&file).await.map_err(|error| {
                anyhow::anyhow!("remove the retired copy {}: {error}", file.display())
            })?;
            removed_retired.push(file);
        }
    } else if target.holder.is_some() {
        let _ = ah_credentials::held::remove_journal(config, &target).await;
    }

    registry
        .remove_account_by_name_and_agent(&target.name, &target.agent)
        .await?
        .ok_or_else(|| anyhow::anyhow!("Account '{}' not found", identifier))?;
    registry.save().await?;

    // Remove credential files (both enc/plain variants if present)
    crate::credentials::vault_bridge::remove_credential_files(config, &target).await?;

    // Tell the vault, so the removal reaches the other devices as a tombstone
    // instead of coming back with their next pull (Self-Hosted-Fleet G9c). A
    // vault failure never undoes the removal; it is reported.
    let (vault_removal, vault_removal_note) =
        match crate::credentials::vault_bridge::sync_removal(config, &target).await {
            Ok(outcome) => {
                let (word, note) = outcome.describe();
                (word, note)
            }
            Err(error) => (
                "failed",
                format!("The removal could not be recorded in the vault: {error:#}"),
            ),
        };

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "removed": target.name,
                "vault_removal": vault_removal,
                "removed_retired_files": removed_retired
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>(),
            }))?
        );
    } else {
        println!("Removed credentials for account '{}'", target.name);
        if vault_removal != "not-synced" {
            println!("{vault_removal_note}");
        }
    }
    Ok(())
}

/// The registry account `reauth` or `verify` (`verb`) acts on for
/// `identifier`: an account name or alias, `<agent>:<name>`, or a credential
/// selector `[<agent>:]<name>/<credential>` (decision Q89 of
/// `specs/Vault-Account-Credentials-Operations.md`; the label or id of one
/// credential of the account). Both act on a credential on its holder: a
/// credential whose secret is not on this device is refused, naming its
/// holder.
pub(crate) async fn account_for_credential_command(
    config: &CredentialsConfig,
    registry: &AccountRegistry,
    identifier: &str,
    verb: &str,
) -> Result<ah_credentials::Account> {
    use ah_credentials::vault_account::Selector;
    let not_found = || anyhow::anyhow!("Account '{}' not found", identifier);
    let Ok(selector) = Selector::parse(identifier) else {
        return registry.find_account(identifier).await.ok_or_else(not_found);
    };
    if selector.agent.is_none() && selector.credential.is_none() {
        return registry.find_account(identifier).await.ok_or_else(not_found);
    }
    let accounts: Vec<ah_credentials::Account> = registry
        .all_accounts()
        .await
        .into_iter()
        .filter(|account| selector.matches_account(account))
        .collect();
    let Some(wanted) = selector.credential.as_deref() else {
        return match accounts.as_slice() {
            [account] => Ok(account.clone()),
            [] => Err(not_found()),
            _ => anyhow::bail!(
                "`{identifier}` names {} accounts; name the agent (`<agent>:<name>`)",
                accounts.len()
            ),
        };
    };
    let this_device = ah_credentials::held::this_host_device_id(config);
    let mut held_elsewhere = Vec::new();
    for account in &accounts {
        for credential in account
            .credentials
            .iter()
            .filter(|credential| credential.label == wanted || credential.id == wanted)
        {
            if credential.secret_here() {
                return Ok(account.clone());
            }
            if let Some(holder) = credential
                .holder
                .as_ref()
                .filter(|holder| Some(holder.device.as_str()) != this_device.as_deref())
            {
                held_elsewhere.push(holder.device_name.clone().unwrap_or(holder.device.clone()));
            }
        }
    }
    if !held_elsewhere.is_empty() {
        anyhow::bail!(
            "`ah credentials {verb} {identifier}` acts on a credential on its holder, and that \
             credential is held by {}: run it there",
            held_elsewhere.join(", ")
        );
    }
    anyhow::bail!(
        "no credential of this device matches `{identifier}` (`ah credentials list` shows each \
         account's credentials by label)"
    )
}

/// `ah credentials note <ACCOUNT> <TEXT>` / `--clear` (RLP-AREQ7,
/// `specs/CLI/credentials.md` § `ah credentials note`): set, replace or
/// remove the operator's note on one account of this host's registry. The
/// registry holds it (not the proxy's health file, which the proxy alone
/// writes), stamped with the time it was written.
async fn note_account(
    config: &CredentialsConfig,
    identifier: &str,
    text: Option<&str>,
    json: bool,
) -> Result<()> {
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;
    let account = account_for_note(&registry, identifier).await?;
    let at_ms = chrono::Utc::now().timestamp_millis();
    registry.set_note(&account.name, &account.agent, text, at_ms).await?;
    registry.save().await?;
    let id = format!("{}:{}", account.agent.cli_arg(), account.name);
    if json {
        println!(
            "{}",
            serde_json::json!({
                "account": id,
                "note": text.map(str::trim),
                "note_at_ms": text.map(|_| at_ms),
            })
        );
    } else if text.is_some() {
        println!("Noted {id}");
    } else {
        println!("Cleared the note of {id}");
    }
    Ok(())
}

/// The one registry account `ah credentials note` acts on for `identifier`:
/// `<agent>:<name>`, a name or an alias. A note belongs to an account, so a
/// credential selector is refused, and a name several agents share asks for
/// the `<agent>:` prefix.
async fn account_for_note(
    registry: &AccountRegistry,
    identifier: &str,
) -> Result<ah_credentials::Account> {
    one_registry_account(registry, identifier, "a note").await
}

/// The one registry account `identifier` names (`<agent>:<name>`, a name or
/// an alias), for a command that acts on `what` of an account (`a note`, `a
/// standing`). A credential selector is refused, and a name several agents
/// share asks for the `<agent>:` prefix.
pub(crate) async fn one_registry_account(
    registry: &AccountRegistry,
    identifier: &str,
    what: &str,
) -> Result<ah_credentials::Account> {
    use ah_credentials::vault_account::Selector;
    let selector = Selector::parse(identifier)?;
    if selector.is_credential() {
        anyhow::bail!(
            "`{identifier}` names a credential; {what} belongs to an account \
             (`<agent>:<name>`)"
        );
    }
    let mut matching: Vec<ah_credentials::Account> = registry
        .all_accounts()
        .await
        .into_iter()
        .filter(|account| selector.matches_account(account))
        .collect();
    match matching.len() {
        1 => Ok(matching.remove(0)),
        0 => anyhow::bail!("Account '{identifier}' not found"),
        count => anyhow::bail!(
            "`{identifier}` names {count} accounts; name the agent (`<agent>:<name>`)"
        ),
    }
}

async fn verify_account(
    config: &CredentialsConfig,
    identifier: &str,
    passphrase: Option<&str>,
    method: ReauthMethod,
    browser_profile: &str,
    timeout_seconds: u64,
    json: bool,
) -> Result<()> {
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;

    let mut account =
        account_for_credential_command(config, &registry, identifier, "verify").await?;

    if method == ReauthMethod::Web {
        crate::credentials::web_reauth::build_web_acquisition_options(
            config,
            &account.name,
            account.agent,
            browser_profile,
            timeout_seconds,
        )?;
    }

    let options = HealthCheckOptions {
        force: true,
        skip_api_probe: false,
        passphrase: passphrase.map(ToOwned::to_owned),
        ..Default::default()
    };
    let health = check_account_health(config, &mut account, &options).await;
    account.status = health.new_status.clone();
    account.telemetry = health.telemetry.clone();

    let verified = !health.skipped
        && health.error.is_none()
        && matches!(health.new_status, AccountStatus::Active);
    if verified {
        account.mark_used();
    }

    registry.remove_account_by_name_and_agent(&account.name, &account.agent).await?;
    registry.add_account(account.clone()).await?;
    registry.save().await?;

    let usage = verify_usage(config, &account, &health).await?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&verify_output_json(
                &account,
                &health,
                usage.as_ref(),
                method,
                browser_profile
            ))?
        );
    } else if verified {
        println!("{}", verify_success_line(&account, &health));
    }

    if health.skipped {
        anyhow::bail!(
            "Credential verification skipped for '{}': {}",
            account.name,
            health.skip_reason.as_deref().unwrap_or("verification skipped")
        );
    }

    if let Some(error) = health.error {
        anyhow::bail!(
            "Credential verification failed for '{}': {}",
            account.name,
            error
        );
    }

    if !verified {
        anyhow::bail!(
            "Credential verification failed for '{}': status is {}",
            account.name,
            account_status_json_label(&account.status)
        );
    }

    Ok(())
}

/// What `ah credentials reauth` takes beyond the account and the workflow.
#[derive(Debug, Clone, Copy)]
struct ReauthOptions<'a> {
    /// `--allow-kind-change`: replace a Claude setup token with a regular
    /// Claude login (a rotating, executor-scoped credential).
    allow_kind_change: bool,
    /// `--claude-bin`: the Claude Code binary for the setup-token mint and
    /// the regular login.
    claude_bin: &'a str,
    /// `--json`: print a JSON object instead of text.
    json: bool,
}

/// The kind the stored credential has: the registry's label, else what the
/// stored payload classifies as (`None` when it cannot be read).
async fn stored_credential_kind(
    config: &CredentialsConfig,
    account: &Account,
    passphrase: Option<&str>,
) -> Option<CredentialKind> {
    if let Some(kind) = account.credential_kind {
        return Some(kind);
    }
    let payload = read_account_credentials(config, account, passphrase).await.ok()?;
    Some(CredentialKind::classify_deep(&account.agent, &payload))
}

/// Re-authenticate an account, choosing the acquirer by the credential kind it
/// holds (`specs/Credentials-Management.md`, `ah credentials reauth`).
///
/// * A Claude account holding a setup token (`LongLivedIssuedToken`) is
///   re-minted as a setup token through the `ah credentials mint` path, so the
///   kind, the shared sync tier and the file shape are kept. A regular Claude
///   login would replace the shareable token with a rotating, executor-scoped
///   one, so that needs `--allow-kind-change`, and a warning is printed before
///   anything is driven.
/// * Every other account re-runs its agent's login. The registry then records
///   the kind of the login that was stored, so the label and the payload agree.
///
/// A failed or cancelled mint or login stores nothing: the credential file and
/// the registry entry stay as they were.
async fn reauth_account(
    config: &CredentialsConfig,
    identifier: &str,
    passphrase: Option<&str>,
    method: ReauthMethod,
    browser_profile: &str,
    timeout_seconds: u64,
    options: ReauthOptions<'_>,
) -> Result<()> {
    let json = options.json;
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;

    let existing = account_for_credential_command(config, &registry, identifier, "reauth").await?;

    let holds_setup_token = existing.agent == AgentSoftware::Claude
        && stored_credential_kind(config, &existing, passphrase).await
            == Some(CredentialKind::LongLivedIssuedToken);
    if holds_setup_token {
        if !options.allow_kind_change {
            if method == ReauthMethod::Web {
                anyhow::bail!(
                    "account '{}' holds a Claude setup token (long-lived-issued-token); \
                     `--method web` would replace it with a regular Claude login \
                     (rotating-token) that cannot be shared across executors. Run `ah credentials \
                     reauth {}` to mint a new setup token, or pass --allow-kind-change to replace \
                     it with a regular login on purpose",
                    existing.name,
                    existing.name
                );
            }
            return reauth_setup_token(config, &existing, options.claude_bin, json).await;
        }
        eprintln!(
            "warning: replacing the Claude setup token of '{}' (long-lived-issued-token) with a \
             regular Claude login (rotating-token): the account stops being shareable across \
             executors, and only one executor may hold the login. `ah credentials reauth {}` \
             without --allow-kind-change mints a new setup token instead.",
            existing.name, existing.name
        );
    }

    let web_options = match method {
        ReauthMethod::Native => None,
        ReauthMethod::Web => Some(
            crate::credentials::web_reauth::build_web_acquisition_options(
                config,
                &existing.name,
                existing.agent,
                browser_profile,
                timeout_seconds,
            )?,
        ),
    };

    let acq = match existing.agent {
        AgentSoftware::Codex => {
            reacquire_reauth(
                &CodexAgent::new(),
                &existing,
                passphrase,
                config,
                web_options.clone(),
            )
            .await?
        }
        AgentSoftware::Claude => {
            let claude = if options.claude_bin == "claude" {
                ClaudeAgent::new()
            } else {
                ClaudeAgent::with_binary_path(options.claude_bin)
            };
            reacquire_reauth(&claude, &existing, passphrase, config, web_options.clone()).await?
        }
        AgentSoftware::CursorCli => {
            reacquire_reauth(
                &CursorAgent::new(),
                &existing,
                passphrase,
                config,
                web_options.clone(),
            )
            .await?
        }
        AgentSoftware::Gemini => {
            reacquire_reauth(
                &GeminiAgent::new(),
                &existing,
                passphrase,
                config,
                web_options.clone(),
            )
            .await?
        }
        AgentSoftware::Grok => {
            reacquire_reauth(
                &GrokAgent::new(),
                &existing,
                passphrase,
                config,
                web_options.clone(),
            )
            .await?
        }
        AgentSoftware::AntiGravity | AgentSoftware::Antigravity => {
            reacquire_reauth(
                &AntiGravityAgent::new(),
                &existing,
                passphrase,
                config,
                web_options.clone(),
            )
            .await?
        }
        _ => {
            anyhow::bail!(
                "Agent '{}' does not support credential re-authentication",
                existing.agent.cli_arg()
            );
        }
    };

    let mut updated = existing.clone();
    updated.status = if acq.acquisition.is_expired() {
        AccountStatus::Expired
    } else {
        AccountStatus::Active
    };
    updated.last_used = Utc::now();
    // The registry records the kind of the credential file just written. A
    // confirmed change from a setup token takes the new login's kind outright;
    // otherwise a shared kind the new login does not contradict is kept, and
    // a stale executor-scoped label is dropped when the new login is not one.
    let recorded = acq.account.credential_kind;
    updated.credential_kind = if holds_setup_token {
        recorded
    } else {
        recorded.or(existing.credential_kind.filter(|kind| !kind.requires_executor_scope()))
    };
    if method == ReauthMethod::Web {
        updated.browser_profile = Some(browser_profile.to_string());
    }
    // A login the remote LLM proxy holds keeps its holder record; the new
    // login starts a new token family, so the recorded refresh failure is
    // cleared and a refresh journal of the replaced login is dropped under
    // the credential-file lock (`specs/Remote-LLM-Proxy-Held-Logins.md` § Refreshing a
    // held login: a stale `received` answer is never merged over it).
    if let Some(holder) = updated.holder.as_mut() {
        if updated.status != AccountStatus::Retired {
            holder.last_refresh_error.clear();
            holder.last_refresh_error_reason.clear();
            let _lock = ah_credentials::storage::lock_account_credentials(config, &updated).await?;
            ah_credentials::held::remove_journal(config, &updated).await?;
        }
    }

    registry
        .remove_account_by_name_and_agent(&existing.name, &existing.agent)
        .await?;
    registry.add_account(updated.clone()).await?;
    registry.save().await?;
    // The credential keeps its id and label; its new token family is recorded
    // by the next publish (Q85, "Re-authentication").
    if let Ok(payload) = read_account_credentials(config, &updated, passphrase).await {
        crate::credentials::vault_accounts::record_new_family_here(
            config,
            &updated.name,
            updated.agent,
            &payload,
        )
        .await?;
    }

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "account": updated.name,
                "status": format!("{:?}", updated.status),
                "method": format!("{:?}", method),
                "credential_kind": updated.credential_kind.map(|kind| kind.as_str()),
                "browser_profile": if method == ReauthMethod::Web { Some(browser_profile) } else { None }
            }))?
        );
    } else if method == ReauthMethod::Web {
        println!(
            "Re-authenticated {} via browser profile {}",
            updated.name.as_str().green(),
            browser_profile.green()
        );
    } else {
        println!("Re-authenticated {}", updated.name.as_str().green());
    }
    Ok(())
}

/// Re-mint the setup token of a Claude account through the `ah credentials
/// mint` path (`mint.rs`): the same `claude setup-token` run, the same
/// `LongLivedIssuedToken` payload and the same store step, which replaces the
/// old token only after the new one parsed. A mint that fails, is cancelled or
/// yields no token returns before anything is written.
async fn reauth_setup_token(
    config: &CredentialsConfig,
    existing: &Account,
    claude_bin: &str,
    json: bool,
) -> Result<()> {
    crate::credentials::mint::run_mint(
        config,
        crate::credentials::mint::MintArgs::claude_setup_token(&existing.name, claude_bin, json),
    )
    .await?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "account": existing.name,
                "status": "Active",
                "method": "SetupToken",
                "credential_kind": CredentialKind::LongLivedIssuedToken.as_str(),
                "browser_profile": serde_json::Value::Null,
            }))?
        );
    } else {
        println!(
            "Re-minted the setup token of {}",
            existing.name.as_str().green()
        );
    }
    Ok(())
}

/// Run `acquirer`'s login for `existing` and store it as that account's
/// credential file; the registry is left to the caller
/// ([`AcquisitionService::reacquire_and_store`]).
async fn reacquire_reauth<A: CredentialAcquirer>(
    acquirer: &A,
    existing: &Account,
    passphrase: Option<&str>,
    config: &CredentialsConfig,
    options: Option<AcquisitionOptions>,
) -> Result<crate::credentials::StoredAcquisition> {
    let options = match options {
        Some(options) => options,
        None => AcquisitionOptions::with_temp_root(config.temp_dir()?),
    };
    let stored = crate::credentials::AcquisitionService::new(config.clone())
        .reacquire_and_store(acquirer, existing, passphrase, Some(options))
        .await?;
    // Cleanup stale temp dirs opportunistically
    let _ = cleanup_temp_dirs(config, 24 * 3600).await;
    Ok(stored)
}

async fn encrypt_account(
    config: &CredentialsConfig,
    identifier: &str,
    passphrase: Option<&str>,
    json: bool,
) -> Result<()> {
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;

    let mut account = registry
        .find_account(identifier)
        .await
        .ok_or_else(|| anyhow::anyhow!("Account '{}' not found", identifier))?;

    if account.encrypted {
        anyhow::bail!("Account '{}' is already encrypted", account.name);
    }
    if account.holder.is_some() && account.status != AccountStatus::Retired {
        anyhow::bail!(
            "{}: {} is held by the remote LLM proxy, which cannot open an encrypted account",
            crate::credentials::custody::CREDENTIAL_HELD_BY_LLM_PROXY,
            account.name
        );
    }

    let data = read_account_credentials(config, &account, None).await?;
    account.encrypted = true;
    let kdf = Some(config.kdf_params()?);
    write_account_credentials(config, &account, &data, passphrase, kdf).await?;

    // Remove plaintext file now that an encrypted version has been written
    let plain = credential_file_path(config, &account.name, &account.agent, false)?;
    if plain.exists() {
        let _ = tokio::fs::remove_file(&plain).await;
    }

    registry.remove_account_by_name_and_agent(&account.name, &account.agent).await?;
    registry.add_account(account.clone()).await?;
    registry.save().await?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "account": account.name,
                "encrypted": true
            }))?
        );
    } else {
        println!("Encrypted account {}", account.name.as_str().green());
    }
    Ok(())
}

async fn decrypt_account(
    config: &CredentialsConfig,
    identifier: &str,
    passphrase: Option<&str>,
    json: bool,
) -> Result<()> {
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;

    let mut account = registry
        .find_account(identifier)
        .await
        .ok_or_else(|| anyhow::anyhow!("Account '{}' not found", identifier))?;

    if !account.encrypted {
        anyhow::bail!("Account '{}' is not encrypted", account.name);
    }

    let data = read_account_credentials(config, &account, passphrase).await?;
    account.encrypted = false;
    write_account_credentials(config, &account, &data, None, None).await?;

    // Remove encrypted file now that a plaintext version has been written
    let enc = credential_file_path(config, &account.name, &account.agent, true)?;
    if enc.exists() {
        let _ = tokio::fs::remove_file(&enc).await;
    }

    registry.remove_account_by_name_and_agent(&account.name, &account.agent).await?;
    registry.add_account(account.clone()).await?;
    registry.save().await?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "account": account.name,
                "encrypted": false
            }))?
        );
    } else {
        println!("Decrypted account {}", account.name.as_str().green());
    }
    Ok(())
}

async fn encrypt_status(
    config: &CredentialsConfig,
    filter: Option<&str>,
    json: bool,
    compact: bool,
) -> Result<()> {
    let registry = load_registry(config).await?;
    let mut accounts = registry.all_accounts().await;
    if let Some(f) = filter {
        accounts.retain(|a| a.name == f || a.aliases.iter().any(|al| al == f));
    }

    if accounts.is_empty() {
        anyhow::bail!("No matching accounts found");
    }

    if json {
        let payload: serde_json::Value = json!({
            "accounts": accounts.iter().map(|a| json!({
                "name": a.name,
                "encrypted": a.encrypted
            })).collect::<Vec<_>>()
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        for acct in accounts {
            let state = if acct.encrypted {
                "encrypted"
            } else {
                "plaintext"
            };
            if compact {
                println!("{} ({})", acct.name, state);
            } else {
                println!(
                    "{}: {}",
                    acct.name,
                    if acct.encrypted {
                        state.green()
                    } else {
                        state.yellow()
                    }
                );
            }
        }
    }

    Ok(())
}

fn auto_name(agent: &AgentKind) -> String {
    let ts = Utc::now().format("%Y%m%d%H%M%S");
    format!("{}-{}", format!("{:?}", agent).to_lowercase(), ts)
}

async fn load_registry(config: &CredentialsConfig) -> Result<AccountRegistry> {
    let registry = AccountRegistry::new(config.clone());
    registry.load().await.map(|_| registry).map_err(|e| anyhow::anyhow!(e))
}

fn status_label(status: &AccountStatus, compact: bool) -> String {
    match status {
        AccountStatus::Active => {
            if compact {
                "active".to_string()
            } else {
                "active".green().to_string()
            }
        }
        AccountStatus::Expired => {
            if compact {
                "expired".to_string()
            } else {
                "expired".yellow().to_string()
            }
        }
        AccountStatus::Inactive => {
            if compact {
                "inactive".to_string()
            } else {
                "inactive".dark_grey().to_string()
            }
        }
        AccountStatus::Error => {
            if compact {
                "error".to_string()
            } else {
                "error".red().to_string()
            }
        }
        AccountStatus::Retired => {
            if compact {
                "retired".to_string()
            } else {
                "retired".dark_grey().to_string()
            }
        }
    }
}

/// The status shown for `account` by `ah credentials list`: its status, and
/// for a held or retired login its custody state
/// (`specs/Remote-LLM-Proxy-Held-Logins.md` § Failure behaviour of held logins, "Where it
/// surfaces").
fn list_status_label(account: &ah_credentials::Account, compact: bool) -> String {
    // A standing other than `active` takes the status's place, so the
    // account never reads as usable (`MAS-AREQ8` measure c): its state in
    // the compact list, its one-line form (`payment_expired since Nov 14,
    // by operator: card expired`) otherwise.
    let standing = ah_credentials::standing::standing_of(account);
    let status = if standing.is_active() {
        status_label(&account.status, compact)
    } else if compact {
        standing.state.as_str().to_string()
    } else {
        ah_credentials::standing::describe_standing(
            &standing,
            chrono::Utc::now().timestamp_millis(),
        )
    };
    // An account listed from the vault shows its holders on its credential
    // lines; its compatibility holder record is not a custody of this
    // device's.
    if account.is_metadata_entry() {
        return status;
    }
    match ah_credentials::held::custody_label(account) {
        // A retired account's label already says it.
        Some(custody) if account.status == AccountStatus::Retired => {
            format!("{status} {}", custody.trim_start_matches("retired "))
        }
        Some(custody) => format!("{status}; {custody}"),
        None => status,
    }
}

/// Record the limit windows the verification probe's response reported in the
/// account limits store of the daemon database, and read back the account's
/// usage window for `--json` (`specs/Account-Limits-Dashboard.md`, milestone
/// AL9): its usage window ([`ah_credentials::AccountLimits::usage_window`]),
/// else the API-key requests window a probe reports. `None` when the store
/// has neither (or does not exist yet and the probe reported nothing).
async fn verify_usage(
    config: &CredentialsConfig,
    account: &ah_credentials::Account,
    health: &AccountHealthResult,
) -> Result<Option<ah_credentials::RateLimitInfo>> {
    use ah_credentials::LimitSnapshotSource as _;
    let path = verify_database_path(config)?;
    if health.limit_windows.is_empty() && !path.is_file() {
        return Ok(None);
    }
    // RA-M1b S4c: the probe's windows are recorded through the daemon while
    // one runs; the read-back below opens the file read-only.
    if !health.limit_windows.is_empty() {
        let device_id = crate::daemon::account_limits_import::daemon_device_id()?;
        let now_ms = Utc::now().timestamp_millis();
        let observations = ah_credentials::account_limits::probe_observations(
            account,
            &health.limit_windows,
            &device_id,
            now_ms,
        );
        crate::limit_write::record_observations(
            &path,
            ah_local_db::DEFAULT_TENANT_ID,
            &observations,
        )
        .await?;
    }
    let pool = ah_local_db::connection::open_sqlite_read_only(&path).await?;
    let store = ah_local_db::AccountLimitStore::new(&pool);
    let id = ah_account_limits::account_id(account.agent, &account.name);
    let limits = ah_credentials::StoreLimitSnapshots::load_account(
        &store,
        ah_local_db::DEFAULT_TENANT_ID,
        &id,
    )
    .await?;
    let usage = limits
        .account_limits(account)
        .usage_window()
        .cloned()
        .or_else(|| limits.window(&id, ah_account_limits::WindowKind::PerMinute, "requests"));
    pool.close().await;
    Ok(usage)
}

/// The daemon database `verify` records the probe's windows in and reads the
/// usage back from: `daemon.sqlite` under the credentials configuration's
/// Agent Harbor home when it names one (the layout `AH_HOME` selects; tests
/// point it at a temporary directory), else the daemon's default database.
/// Without the first arm a test run of `verify` opened, and migrated, the
/// developer's own daemon database.
fn verify_database_path(config: &CredentialsConfig) -> Result<std::path::PathBuf> {
    match &config.ah_home_override {
        Some(home) => Ok(home.join("daemon.sqlite")),
        None => Ok(ah_local_db::Database::default_daemon_path()?),
    }
}

fn usage_observation_json(usage: Option<&ah_credentials::RateLimitInfo>) -> serde_json::Value {
    let Some(rate_limits) = usage else {
        return serde_json::Value::Null;
    };
    json!({
        "messages_used": rate_limits.requests_used(),
        "messages_limit": rate_limits.requests_limit,
        "requests_used": rate_limits.requests_used(),
        "requests_remaining": rate_limits.requests_remaining,
        "requests_limit": rate_limits.requests_limit,
        "window_seconds": rate_limits.window_seconds,
        "window_reset_at": rate_limits.reset_at.map(|value| value.to_rfc3339()),
        "observed_at": rate_limits.observed_at.to_rfc3339(),
        "usage_percent": rate_limits.usage_percent,
    })
}

/// The line `ah credentials verify` prints for a verified account.
///
/// A Claude setup token (`CredentialKind::LongLivedIssuedToken`) is never
/// sent by verify: `check_account_health` checks its structure and stated
/// expiry only and reports `api_verified` null (AL-INVALID-FIX). The line
/// says so, so nobody reads "verified" as "the provider accepted it": a
/// revoked setup token passes this check, and only a turn tells.
fn verify_success_line(account: &ah_credentials::Account, health: &AccountHealthResult) -> String {
    let setup_token = account.agent == AgentSoftware::Claude
        && account.credential_kind == Some(ah_credentials::CredentialKind::LongLivedIssuedToken);
    if setup_token && health.api_verified.is_none() {
        format!(
            "{} checked: not probed (setup token); its structure and stated expiry are valid",
            account.name.as_str().green()
        )
    } else {
        format!("{} verified successfully", account.name.as_str().green())
    }
}

fn verify_output_json(
    account: &ah_credentials::Account,
    health: &AccountHealthResult,
    usage: Option<&ah_credentials::RateLimitInfo>,
    method: ReauthMethod,
    browser_profile: &str,
) -> serde_json::Value {
    json!({
        "account": account.name.clone(),
        "status": account_status_json_label(&account.status),
        "method": format!("{:?}", method),
        "browser_profile": if method == ReauthMethod::Web { Some(browser_profile) } else { None },
        "usage": usage_observation_json(usage),
        "api_verified": health.api_verified,
        "error": health.error.clone(),
    })
}

fn account_status_json_label(status: &AccountStatus) -> &'static str {
    match status {
        AccountStatus::Active => "active",
        AccountStatus::Expired => "expired",
        AccountStatus::Inactive => "inactive",
        AccountStatus::Error => "error",
        AccountStatus::Retired => "retired",
    }
}

fn print_add_output(account: &ah_credentials::Account, path: &std::path::Path, imported: bool) {
    let action = if imported { "Imported" } else { "Stored" };
    println!(
        "{} credentials for {} at {}",
        action,
        account.name.as_str().green(),
        path.display()
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_credentials::{Account, AccountStatus, AgentSoftware};
    use std::collections::HashMap;

    fn test_credentials_config(temp_dir: &tempfile::TempDir) -> CredentialsConfig {
        CredentialsConfig {
            storage_path: Some(temp_dir.path().to_path_buf()),
            default_accounts: HashMap::new(),
            auto_verify: Default::default(),
            usage_refresh: Default::default(),
            crypto: Default::default(),
            selection_strategy: Default::default(),
            proxy_auto_switch: false,
            selection: Default::default(),
            minting: Default::default(),
            passkey: Default::default(),
            base_config_dir: None,
            // Isolates the daemon database `verify` records in
            // ([`verify_database_path`]) from the developer's own.
            ah_home_override: Some(temp_dir.path().join("ah-home")),
        }
    }

    /// `verify` reads the usage back from the daemon database under the
    /// configured Agent Harbor home, never the default one (AL19 review: a
    /// test run used to open, and migrate, the developer's own database).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn verify_usage_uses_the_configured_home_database() -> Result<()> {
        let temp_dir = tempfile::TempDir::new().expect("temp credentials dir");
        let config = test_credentials_config(&temp_dir);
        let account = Account::new("work-al19".to_string(), AgentSoftware::Claude);
        let home = config.ah_home_override.clone().expect("a home");
        std::fs::create_dir_all(&home)?;
        let database = ah_local_db::Database::open_sqlite_path(
            &home.join("daemon.sqlite"),
            &ah_local_db::PoolConfig::default(),
        )
        .await?;
        let now_ms = Utc::now().timestamp_millis();
        let windows = ah_account_limits::parse_limit_headers(
            ah_account_limits::LimitProvider::AnthropicApi,
            [
                ("anthropic-ratelimit-requests-limit", "100"),
                ("anthropic-ratelimit-requests-remaining", "42"),
            ],
            now_ms,
        );
        let store = ah_local_db::AccountLimitStore::for_database(&database);
        for observation in ah_credentials::account_limits::probe_observations(
            &account,
            &windows,
            "device-fixture-al19",
            now_ms,
        ) {
            store
                .record_observation(ah_local_db::DEFAULT_TENANT_ID, &observation, None, now_ms)
                .await?;
        }
        database.close().await;

        let health = AccountHealthResult {
            name: account.name.clone(),
            agent: account.agent,
            credential_readable: true,
            credential_valid: true,
            api_verified: None,
            new_status: AccountStatus::Active,
            telemetry: Default::default(),
            error: None,
            skipped: false,
            skip_reason: None,
            limit_windows: Vec::new(),
        };
        let usage = verify_usage(&config, &account, &health)
            .await?
            .expect("the usage recorded in the configured home");
        assert_eq!(usage.requests_used(), Some(58));
        Ok(())
    }

    async fn store_account(
        config: &CredentialsConfig,
        account: Account,
        credentials: serde_json::Value,
    ) -> Result<Account> {
        let registry = AccountRegistry::new(config.clone());
        registry.load().await?;
        registry.add_account(account.clone()).await?;
        registry.save().await?;
        write_account_credentials(config, &account, &credentials, None, None).await?;
        Ok(account)
    }

    /// `ah credentials list` shows a held login's custody state and a
    /// retired copy's holder (`specs/Remote-LLM-Proxy-Held-Logins.md` § Failure
    /// behaviour of held logins).
    #[test]
    #[serial_test::parallel(env)]
    fn list_labels_show_held_and_retired_accounts() {
        let mut account = Account::new("work".into(), AgentSoftware::Codex);
        assert_eq!(list_status_label(&account, true), "active");
        account.holder = Some(ah_credentials::HolderRecord::new("device-a", ""));
        assert_eq!(list_status_label(&account, true), "active; held");
        account.status = AccountStatus::Expired;
        if let Some(holder) = account.holder.as_mut() {
            holder.last_refresh_error = ah_credentials::held::NEEDS_LOGIN.into();
            holder.last_refresh_error_reason = "invalid_grant".into();
        }
        assert_eq!(
            list_status_label(&account, true),
            "expired; held: needs login (invalid grant)"
        );
        account.status = AccountStatus::Retired;
        assert_eq!(
            list_status_label(&account, true),
            "retired (held by device device-a)"
        );
        assert_eq!(account_status_json_label(&account.status), "retired");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn remove_by_alias_deletes_exact_same_name_agent_account() -> Result<()> {
        let log_path = ah_credentials::test_utils::setup_test_logging(
            "credentials_remove_exact_same_name_agent",
        );
        let temp_dir = tempfile::TempDir::new().expect("temp credentials dir");
        let config = test_credentials_config(&temp_dir);

        let codex = store_account(
            &config,
            Account::new("work".to_string(), AgentSoftware::Codex),
            serde_json::json!({"access_token": "codex-secret"}),
        )
        .await
        .expect("store codex account");

        let mut claude = Account::new("work".to_string(), AgentSoftware::Claude);
        claude.add_alias("claude-work".to_string());
        let claude = store_account(
            &config,
            claude,
            serde_json::json!({"sessionKey": "claude-secret"}),
        )
        .await
        .expect("store claude account");

        remove_account(&config, "claude-work", true)
            .await
            .expect("remove claude account by alias");

        let registry = AccountRegistry::new(config.clone());
        registry.load().await.expect("reload registry");
        assert!(
            registry
                .find_account_by_name_and_agent("work", &AgentSoftware::Codex)
                .await
                .is_some(),
            "removing the Claude alias must not unregister the same-name Codex account; log={} size={} bytes",
            log_path.display(),
            std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
        );
        assert!(
            registry
                .find_account_by_name_and_agent("work", &AgentSoftware::Claude)
                .await
                .is_none(),
            "the targeted Claude account should be removed; log={} size={} bytes",
            log_path.display(),
            std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
        );

        let codex_path = credential_file_path(&config, &codex.name, &codex.agent, false)?;
        let claude_path = credential_file_path(&config, &claude.name, &claude.agent, false)?;
        assert!(
            codex_path.exists(),
            "same-name Codex credential file must remain; log={} size={} bytes",
            log_path.display(),
            std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
        );
        assert!(
            !claude_path.exists(),
            "targeted Claude credential file should be removed; log={} size={} bytes",
            log_path.display(),
            std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
        );

        Ok(())
    }

    /// AL-INVALID-FIX: `ah credentials verify <setup-token account>` on an
    /// account a previous verify had marked `invalid` / `error` (the
    /// operator's report, invented names). The setup token is checked without
    /// a request (it can make no metadata call and an inference call would
    /// spend quota), so verify succeeds, the registry records `success` and
    /// status `active`, and `ah credentials list` no longer shows `[error]`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn verify_of_a_setup_token_succeeds_without_a_request_and_clears_error() -> Result<()> {
        let temp_dir = tempfile::TempDir::new().expect("temp credentials dir");
        let config = test_credentials_config(&temp_dir);
        let mut account = Account::new("invented-setup".to_string(), AgentSoftware::Claude);
        account.credential_kind = Some(ah_credentials::CredentialKind::LongLivedIssuedToken);
        account.status = AccountStatus::Error;
        account
            .telemetry
            .record_failure(ah_credentials::VerifyResult::Invalid, Some("stale".into()));
        let expires_at = (Utc::now() + chrono::Duration::days(352)).to_rfc3339();
        store_account(
            &config,
            account,
            serde_json::json!({
                "CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat01-INVENTED-CLI-VERIFY-0001",
                "token_kind": "setup-token",
                "expires_at": expires_at,
            }),
        )
        .await?;
        // Backoff from the stale failure would otherwise not matter: verify
        // forces.
        verify_account(
            &config,
            "invented-setup",
            None,
            ReauthMethod::Native,
            "default",
            0,
            false,
        )
        .await
        .expect("verify of a setup token succeeds");

        let registry = AccountRegistry::new(config.clone());
        registry.load().await?;
        let stored = registry
            .find_account_by_name_and_agent("invented-setup", &AgentSoftware::Claude)
            .await
            .expect("the account is still registered");
        assert_eq!(stored.status, AccountStatus::Active);
        assert_eq!(
            stored.telemetry.last_verify_result,
            Some(ah_credentials::VerifyResult::Success)
        );
        assert!(
            stored.telemetry.expires_at.is_some(),
            "the stated expiry is recorded"
        );
        // Review: the stale failure's backoff is gone too, so nothing keeps
        // the account out of selection or of the next scheduled verify (the
        // operator's remedy for an account an older build left `error`).
        assert_eq!(stored.telemetry.next_verify_after, None);
        assert_eq!(stored.telemetry.consecutive_failures, 0);
        Ok(())
    }

    /// Review (AL-INVALID-FIX): verify never sends a setup token, so its
    /// success line says "not probed (setup token)" rather than claiming the
    /// provider verified it; a provider-verified account keeps the old line.
    #[test]
    #[serial_test::parallel(env)]
    fn verify_success_line_says_a_setup_token_was_not_probed() {
        let mut account = Account::new("invented-setup".to_string(), AgentSoftware::Claude);
        account.credential_kind = Some(ah_credentials::CredentialKind::LongLivedIssuedToken);
        let mut health = AccountHealthResult {
            name: account.name.clone(),
            agent: account.agent,
            credential_readable: true,
            credential_valid: true,
            api_verified: None,
            new_status: AccountStatus::Active,
            telemetry: account.telemetry.clone(),
            error: None,
            skipped: false,
            skip_reason: None,
            limit_windows: Vec::new(),
        };
        let line = verify_success_line(&account, &health);
        assert!(line.contains("not probed (setup token)"), "{line}");
        assert!(!line.contains("verified successfully"), "{line}");

        health.api_verified = Some(true);
        account.credential_kind = Some(ah_credentials::CredentialKind::StaticKey);
        let line = verify_success_line(&account, &health);
        assert!(line.contains("verified successfully"), "{line}");
        assert!(!line.contains("not probed"), "{line}");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn verify_by_alias_updates_exact_same_name_agent_account() -> Result<()> {
        let log_path = ah_credentials::test_utils::setup_test_logging(
            "credentials_verify_exact_same_name_agent",
        );
        let temp_dir = tempfile::TempDir::new().expect("temp credentials dir");
        let config = test_credentials_config(&temp_dir);

        let codex = store_account(
            &config,
            Account::new("work".to_string(), AgentSoftware::Codex),
            serde_json::json!({"access_token": "codex-secret"}),
        )
        .await
        .expect("store codex account");

        let mut claude = Account::new("work".to_string(), AgentSoftware::Claude);
        claude.status = AccountStatus::Inactive;
        claude.add_alias("claude-work".to_string());
        let claude = store_account(
            &config,
            claude,
            serde_json::json!({"sessionKey": "claude-secret"}),
        )
        .await
        .expect("store claude account");

        verify_account(
            &config,
            "claude-work",
            None,
            ReauthMethod::Native,
            "default",
            0,
            false,
        )
        .await
        .expect("verify claude account by alias");

        let registry = AccountRegistry::new(config.clone());
        registry.load().await.expect("reload registry");
        let accounts = registry.all_accounts().await;
        let codex_count = accounts
            .iter()
            .filter(|account| account.name == "work" && account.agent == AgentSoftware::Codex)
            .count();
        let claude_count = accounts
            .iter()
            .filter(|account| account.name == "work" && account.agent == AgentSoftware::Claude)
            .count();
        assert_eq!(
            codex_count,
            1,
            "verifying the Claude alias must not unregister the same-name Codex account; log={} size={} bytes",
            log_path.display(),
            std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
        );
        assert_eq!(
            claude_count,
            1,
            "the targeted Claude account should remain exactly once; log={} size={} bytes",
            log_path.display(),
            std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
        );
        assert_eq!(
            registry
                .find_account_by_name_and_agent("work", &AgentSoftware::Claude)
                .await
                .expect("claude account should exist")
                .status,
            AccountStatus::Active,
            "the targeted Claude account should be marked active; log={} size={} bytes",
            log_path.display(),
            std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
        );

        let codex_path = credential_file_path(&config, &codex.name, &codex.agent, false)?;
        let claude_path = credential_file_path(&config, &claude.name, &claude.agent, false)?;
        assert!(
            codex_path.exists(),
            "same-name Codex credential file must remain; log={} size={} bytes",
            log_path.display(),
            std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
        );
        assert!(
            claude_path.exists(),
            "targeted Claude credential file should remain; log={} size={} bytes",
            log_path.display(),
            std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
        );

        Ok(())
    }

    /// G2 (Q40): on macOS Claude Code's login lives in the Keychain, which
    /// Agent Harbor never modifies, so custody of it is refused there, naming
    /// why; elsewhere, and for the other agents, custody proceeds.
    #[test]
    #[serial_test::parallel(env)]
    fn claude_custody_is_refused_on_macos_only() {
        let error = refuse_keychain_custody_on(true, AgentSoftware::Claude, "imported")
            .expect_err("refused on macOS");
        let message = error.to_string();
        assert!(
            message.contains("Keychain") && message.contains("nothing was imported"),
            "{message}"
        );
        refuse_keychain_custody_on(false, AgentSoftware::Claude, "imported")
            .expect("Linux takes custody");
        refuse_keychain_custody_on(true, AgentSoftware::Codex, "added")
            .expect("Codex keeps its login in a file on macOS too");
    }
}

#[cfg(test)]
mod unlock_method_show_tests {
    use super::*;
    use ah_vault::{PrfDerivation, UnlockConfig, UnlockMethod, WrappedUnlockEntry};

    /// **TPWI M9 deliverable 6, regression.** `ah credentials unlock-method
    /// show` reports operator privacy.
    ///
    /// `specs/Platform-Login-and-Credential-Sync.md` §Unlock Paths tells a user
    /// with a pre-M9 passkey enrollment that their vault "is reported as **not
    /// operator-private** by `ah credentials unlock-method show`". It was not:
    /// `show` rendered preferred / enrolled / auto-resolution / capabilities and
    /// nothing about defects, so the sentence a user was told to act on was
    /// false as shipped.
    ///
    /// The fixture puts a clean non-passkey entry **first**, because that is the
    /// ordinary enrollment order (`os-keychain` before `passkey`) and because a
    /// report that stopped at the first entry would call this vault
    /// operator-private — which is the exact claim the
    /// `local_native_operator_private` consent copy rests on.
    #[test]
    #[serial_test::parallel(env)]
    fn unlock_method_show_reports_operator_privacy_defects() {
        let config = UnlockConfig {
            entries: vec![
                // Clean, and first.
                WrappedUnlockEntry::new(UnlockMethod::OsKeychain, vec![0xBB; 48])
                    .with_vault_id("vault-1"),
                // A genuine pre-M9 passkey entry: single-factor derivation, no RP ID.
                WrappedUnlockEntry::new(UnlockMethod::Passkey, vec![0xAA; 48]),
            ],
            ..Default::default()
        };
        assert_eq!(
            config.entries[1].prf_derivation,
            PrfDerivation::SingleFactorV1,
            "fixture: the second entry is the legacy one"
        );

        let report = OperatorPrivacyReport::of(&config);
        assert!(
            !report.operator_private,
            "a vault a harvested PRF output alone unwraps must not be reported operator-private"
        );
        assert_eq!(report.defects.len(), 2, "got {:?}", report.defects);
        assert!(
            report.defects.iter().all(|d| d.contains("NOT operator-private")),
            "every rendered defect must say so in the words the user sees, got {:?}",
            report.defects
        );
        assert!(
            report.defects.iter().any(|d| d.contains("AH/vault/passkey-prf/v1")),
            "the single-factor defect must be rendered, got {:?}",
            report.defects
        );
        assert!(
            report.defects.iter().any(|d| d.contains("vault.agent-harbor.com")),
            "the missing-vault-RP-ID defect must be rendered, got {:?}",
            report.defects
        );
        // The remedy must not name a command that refuses. `ah credentials
        // unlock-method rotate passkey` bails with "rotate is only wired for
        // os-keychain in this CLI build", and a user who runs it concludes the
        // report was wrong rather than that the tooling is incomplete.
        assert!(
            report
                .defects
                .iter()
                .all(|d| !d.contains("run `ah credentials unlock-method rotate")),
            "got {:?}",
            report.defects
        );

        // Positive control: a clean vault reports clean, so the above is a
        // report rather than a constant.
        let clean = UnlockConfig {
            entries: vec![
                WrappedUnlockEntry::new(UnlockMethod::OsKeychain, vec![0xBB; 48])
                    .with_vault_id("vault-1"),
            ],
            ..Default::default()
        };
        let report = OperatorPrivacyReport::of(&clean);
        assert!(report.operator_private);
        assert!(report.defects.is_empty());
    }
}

/// This host's vault device when `config`'s store is the remote LLM proxy's
/// credential store and `agent` has a login shape the proxy can hold
/// (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § How a login reaches the proxy host).
pub(crate) fn proxy_store_device_for(
    config: &CredentialsConfig,
    agent: AgentSoftware,
) -> Option<String> {
    if !crate::credentials::custody::holdable_agent(agent) {
        return None;
    }
    ah_credentials::proxy_store::proxy_store_device(config)
}

/// When [`record_google_oauth_client`] writes the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecordGoogleClient {
    /// Always, replacing a recorded one (`add`, `import`: the login was just
    /// acquired with the installed agent, whose client it belongs to).
    Always,
    /// Only when none is recorded (`pull` on the proxy store: a login pushed
    /// from a device keeps the client the device recorded).
    IfMissing,
}

/// Record the Google OAuth client of a stored agy `consumer` login or Gemini
/// CLI "Sign in with Google" login (its secret candidates, read from the
/// installed agy binary or Gemini CLI package) in the login's payload, so the
/// remote proxy can refresh the Google access token without a hard-coded
/// secret (`specs/Remote-LLM-Proxy-Google-Logins.md` § Where the OAuth client
/// comes from, decisions Q32, Q48 and Q51). It is recorded on every store,
/// not only the proxy's: the client then travels with the login when `push`
/// seals it, so a login pushed from another device can be refreshed on the
/// proxy host. A no-op unless the stored login is a servable Google login.
/// Never fails the command: when no installed agent or secret is found it
/// prints a diagnostic and leaves the login stored (the proxy then answers
/// `remote_proxy_google_login_needs_login`, reason `oauth_client_unavailable`,
/// until the client is recorded).
pub(crate) async fn record_google_oauth_client(
    config: &CredentialsConfig,
    account: &ah_credentials::Account,
    passphrase: Option<&str>,
    when: RecordGoogleClient,
) {
    let (name, binary_var) = match account.agent {
        AgentSoftware::AntiGravity => ("agy", "AH_AGY_BINARY"),
        AgentSoftware::Gemini => ("gemini", "AH_GEMINI_BINARY"),
        _ => return,
    };
    let proxy_store = ah_credentials::proxy_store::proxy_store_device(config).is_some();
    let Ok(mut payload) = read_account_credentials(config, account, passphrase).await else {
        return;
    };
    // Only a servable Google login needs the client; an agy `gcp` login or a
    // Gemini API key is not one, and recording a secret on it would be
    // misleading.
    let Some(Ok(login)) = ah_credentials::google_login::GoogleLogin::of(account.agent, &payload)
    else {
        return;
    };
    if when == RecordGoogleClient::IfMissing && login.has_client() {
        return;
    }
    if account.encrypted && proxy_store {
        eprintln!(
            "  Note: the remote LLM proxy cannot open an encrypted account, so this {name} login \
             cannot be served through it"
        );
        return;
    }
    let client = match account.agent {
        AgentSoftware::Gemini => ah_agents::gemini::gemini_google_oauth_client(),
        _ => ah_agents::antigravity::agy_google_oauth_client(),
    };
    let label = vault_bridge::account_label(&account.name, &account.agent);
    match client {
        Some(client) => {
            client.record_into(&mut payload);
            let kdf = if account.encrypted {
                match config.kdf_params() {
                    Ok(kdf) => Some(kdf),
                    Err(error) => {
                        eprintln!("  Note: could not record the {name} OAuth client: {error}");
                        return;
                    }
                }
            } else {
                None
            };
            if let Err(error) =
                write_account_credentials(config, account, &payload, passphrase, kdf).await
            {
                eprintln!("  Note: could not record the {name} OAuth client: {error}");
            } else if proxy_store {
                eprintln!(
                    "  Recorded the {name} Google OAuth client of {label} from the installed \
                     {name}, so the remote LLM proxy can refresh this login."
                );
            } else {
                eprintln!(
                    "  Recorded the {name} Google OAuth client of {label} from the installed \
                     {name}; it travels with the login, so the remote LLM proxy can refresh it \
                     once the login is pushed there."
                );
            }
        }
        None if proxy_store => eprintln!(
            "  Note: could not read the {name} Google OAuth client secret of {label} from an \
             installed {name} (set {binary_var}, or install {name} on this host and run `ah \
             credentials pull`). The remote LLM proxy will report that no OAuth client is \
             recorded for this login until it is."
        ),
        None => eprintln!(
            "  Note: could not read the {name} Google OAuth client secret of {label} from an \
             installed {name} (set {binary_var}). If the login is pushed to the remote LLM \
             proxy host, install {name} there and run `ah credentials pull` to record it."
        ),
    }
}

/// On the proxy's credential store, record the Google OAuth client of every
/// servable Google login that has none (decision Q51): a login pushed from a
/// device before it recorded its client, or from one without the agent
/// installed. Run by `pull`; a no-op on any other store.
pub(crate) async fn record_missing_google_oauth_clients(
    config: &CredentialsConfig,
    passphrase: Option<&str>,
) {
    if ah_credentials::proxy_store::proxy_store_device(config).is_none() {
        return;
    }
    let Ok(registry) = ah_credentials::storage::load_registry(config).await else {
        return;
    };
    for account in registry.accounts.iter().filter(|account| {
        matches!(
            account.agent,
            AgentSoftware::AntiGravity | AgentSoftware::Gemini
        ) && account.status != ah_credentials::AccountStatus::Retired
    }) {
        record_google_oauth_client(config, account, passphrase, RecordGoogleClient::IfMissing)
            .await;
    }
}

/// `add` / `import --encrypted` of a Codex or Grok login on the proxy's
/// store is refused before anything is acquired: the proxy cannot open an
/// encrypted account, so it could not hold the login.
fn refuse_encrypted_on_proxy_store(
    proxy_device: Option<&str>,
    encrypted: bool,
    agent: AgentSoftware,
) -> Result<()> {
    if proxy_device.is_some() && encrypted {
        anyhow::bail!(
            "this host's credential store is served by the remote LLM proxy, which holds {} \
             subscription logins and cannot open an encrypted account; omit --encrypted",
            agent.cli_arg()
        );
    }
    Ok(())
}

/// Refuse custody of a Claude Code claude.ai login on macOS
/// (`specs/Remote-LLM-Proxy-Coverage.md` G2, decision Q40). Claude Code on
/// macOS keeps its login in the login Keychain (`Claude Code-credentials`),
/// with `.credentials.json` only as a fallback, and Agent Harbor retires a
/// copy by moving a file aside: it never modifies the Keychain. Taking
/// custody there would leave Claude Code's own copy live, and the first
/// refresh by either holder would revoke the other's.
fn refuse_keychain_custody(agent: AgentSoftware, action: &str) -> Result<()> {
    refuse_keychain_custody_on(cfg!(target_os = "macos"), agent, action)
}

/// [`refuse_keychain_custody`] for a host that is (`macos`) or is not macOS.
fn refuse_keychain_custody_on(macos: bool, agent: AgentSoftware, action: &str) -> Result<()> {
    if macos && agent == AgentSoftware::Claude {
        anyhow::bail!(
            "a Claude Code subscription login cannot be taken into custody on macOS: Claude Code \
             keeps it in the login Keychain (`Claude Code-credentials`), which Agent Harbor never \
             modifies, so Claude Code's own copy would stay live and the first refresh by either \
             holder would revoke the other's. Take custody on a Linux proxy host, where the login \
             is `~/.claude/.credentials.json`, or serve a setup token \
             (`ah credentials mint claude`) or an API key (nothing was {action} as a held login)"
        );
    }
    Ok(())
}

/// Take custody of `payload` as `account` on the proxy's store (`add`,
/// `import` and `mint`), confirming native copies first, and report it.
pub(crate) async fn finish_with_custody(
    config: &CredentialsConfig,
    account: ah_credentials::Account,
    payload: serde_json::Value,
    device: &str,
    vault_passphrase: Option<String>,
    action: &str,
    json_output: bool,
) -> Result<()> {
    use crate::credentials::custody;
    use anyhow::Context as _;
    refuse_keychain_custody(account.agent, action)?;
    // A held Codex or grok login also serves OpenCode sessions, which name
    // their account by name only: an account of another agent with this
    // name serving the same sessions would shadow it (or be shadowed), so
    // the name is refused before anything changes (the check
    // `import opencode` makes, from this side).
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;
    if let Some(other) = ah_credentials::held::family_name_conflict(
        &registry.all_accounts().await,
        &account.name,
        account.agent,
        true,
    ) {
        anyhow::bail!(
            "Account '{}' already exists for {} agent, and both would serve {} sessions, which \
             name their account by name only; pass another NAME (nothing was {action})",
            account.name,
            other.agent.cli_arg(),
            match other.agent {
                ah_credentials::AgentSoftware::Goose | ah_credentials::AgentSoftware::Opencode => {
                    other.agent.cli_arg()
                }
                _ => "OpenCode and Goose",
            },
        );
    }
    let sha = ah_credentials::custody::refresh_token_sha256(account.agent, &payload)
        .context("a holdable login has a refresh token")?;
    let copies = custody::find_local_copies(account.agent, &sha);
    let command = match action {
        "added" => "ah credentials add",
        "minted" => "ah credentials mint",
        _ => "ah credentials import",
    };
    custody::confirm_native_copies(&copies, command)?;
    let (held, report) = custody::take_custody(
        config,
        account,
        &payload,
        device,
        &copies,
        vault_passphrase,
        if action == "imported" {
            ah_credentials::vault_account::MintedBy::Import
        } else {
            ah_credentials::vault_account::MintedBy::SignIn
        },
    )
    .await?;
    let credential_file =
        credential_file_path(config, &held.name, &held.agent, false).context("credential path")?;
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "action": action,
                "account": held.name,
                "agent": held.agent.cli_arg(),
                "encrypted": false,
                "credential_file": credential_file.display().to_string(),
                "credential_kind": held.credential_kind.map(|kind| kind.as_str()),
                "vault_object": report.tombstone,
                "held": true,
            }))?
        );
    } else {
        print_add_output(&held, &credential_file, action == "imported");
    }
    custody::finish_custody_report(&held, &report)
}
