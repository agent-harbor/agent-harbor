// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

//! `ah servers proxy ...` — the remote LLM proxy's server-side authority
//! (`specs/Remote-LLM-Proxy.md`; `specs/CLI/server.md` § "ah servers proxy";
//! milestone M3 of `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`).
//!
//! - `register` issues a device proxy token for this device (its
//!   `ah_device_id::DeviceId`) over the user's session with the server, into
//!   the device token store remote-mode launches read
//!   ([`crate::llm_proxy_client::DeviceTokenStore`], decision Q28), revoking
//!   the token it replaces. With `--output`, or for another device, the
//!   token is written to a file or printed once instead.
//! - `status` shows the proxy's CA fingerprint report as the server vouches
//!   for it.
//! - `tokens list` / `tokens revoke` list and revoke tokens.
//! - `devices revoke` / `devices allow` revoke a device's proxy access (and
//!   its tokens) and allow it again.
//! - `service-token mint` mints the proxy's service token for
//!   `llm-api-proxy serve-remote --token-verifier server:<URL>
//!   --server-service-token-file <FILE>`.
//!
//! Each command resolves the server and its credential the way every
//! REST-backed command does ([`crate::server_access`]): the session `ah login`
//! stored for the server, else the catalog entry's API key. Without
//! `--server`, the server is `[llm-proxy] server` when set, else the one
//! `ah login` resolves. A token value appears only in the server's issue
//! response; `--output` writes it to a new file with mode `0600` (the parent
//! directory is not changed) instead of printing it. No token is requested
//! over plain HTTP from a non-loopback server unless
//! `llm-proxy.allow-plain-http` is set (decision Q29).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};

use ah_rest_api_contract::{
    IssueDeviceTokenRequest, IssueServiceTokenRequest, IssuedLlmProxyToken, LlmProxyDeviceState,
    LlmProxyRegistration, LlmProxyTokenList, LlmProxyTokenSummary, RevokeLlmProxyDeviceRequest,
};

use crate::config::ConfigResult;
use crate::rest_cli::{RestTarget, RestTargetArgs};
use crate::server_access::{ServerAccessContext, resolve_server_access};

const API: &str = "/api/v1/llm-proxy";

/// `ah servers proxy`.
#[derive(Debug, Clone, Args)]
pub struct ServersProxyArgs {
    /// The `[servers.<name>]` catalog entry or server URL (default: the
    /// server `ah login` resolves).
    #[arg(long = "server", value_name = "NAME|URL", global = true)]
    pub server: Option<String>,

    #[command(subcommand)]
    pub command: ProxyCommand,
}

#[derive(Debug, Clone, Subcommand)]
pub enum ProxyCommand {
    /// Issue a device proxy token for this device (or `--device-id`).
    Register {
        /// The device to issue for (32 lowercase hex). Defaults to this
        /// host's device id.
        #[arg(long = "device-id", value_name = "ID")]
        device_id: Option<String>,
        /// Operator-facing label for the token.
        #[arg(long = "label")]
        label: Option<String>,
        /// Token lifetime: seconds or an `Ns`/`Nm`/`Nh` suffix (1 hour to
        /// 365 days; the server default is 90 days).
        #[arg(long = "ttl", value_name = "DURATION")]
        ttl: Option<String>,
        /// Write the token to this new file (mode 0600) instead of printing it.
        #[arg(long = "output", value_name = "FILE")]
        output: Option<PathBuf>,
    },
    /// Show the proxy's CA fingerprint report as the server vouches for it.
    Status,
    /// List or revoke tokens.
    Tokens {
        #[command(subcommand)]
        command: TokensCommand,
    },
    /// Revoke or allow a device's proxy access (organization owner/operator).
    Devices {
        #[command(subcommand)]
        command: DevicesCommand,
    },
    /// The proxy's service token (organization owner/operator).
    #[command(name = "service-token")]
    ServiceToken {
        #[command(subcommand)]
        command: ServiceTokenCommand,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum TokensCommand {
    /// List the tokens visible to you (never their values).
    List {
        /// Only `device` or `service` tokens.
        #[arg(long = "kind", value_parser = ["device", "service"])]
        kind: Option<String>,
        /// Only this device's tokens.
        #[arg(long = "device-id", value_name = "ID")]
        device_id: Option<String>,
    },
    /// Revoke a token by id.
    Revoke {
        /// The token id (from `tokens list`).
        token_id: String,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum DevicesCommand {
    /// Revoke a device: its tokens stop working and it cannot be issued new
    /// ones until allowed again.
    Revoke {
        /// The device id (32 lowercase hex).
        device_id: String,
        /// Why (recorded on the server).
        #[arg(long = "reason")]
        reason: Option<String>,
    },
    /// Allow a revoked device to be issued tokens again (its old tokens stay
    /// revoked).
    Allow {
        /// The device id (32 lowercase hex).
        device_id: String,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum ServiceTokenCommand {
    /// Mint a service token for a proxy.
    Mint {
        /// Name of the proxy the token is for.
        #[arg(long = "name")]
        name: String,
        /// Write the token to this new file (mode 0600), the file the proxy's
        /// `--server-service-token-file` reads. Prints it otherwise.
        #[arg(long = "output", value_name = "FILE")]
        output: Option<PathBuf>,
        /// Lifetime: seconds or an `Ns`/`Nm`/`Nh` suffix (at least 1 hour).
        /// No expiry when omitted.
        #[arg(long = "ttl", value_name = "DURATION")]
        ttl: Option<String>,
        /// What the proxy may do beyond introspection and registration.
        /// Repeatable. `account-limits:write`: report the limit windows of the
        /// responses it serves (`POST /api/v1/account-limits/observations:batch`).
        /// `account-limits:read`: read each account's limit history
        /// (`GET /api/v1/account-limits/{account_id}/history` only), for the
        /// proxy's unspent-limits-loss counters.
        /// `llm-usage:write`: post the usage record of every request it serves,
        /// which the server forwards on the session's event stream
        /// (`POST /api/v1/llm-proxy/usage`).
        #[arg(
            long = "scope",
            value_name = "SCOPE",
            value_parser = [
                ah_local_db::ACCOUNT_LIMITS_WRITE_SCOPE,
                ah_local_db::ACCOUNT_LIMITS_READ_SCOPE,
                ah_local_db::LLM_USAGE_WRITE_SCOPE,
            ],
            action = clap::ArgAction::Append
        )]
        scopes: Vec<String>,
    },
}

/// Percent-encode one path segment (a `/` too).
fn segment(value: &str) -> String {
    crate::rest_cli::encode_path_segment_path(value).replace('/', "%2F")
}

/// This host's device id (`ah_device_id`, under the enrollment state
/// directory, as executor self-enrollment derives it).
pub fn this_device_id(config: &ConfigResult) -> Result<String> {
    let paths =
        crate::enroll::paths::EnrollmentPaths::resolve_for_host(&config.resolved_json, None, None)
            .context("resolve the enrollment state directory")?;
    let device_id = ah_device_id::DeviceIdentity::for_host(&paths.state_dir)
        .context("derive this host's device identity")?
        .resolve()
        .context("resolve this host's device id")?;
    Ok(device_id.as_str().to_string())
}

/// The human lines of `ah servers proxy status` for the credential store the
/// proxy serves and the rotating logins it holds
/// (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § Sync of held logins). Names, device ids, a
/// fingerprint and states only, as the server reports them.
pub fn custody_lines(registration: &LlmProxyRegistration) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(device) = &registration.vault_device {
        lines.push(format!("vault_device: {device}"));
    }
    if let Some(fingerprint) = &registration.vault_fingerprint {
        lines.push(format!("vault:        {fingerprint}"));
    }
    for held in &registration.held_accounts {
        lines.push(format!(
            "held:         {}:{} on {} since {} \u{2014} {} (since {})",
            held.agent,
            held.account,
            held.holder_device,
            held.since.to_rfc3339(),
            held.state.as_str(),
            held.state_changed_at.to_rfc3339(),
        ));
    }
    // Decisions Q75 and Q86: whether the custodian's unattended sync runs,
    // and the limit view the proxy reads (`limit_view_stale`,
    // `limit_view_missing`: its load reports are not counted).
    if let Some(custodian) = &registration.custodian {
        let since = |time: Option<&chrono::DateTime<chrono::Utc>>| {
            time.map(|time| format!(" (last {})", time.to_rfc3339())).unwrap_or_default()
        };
        lines.push(format!(
            "sync:         custodian sync {}{}",
            custodian.custodian_sync,
            since(custodian.custodian_sync_succeeded_at.as_ref())
        ));
        let code = match custodian.limit_view.as_str() {
            "stale" => " limit_view_stale",
            "missing" => " limit_view_missing",
            _ => "",
        };
        let note = custodian
            .limit_view_note
            .as_deref()
            .filter(|note| *note != "written")
            .map(|note| format!(" [{note}]"))
            .unwrap_or_default();
        lines.push(format!(
            "limits:       limit view {}{code}{}{note}",
            custodian.limit_view,
            since(custodian.limit_view_written_at.as_ref())
        ));
    }
    lines
}

/// Write `token` to a new owner-only file. An existing file is refused, so a
/// token is never silently replaced.
pub fn write_token_file(path: &Path, token: &str) -> Result<()> {
    if std::fs::symlink_metadata(path).is_ok() {
        bail!(
            "{} already exists; choose another --output or remove it first",
            path.display()
        );
    }
    config_core::writer::write_text_atomically_with(
        path,
        &format!("{token}\n"),
        &config_core::writer::AtomicWriteOptions {
            new_file_mode: Some(0o600),
            private: true,
        },
    )
    .with_context(|| format!("write the token to {}", path.display()))
}

/// Hand an issued token to the user: into `output`, or printed once.
fn deliver_token(issued: &IssuedLlmProxyToken, output: Option<&Path>, json: bool) -> Result<()> {
    let expires = issued
        .expires_at
        .map(|time| time.to_rfc3339())
        .unwrap_or_else(|| "never".to_string());
    match output {
        Some(path) => {
            write_token_file(path, &issued.token)?;
            if json {
                crate::rest_cli::print_json(&serde_json::json!({
                    "token_id": issued.token_id,
                    "kind": issued.kind,
                    "device_id": issued.device_id,
                    "label": issued.label,
                    "expires_at": issued.expires_at,
                    "token_file": path,
                }))?;
            } else {
                println!("token_id:   {}", issued.token_id);
                if let Some(device_id) = &issued.device_id {
                    println!("device_id:  {device_id}");
                }
                println!("expires_at: {expires}");
                println!("token written to {} (mode 0600)", path.display());
            }
        }
        None => {
            if json {
                crate::rest_cli::print_json(issued)?;
            } else {
                println!("token:      {}", issued.token);
                println!("token_id:   {}", issued.token_id);
                if let Some(device_id) = &issued.device_id {
                    println!("device_id:  {device_id}");
                }
                println!("expires_at: {expires}");
                eprintln!("The token is shown once; the server keeps only its SHA-256.");
            }
        }
    }
    Ok(())
}

/// Report a registration into the device token store: ids, expiry and the
/// store's path, never the token value.
fn report_registration(
    registration: &crate::llm_proxy_client::Registration,
    json: bool,
) -> Result<()> {
    use crate::llm_proxy_client::ReplacedToken;
    let expires = registration
        .token
        .expires_at
        .map(|time| time.to_rfc3339())
        .unwrap_or_else(|| "never".to_string());
    if json {
        let replaced = registration.replaced.as_ref().map(|replaced| match replaced {
            ReplacedToken::Revoked { token_id } => {
                serde_json::json!({ "token_id": token_id, "revoked": true })
            }
            ReplacedToken::NotRevoked { token_id, detail } => {
                serde_json::json!({ "token_id": token_id, "revoked": false, "detail": detail })
            }
        });
        return crate::rest_cli::print_json(&serde_json::json!({
            "token_id": registration.token.token_id,
            "kind": "device",
            "device_id": registration.device_id,
            "expires_at": registration.token.expires_at,
            "token_file": registration.path,
            "replaced": replaced,
        }));
    }
    println!("token_id:   {}", registration.token.token_id);
    println!("device_id:  {}", registration.device_id);
    println!("expires_at: {expires}");
    println!(
        "stored in {} (mode 0600); remote LLM proxy launches on this device use it",
        registration.path.display()
    );
    match &registration.replaced {
        Some(ReplacedToken::Revoked { token_id }) => {
            println!("replaced and revoked token {token_id}");
        }
        Some(ReplacedToken::NotRevoked { token_id, detail }) => {
            eprintln!(
                "warning: the replaced token {token_id} could not be revoked ({detail}); revoke \
                 it with `ah servers proxy tokens revoke {token_id}`"
            );
        }
        None => {}
    }
    Ok(())
}

fn print_tokens(tokens: &[LlmProxyTokenSummary]) {
    println!(
        "{:<38} {:<8} {:<34} {:<7} {:<26} LABEL",
        "TOKEN_ID", "KIND", "DEVICE", "ACTIVE", "EXPIRES"
    );
    for token in tokens {
        println!(
            "{:<38} {:<8} {:<34} {:<7} {:<26} {}",
            token.token_id,
            match token.kind {
                ah_rest_api_contract::LlmProxyTokenKind::Device => "device",
                ah_rest_api_contract::LlmProxyTokenKind::Service => "service",
            },
            token.device_id.as_deref().unwrap_or("-"),
            if token.active { "yes" } else { "no" },
            token.expires_at.map(|time| time.to_rfc3339()).unwrap_or_else(|| "never".into()),
            token.label.as_deref().unwrap_or(""),
        );
    }
}

/// Resolve `--server` (or, without it, the server `ah login` resolves) to a
/// REST target presenting the shared resolution's credential (an explicit
/// credential in the REST environment variables wins, as for every
/// REST-backed command). A server with no credential at all is refused here
/// rather than by a `401` from every route.
pub(crate) fn resolve_target(
    server: Option<&str>,
    config: &ConfigResult,
) -> Result<(String, RestTarget)> {
    // Without --server: the server that vouches for the proxy in
    // `[llm-proxy] server` (the one launches use, so `register` fills the
    // store they read), else the server `ah login` resolves.
    let server = match server
        .map(str::to_string)
        .or_else(|| config.config.llm_proxy().and_then(|section| section.server.clone()))
    {
        Some(server) => server,
        None => crate::login::resolve_server(None, config)?,
    };
    let ctx = ServerAccessContext::from_config_result(config);
    let access = resolve_server_access(&server, &ctx)?;
    let explicit = crate::rest_cli::resolve_auth(&RestTargetArgs::default());
    if matches!(access.method, ah_rest_client::AuthMethod::None)
        && matches!(explicit.method, ah_rest_client::AuthMethod::None)
    {
        bail!(
            "no credential for {}; run `ah login --server {server}` or register it with \
             `ah servers add <name> <url> --api-key-file <file>`",
            access.url
        );
    }
    let base_url = access.url.clone();
    let target = RestTargetArgs::default().client_for_server_in(&server, &ctx)?;
    Ok((base_url, target))
}

impl ServersProxyArgs {
    pub async fn run(self, config: &ConfigResult, json: bool) -> Result<()> {
        let (base_url, target) = resolve_target(self.server.as_deref(), config)?;
        match self.command {
            ProxyCommand::Register {
                device_id,
                label,
                ttl,
                output,
            } => {
                let (device_id, for_this_device) = match device_id {
                    // Registering another device from here needs no identity
                    // of this host's; an explicit id that is this host's own
                    // is this device.
                    Some(device_id) => {
                        let this_device = this_device_id(config).ok();
                        let same = this_device.as_deref() == Some(device_id.as_str());
                        (device_id, same)
                    }
                    None => (this_device_id(config)?, true),
                };
                let expires_in_seconds = ttl
                    .as_deref()
                    .map(crate::executor::mint_token::parse_ttl_seconds)
                    .transpose()?;
                let allow_plain_http = crate::llm_proxy_client::allow_plain_http(config);
                if output.is_none() && for_this_device {
                    // Decision Q28: this device's token goes into the store
                    // its launches read, replacing (and revoking) the one
                    // stored there.
                    let store = crate::llm_proxy_client::DeviceTokenStore::new(
                        base_url.clone(),
                        target,
                        device_id,
                        &crate::llm_proxy_client::default_state_dir()?,
                    )
                    .with_plain_http_allowed(allow_plain_http);
                    let registration =
                        store
                            .register(label.as_deref(), expires_in_seconds)
                            .await
                            .with_context(|| format!("register this device on {base_url}"))?;
                    return report_registration(&registration, json);
                }
                crate::llm_proxy_client::require_token_channel(
                    target.base_url(),
                    allow_plain_http,
                )?;
                let issued: IssuedLlmProxyToken = target
                    .post_json(
                        &format!("{API}/device-tokens"),
                        &IssueDeviceTokenRequest {
                            device_id,
                            label,
                            expires_in_seconds,
                        },
                    )
                    .await
                    .with_context(|| format!("issue a device proxy token on {base_url}"))?;
                deliver_token(&issued, output.as_deref(), json)
            }
            ProxyCommand::Status => {
                let registration: Option<LlmProxyRegistration> = target
                    .get_json_optional(&format!("{API}/registration"))
                    .await
                    .context("read the proxy registration")?;
                let Some(registration) = registration else {
                    bail!("no remote LLM proxy has registered with {base_url}");
                };
                if json {
                    crate::rest_cli::print_json(&registration)?;
                } else {
                    println!("url:          {}", registration.url);
                    println!("ca_sha256:    {}", registration.sha256);
                    println!("not_after:    {}", registration.not_after.to_rfc3339());
                    println!("rotated_at:   {}", registration.rotated_at.to_rfc3339());
                    println!(
                        "permitted:    {}",
                        registration.name_constraints.permitted_dns.join(", ")
                    );
                    println!("updated_at:   {}", registration.updated_at.to_rfc3339());
                    for line in custody_lines(&registration) {
                        println!("{line}");
                    }
                }
                Ok(())
            }
            ProxyCommand::Tokens {
                command: TokensCommand::List { kind, device_id },
            } => {
                let mut query = Vec::new();
                if let Some(kind) = kind {
                    query.push(format!("kind={kind}"));
                }
                if let Some(device_id) = device_id {
                    query.push(format!("device_id={}", segment(&device_id)));
                }
                let path = if query.is_empty() {
                    format!("{API}/tokens")
                } else {
                    format!("{API}/tokens?{}", query.join("&"))
                };
                let list: LlmProxyTokenList =
                    target.get_json(&path).await.context("list proxy tokens")?;
                if json {
                    crate::rest_cli::print_json(&list)?;
                } else {
                    print_tokens(&list.tokens);
                }
                Ok(())
            }
            ProxyCommand::Tokens {
                command: TokensCommand::Revoke { token_id },
            } => {
                let revoked: LlmProxyTokenSummary = target
                    .delete_json(&format!("{API}/tokens/{}", segment(&token_id)))
                    .await
                    .with_context(|| format!("revoke proxy token {token_id}"))?;
                if json {
                    crate::rest_cli::print_json(&revoked)?;
                } else {
                    println!("revoked token {}", revoked.token_id);
                }
                Ok(())
            }
            ProxyCommand::Devices {
                command: DevicesCommand::Revoke { device_id, reason },
            } => {
                let state: LlmProxyDeviceState = target
                    .post_json(
                        &format!("{API}/devices/{}/revoke", segment(&device_id)),
                        &RevokeLlmProxyDeviceRequest { reason },
                    )
                    .await
                    .with_context(|| format!("revoke device {device_id}"))?;
                if json {
                    crate::rest_cli::print_json(&state)?;
                } else {
                    println!(
                        "revoked device {} ({} token(s) revoked); it cannot be issued tokens \
                         until `ah servers proxy devices allow {}`",
                        state.device_id, state.tokens_revoked, state.device_id
                    );
                }
                Ok(())
            }
            ProxyCommand::Devices {
                command: DevicesCommand::Allow { device_id },
            } => {
                let state: LlmProxyDeviceState = target
                    .post_json(
                        &format!("{API}/devices/{}/allow", segment(&device_id)),
                        &serde_json::json!({}),
                    )
                    .await
                    .with_context(|| format!("allow device {device_id}"))?;
                if json {
                    crate::rest_cli::print_json(&state)?;
                } else {
                    println!(
                        "device {} may be issued proxy tokens again",
                        state.device_id
                    );
                }
                Ok(())
            }
            ProxyCommand::ServiceToken {
                command:
                    ServiceTokenCommand::Mint {
                        name,
                        output,
                        ttl,
                        scopes,
                    },
            } => {
                let expires_in_seconds = ttl
                    .as_deref()
                    .map(crate::executor::mint_token::parse_ttl_seconds)
                    .transpose()?;
                crate::llm_proxy_client::require_token_channel(
                    target.base_url(),
                    crate::llm_proxy_client::allow_plain_http(config),
                )?;
                let issued: IssuedLlmProxyToken = target
                    .post_json(
                        &format!("{API}/service-tokens"),
                        &IssueServiceTokenRequest {
                            name,
                            expires_in_seconds,
                            // `account-limits:write` lets the remote proxy
                            // report limit windows (Account Limits AL17);
                            // `account-limits:read` lets it read their
                            // history (Loss Metrics LSM2b).
                            scopes,
                        },
                    )
                    .await
                    .with_context(|| format!("mint a proxy service token on {base_url}"))?;
                deliver_token(&issued, output.as_deref(), json)
            }
        }
    }
}

// Every test here is Unix-only.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn token_file_is_owner_only_and_never_replaced() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("token");
        write_token_file(&path, "ahps_value").expect("write");
        assert_eq!(
            std::fs::metadata(&path).expect("stat").permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            "ahps_value\n"
        );
        assert!(
            write_token_file(&path, "ahps_other").is_err(),
            "never replaced"
        );
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            "ahps_value\n"
        );
    }

    /// LSM2b: `service-token mint --scope account-limits:read` parses and
    /// carries the scope; a scope the server does not know is refused by the
    /// parser, before any request.
    #[test]
    fn the_mint_offers_the_read_scope() {
        use clap::Parser as _;
        #[derive(clap::Parser)]
        struct Mint {
            #[command(subcommand)]
            command: ServiceTokenCommand,
        }
        let parsed = Mint::try_parse_from([
            "service-token",
            "mint",
            "--name",
            "p",
            "--scope",
            "account-limits:write",
            "--scope",
            ah_local_db::ACCOUNT_LIMITS_READ_SCOPE,
        ])
        .expect("the read scope parses");
        let ServiceTokenCommand::Mint { scopes, .. } = parsed.command;
        assert_eq!(scopes, ["account-limits:write", "account-limits:read"]);
        // Vacuity guard: the parser is the one checking the values.
        assert!(
            Mint::try_parse_from([
                "service-token",
                "mint",
                "--name",
                "p",
                "--scope",
                "account-limits:admin",
            ])
            .is_err(),
            "an unknown scope parsed"
        );
    }
}
