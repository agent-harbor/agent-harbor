// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Device enrollment into an existing vault (Self-Hosted-Fleet M7, G2;
//! `specs/Self-Hosted-Fleet.md` § 3.6 "Device enrollment into an existing
//! vault", `specs/Platform-Login-and-Credential-Sync.md` § Device Enrollment).
//!
//! Two halves, joined by the server's blind enrollment relay
//! (`/api/v1/vault/enrollments`, which stores two opaque documents and never
//! holds the User Master Key):
//!
//! - **Joining** ([`join_vault`], `ah credentials device enroll`): the new
//!   machine generates its own device keypair, posts an
//!   [`EnrollmentRequest`] (public keys, name, fingerprint, self-signature),
//!   shows the operator its fingerprint, and polls for an [`EnrollmentGrant`].
//!   It never sees or types the vault's passphrase: it protects the vault with
//!   a passphrase of its own.
//! - **Approving** ([`approve_pending`], `ah credentials device approve
//!   <FINGERPRINT>`): an already-enrolled, unlocked device lists the pending
//!   requests ([`pending_requests`]) and wraps the UMK to the one whose
//!   fingerprint the operator typed. The operator is the approval: the
//!   fingerprint is read off the joining machine's screen and typed on the
//!   trusted one, so there is no `--yes`, no auto-approval and no way for the
//!   relay to approve on the operator's behalf.
//!
//! Every document on the relay is checked by the receiving side: the approver
//! re-verifies the request's self-signature and recomputes its fingerprint from
//! the carried public keys; the joiner verifies the grant's inviter signature,
//! may pin the vault fingerprint it expects ([`JoinOptions::expect_vault_fingerprint`]),
//! and writes nothing when any check fails. Nothing here prints a passphrase,
//! a key or a token.

#![allow(clippy::disallowed_methods)] // CLI prints to stdout/stderr.

use std::time::Duration;

use ah_credentials::CredentialsConfig;
use ah_vault::{
    EnrollmentGrant, EnrollmentRequest, Fingerprint, Vault, generate_device, new_enrollment_request,
};
use ah_vault_sync_client::VaultSyncTransport;
use ah_vault_sync_client::wire::EnrollmentEntry;
use anyhow::{Context, Result, anyhow, bail};
use tracing::warn;

use crate::config::ConfigResult;

/// How long a joining device waits for an approval by default (the relay keeps
/// a request for an hour; this leaves time to walk to the other machine).
pub const DEFAULT_JOIN_WAIT: Duration = Duration::from_secs(15 * 60);
/// How often the joining device asks the relay whether it was approved.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// The fewest hex digits of a fingerprint `device approve` accepts: the 16 of
/// the displayed short form (`XXXX:XXXX:XXXX:XXXX`).
pub const MIN_FINGERPRINT_HEX_DIGITS: usize = 16;

/// How [`join_vault`] behaves.
#[derive(Debug, Clone)]
pub struct JoinOptions {
    /// The base URL of the server whose relay carries the request (a saved
    /// request is resumed only against the server it was posted to).
    pub server: String,
    /// The human-readable name of the joining device (ignored when a saved
    /// request is resumed: it keeps the name it was posted with).
    pub device_name: String,
    /// The passphrase this device protects the vault with (its own, not the
    /// first device's).
    pub passphrase: String,
    /// The vault identity fingerprint (short form, as `ah credentials device
    /// list` on a trusted device shows for `vault`) the grant must carry. When
    /// set, a grant for another vault is refused before anything is written.
    pub expect_vault_fingerprint: Option<String>,
    /// How long to wait for the approval.
    pub wait: Duration,
    /// How often to poll for it.
    pub poll_interval: Duration,
}

/// What a completed join reports. Public, non-secret facts only.
#[derive(Debug, Clone)]
pub struct JoinReport {
    /// This device's id in the vault.
    pub device_id: String,
    /// The fingerprint of this device's keys (what the approver typed).
    pub device_fingerprint: Fingerprint,
    /// The fingerprint of the vault identity that granted the enrollment.
    pub vault_fingerprint: Fingerprint,
    /// How many devices the vault has now.
    pub device_count: usize,
}

/// A request waiting for approval, as an approver shows it.
#[derive(Debug, Clone)]
pub struct PendingEnrollment {
    /// The relay entry id (the joining device's id).
    pub request_id: String,
    /// The name the joining device chose.
    pub name: String,
    /// The fingerprint recomputed from the request's public keys.
    pub fingerprint: Fingerprint,
    /// When the request was posted (Unix milliseconds).
    pub created_at_ms: i64,
}

/// The device an approval enrolled.
#[derive(Debug, Clone)]
pub struct ApprovedDevice {
    /// The enrolled device's id.
    pub device_id: String,
    /// Its name.
    pub name: String,
    /// Its fingerprint.
    pub fingerprint: Fingerprint,
}

/// Parse a relay entry's request and check what an approver must check before
/// showing it: it deserializes, its id matches the relay entry, its
/// self-signature verifies, and the fingerprint is the one recomputed from its
/// public keys (the carried `fingerprint` field is never trusted).
fn verified_request(entry: &EnrollmentEntry) -> Result<EnrollmentRequest> {
    let request: EnrollmentRequest = serde_json::from_value(entry.request.clone())
        .context("the enrollment request is malformed")?;
    if request.id != entry.request_id {
        bail!("the enrollment request names another device than its relay entry");
    }
    request
        .verify_self_signature()
        .map_err(|e| anyhow!("the enrollment request's self-signature is invalid: {e}"))?;
    Ok(request)
}

/// The requests an enrolled device may approve: pending on the relay, with a
/// valid self-signature. A malformed or forged entry is skipped with a
/// warning, never offered for approval.
pub async fn pending_requests(transport: &VaultSyncTransport) -> Result<Vec<PendingEnrollment>> {
    let entries = transport
        .list_enrollment_requests()
        .await
        .context("list pending device enrollments")?;
    let mut pending = Vec::new();
    for entry in entries {
        match verified_request(&entry) {
            Ok(request) => pending.push(PendingEnrollment {
                request_id: entry.request_id,
                name: request.name.clone(),
                fingerprint: request.computed_fingerprint(),
                created_at_ms: entry.created_at_ms,
            }),
            Err(error) => warn!(
                request = %entry.request_id,
                error = %format!("{error:#}"),
                "skipping an invalid device enrollment request"
            ),
        }
    }
    Ok(pending)
}

/// Normalize a typed fingerprint to lowercase hex digits: `ab12:CD34-...` and
/// `ab12 cd34 ...` all mean the same prefix.
fn normalize_fingerprint(typed: &str) -> String {
    typed
        .chars()
        .filter(|c| !matches!(c, ':' | '-' | ' ' | '\t'))
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Whether `typed` names `fingerprint`: a case-insensitive prefix of its full
/// digest of at least [`MIN_FINGERPRINT_HEX_DIGITS`] digits.
fn fingerprint_matches(typed: &str, fingerprint: &Fingerprint) -> bool {
    let typed = normalize_fingerprint(typed);
    typed.len() >= MIN_FINGERPRINT_HEX_DIGITS
        && typed.chars().all(|c| c.is_ascii_hexdigit())
        && fingerprint.digest_hex.starts_with(&typed)
}

/// Approve the pending request whose fingerprint the operator typed.
///
/// `vault` must be unlocked (the UMK is wrapped to the new device). Exactly one
/// pending request may match: none is an error, and so are several (a prefix
/// that is too short to be unique). The grant is posted to the relay; the
/// returned device is what was enrolled.
pub async fn approve_pending(
    vault: &mut Vault,
    transport: &VaultSyncTransport,
    typed_fingerprint: &str,
) -> Result<ApprovedDevice> {
    if !vault.is_unlocked() {
        bail!("the vault must be unlocked to approve a device");
    }
    let pending = pending_requests(transport).await?;
    let mut matching = pending
        .iter()
        .filter(|p| fingerprint_matches(typed_fingerprint, &p.fingerprint));
    let chosen = matching.next().ok_or_else(|| {
        anyhow!(
            "no pending device enrollment has that fingerprint (at least \
             {MIN_FINGERPRINT_HEX_DIGITS} hex digits, as the joining device shows it); \
             `ah credentials device pending` lists the requests"
        )
    })?;
    if matching.next().is_some() {
        bail!("that fingerprint matches several pending requests; type more of it");
    }
    let entry = transport
        .get_enrollment(&chosen.request_id)
        .await
        .context("read the enrollment request")?
        .ok_or_else(|| anyhow!("the enrollment request expired; ask the device to enroll again"))?;
    let request = verified_request(&entry)?;
    // The request is re-verified after the second read, and the fingerprint the
    // operator confirmed is checked against the keys actually being wrapped.
    let confirmed = request.computed_fingerprint();
    if !fingerprint_matches(typed_fingerprint, &confirmed) {
        bail!("the request changed on the relay after it was listed; nothing was approved");
    }
    let grant = vault
        .approve_enrollment_grant(&request, &confirmed)
        .map_err(|e| anyhow!("approve the device: {e}"))?;
    let grant_json = serde_json::to_value(&grant).context("encode the enrollment grant")?;
    transport
        .put_enrollment_grant(&request.id, &grant_json)
        .await
        .context("post the enrollment grant")?;
    Ok(ApprovedDevice {
        device_id: request.id,
        name: request.name,
        fingerprint: confirmed,
    })
}

/// How a joining host's request came to be waited on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestOrigin {
    /// This run generated the keypair and posted the request.
    Posted,
    /// This run resumed the request an earlier run posted and saved.
    Resumed,
}

/// Enroll this host as a device of the vault behind `transport`.
///
/// When the host has a saved pending request (an earlier run that was not
/// approved in time, or was interrupted), it is resumed: its keypair is opened
/// with `options.passphrase`, and the relay is asked for it. Otherwise a device
/// keypair is generated, the request is posted, and the request and keypair are
/// saved ([`ah_vault::PendingDeviceEnrollment`]) before anything waits on it.
/// `on_waiting` is called before waiting (the caller shows the fingerprint so
/// the operator can approve). Leaves `vault` initialized, protected by
/// `options.passphrase`, and unlocked.
///
/// A host that holds a copy of a vault (`vault/umk.json`) but is not one of
/// its devices joins **that** vault: the grant must be for the vault the
/// copy belongs to (as if `options.expect_vault_fingerprint` named it), and
/// the join replaces the copied `umk.json` with this device's own wrapping
/// (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § The proxy host's vault
/// device, decision Q49).
///
/// Writes no vault when the host is already a vault device, when no approval
/// arrives within `options.wait`, when the request is gone from the relay, or
/// when the grant fails verification. Running out of time keeps the request
/// on the relay and the saved copy, so a later run finishes once it is
/// approved; a request the relay no longer has (expired, or removed by an
/// approver) and a grant from an unexpected vault remove the saved copy.
pub async fn join_vault(
    vault: &mut Vault,
    transport: &VaultSyncTransport,
    options: &JoinOptions,
    on_waiting: &mut dyn FnMut(&EnrollmentRequest, RequestOrigin),
) -> Result<JoinReport> {
    if vault.is_initialized() && vault.is_device() {
        bail!("this host already has a vault; use `ah credentials unlock` to open it");
    }
    // The vault a copied `umk.json` belongs to: the only one this host may join.
    let held_vault = if vault.is_initialized() {
        Some(
            vault
                .vault_fingerprint()
                .map_err(|e| anyhow!("read the vault this host holds: {e}"))?,
        )
    } else {
        None
    };
    if options.passphrase.is_empty() {
        bail!("a passphrase is required to protect the vault on this device");
    }
    // A pin that is too short to mean anything (or not a fingerprint at all) is an
    // error before a request is posted, never a pin that passes by chance.
    if let Some(pin) = &options.expect_vault_fingerprint {
        check_vault_pin(pin)?;
    }
    let saved_path = vault.pending_enrollment_path();
    let saved = vault.pending_enrollment().map_err(|e| {
        anyhow!(
            "read the pending enrollment at {}: {e}",
            saved_path.display()
        )
    })?;

    let (generated, request, saved_pin, origin) = match saved {
        Some(saved) => {
            if !same_server(&saved.server, &options.server) {
                bail!(
                    "this host is waiting for the approval of an enrollment request it posted to \
                     {}, not {}; run `ah credentials device enroll --server {}` to resume it, or \
                     delete {} to drop it",
                    saved.server,
                    options.server,
                    saved.server,
                    saved_path.display()
                );
            }
            let generated = saved.open(&options.passphrase).map_err(|e| {
                anyhow!(
                    "could not open the pending enrollment saved at {} ({e}); give the \
                     passphrase the earlier `ah credentials device enroll` was given, or delete \
                     that file to start over",
                    saved_path.display()
                )
            })?;
            (
                generated,
                saved.request,
                saved.expect_vault_fingerprint,
                RequestOrigin::Resumed,
            )
        }
        None => {
            let generated = generate_device();
            let request = new_enrollment_request(&generated, &options.device_name);
            let request_json =
                serde_json::to_value(&request).context("encode the enrollment request")?;
            transport
                .post_enrollment_request(&request_json)
                .await
                .context("post the device enrollment request")?;
            // Saved before anything waits on it, so that the approval can
            // happen after this run ends. A request that cannot be saved could
            // only be finished by this run: it is withdrawn instead.
            let saved = ah_vault::PendingDeviceEnrollment::seal(
                &generated,
                &request,
                &options.server,
                options.expect_vault_fingerprint.as_deref(),
                chrono::Utc::now().timestamp_millis(),
                &options.passphrase,
            )
            .and_then(|saved| vault.save_pending_enrollment(&saved));
            if let Err(error) = saved {
                let _ = transport.delete_enrollment(&request.id).await;
                bail!(
                    "could not save the enrollment request at {} ({error}); it was withdrawn \
                     from the server",
                    saved_path.display()
                );
            }
            (generated, request, None, RequestOrigin::Posted)
        }
    };
    let grant = match await_grant(transport, &request, origin, options, on_waiting).await? {
        GrantWait::Granted(grant) => *grant,
        GrantWait::Gone => {
            let _ = vault.clear_pending_enrollment();
            bail!(
                "the enrollment request this host posted (fingerprint {}) is no longer on the \
                 server: it expired (the server keeps a request for one hour) or was removed. \
                 Nothing was joined and the saved request was deleted; run `ah credentials \
                 device enroll` again to post a new one",
                request.computed_fingerprint().short
            );
        }
        GrantWait::TimedOut => {
            bail!(
                "no device approved the enrollment within {} seconds. The request stays on the \
                 server (for one hour after it was posted) and this host keeps it: approve it \
                 with `ah credentials device approve {}` on an enrolled device, then run `ah \
                 credentials device enroll` here again to finish",
                options.wait.as_secs(),
                request.computed_fingerprint().short
            );
        }
    };
    let vault_fingerprint = grant.vault_fingerprint();
    for expected in [
        options.expect_vault_fingerprint.as_ref(),
        saved_pin.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        let expected = normalize_fingerprint(expected);
        if expected.is_empty() || !vault_fingerprint.digest_hex.starts_with(&expected) {
            let _ = transport.delete_enrollment(&request.id).await;
            let _ = vault.clear_pending_enrollment();
            bail!(
                "the enrollment was granted by a vault with fingerprint {}, not the expected \
                 one; nothing was joined. If you did not expect another vault, do not \
                 trust this server's enrollment relay.",
                vault_fingerprint.short,
            );
        }
    }
    if let Some(held) = &held_vault {
        if held.digest_hex != vault_fingerprint.digest_hex {
            let _ = transport.delete_enrollment(&request.id).await;
            let _ = vault.clear_pending_enrollment();
            bail!(
                "the enrollment was granted by the vault with fingerprint {}, but this host holds \
                 the vault {}; nothing was joined. Approve the request on a device of the vault \
                 this host holds.",
                vault_fingerprint.short,
                held.short,
            );
        }
    }
    vault.join_with_grant(generated, &grant, &options.passphrase).map_err(|e| {
        anyhow!(
            "join the vault: {e}; the request is kept: run `ah credentials device enroll` again, \
             or delete {} to start over",
            saved_path.display()
        )
    })?;
    // The grant has served its purpose; the relay copy is ciphertext only, but
    // there is no reason to keep it, nor the saved request.
    let _ = transport.delete_enrollment(&request.id).await;
    if let Err(error) = vault.clear_pending_enrollment() {
        warn!(error = %error, "could not remove the joined enrollment request");
    }

    Ok(JoinReport {
        device_id: request.id.clone(),
        device_fingerprint: request.computed_fingerprint(),
        vault_fingerprint,
        device_count: grant.roster.devices.len(),
    })
}

/// Refuse a `--vault-fingerprint` that cannot name a vault.
fn check_vault_pin(pin: &str) -> Result<()> {
    let digits = normalize_fingerprint(pin);
    if digits.len() < MIN_FINGERPRINT_HEX_DIGITS || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!(
            "--vault-fingerprint needs at least {MIN_FINGERPRINT_HEX_DIGITS} hex digits, as \
             `ah credentials device list` shows the vault fingerprint"
        );
    }
    Ok(())
}

/// Whether two server base URLs name the same server (a trailing `/` aside).
fn same_server(a: &str, b: &str) -> bool {
    a.trim_end_matches('/') == b.trim_end_matches('/')
}

/// What waiting for an approval ended with.
enum GrantWait {
    /// An enrolled device approved the request (boxed: the grant is far
    /// larger than the other outcomes).
    Granted(Box<EnrollmentGrant>),
    /// The relay no longer has the request (expired, or removed).
    Gone,
    /// `options.wait` ran out with the request still pending.
    TimedOut,
}

/// Poll the relay until the request is granted, is gone, or `options.wait`
/// runs out. `on_waiting` is called once, before the first wait, and not at
/// all when the first answer settles it. A relay that cannot be reached is an
/// error (the saved request is kept for the next run).
async fn await_grant(
    transport: &VaultSyncTransport,
    request: &EnrollmentRequest,
    origin: RequestOrigin,
    options: &JoinOptions,
    on_waiting: &mut dyn FnMut(&EnrollmentRequest, RequestOrigin),
) -> Result<GrantWait> {
    let deadline = tokio::time::Instant::now() + options.wait;
    let mut announced = false;
    loop {
        let Some(entry) = transport
            .get_enrollment(&request.id)
            .await
            .context("poll for the enrollment approval")?
        else {
            return Ok(GrantWait::Gone);
        };
        if let Some(grant) = entry.grant {
            return serde_json::from_value(grant)
                .map(|grant| GrantWait::Granted(Box::new(grant)))
                .context("the enrollment grant on the relay is malformed");
        }
        if !announced {
            on_waiting(request, origin);
            announced = true;
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(GrantWait::TimedOut);
        }
        tokio::time::sleep(options.poll_interval).await;
    }
}

// ---------------------------------------------------------------------------
// CLI glue: `ah credentials device enroll | pending | approve`
// ---------------------------------------------------------------------------

/// Parsed `ah credentials device enroll` arguments.
#[derive(Debug, Clone)]
pub struct EnrollArgs {
    /// Server override (catalog entry or URL).
    pub server: Option<String>,
    /// This device's name (default: the hostname).
    pub device_name: Option<String>,
    /// The passphrase protecting the vault here (else env / prompt).
    pub passphrase: Option<String>,
    /// How long to wait for the approval.
    pub wait: Duration,
    /// The vault fingerprint to require.
    pub vault_fingerprint: Option<String>,
    /// Pull the vault's credentials once joined.
    pub pull: bool,
    /// Emit JSON.
    pub json: bool,
}

fn credentials_dir(config: &CredentialsConfig) -> Result<std::path::PathBuf> {
    config
        .storage_dir()
        .map_err(|e| anyhow!("resolve credentials storage dir: {e}"))
}

/// `ah credentials device enroll`: join the vault, unlock it and pull.
pub async fn run_enroll(
    cli_config: &ConfigResult,
    config: &CredentialsConfig,
    args: EnrollArgs,
) -> Result<()> {
    let credentials_dir = credentials_dir(config)?;
    let mut vault = Vault::open(&credentials_dir);
    if vault.is_initialized() && vault.is_device() {
        bail!(
            "this host already has a vault at {}; use `ah credentials unlock` to open it",
            credentials_dir.display()
        );
    }
    // A copied `umk.json` makes this host a holder of the vault key but not a
    // device of the vault (decision Q49): it enrolls into that vault like a
    // new host, approved by an enrolled device, and the copy is replaced.
    let copied_vault = vault.is_initialized();
    if copied_vault {
        let held = vault
            .vault_fingerprint()
            .map_err(|e| anyhow!("read the vault this host holds: {e}"))?;
        eprintln!(
            "This host holds a copy of the vault {} at {} but is not one of its devices. \
             Enrolling makes it a device of that vault (a grant from any other vault is \
             refused); its copied key file is replaced by this device's own, protected by the \
             passphrase given now.",
            held.short,
            credentials_dir.display()
        );
    }
    let (server, transport) = crate::credentials::sync::sync_transport(
        args.server.as_deref(),
        cli_config,
        &credentials_dir,
    )?;
    // The vault passphrase protects THIS device's copy; an `AH_VAULT_PASSPHRASE`
    // or a prompt supplies it exactly as for `ah credentials init`.
    let passphrase =
        crate::credentials::vault_unlock::resolve_vault_passphrase(args.passphrase.clone())?;
    let device_name = args
        .device_name
        .clone()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| gethostname::gethostname().to_string_lossy().trim().to_string());
    let device_name = if device_name.is_empty() {
        "this-device".to_string()
    } else {
        device_name
    };
    let options = JoinOptions {
        server: server.clone(),
        device_name,
        passphrase: passphrase.clone(),
        expect_vault_fingerprint: args.vault_fingerprint.clone(),
        wait: args.wait,
        poll_interval: DEFAULT_POLL_INTERVAL,
    };
    let json = args.json;
    let mut announce = |request: &EnrollmentRequest, origin: RequestOrigin| {
        // stderr: the fingerprint is read by a human on this screen, and must
        // not disturb a `--json` report on stdout.
        let fingerprint = request.computed_fingerprint();
        let resumed = match origin {
            RequestOrigin::Posted => "",
            RequestOrigin::Resumed => "Resuming the enrollment request this host posted earlier.\n",
        };
        eprintln!(
            "{resumed}Waiting for approval from an enrolled device ({server}).\n  \
             This device: {} ({})\n  Fingerprint: {}   ({})\n\
             On an enrolled, unlocked device run:\n  ah credentials device approve {}\n\
             If this command stops waiting first, run it again here after the approval.",
            request.name, request.id, fingerprint.short, fingerprint.phrase, fingerprint.short
        );
    };
    let report = join_vault(&mut vault, &transport, &options, &mut announce).await?;
    // A copied vault pins the vault itself, so there is nothing to compare.
    if args.vault_fingerprint.is_none() && !copied_vault {
        // Without a pin this device accepted whichever vault the server's relay
        // answered with. Say which one, so the operator can compare it with
        // `ah credentials device list` on a device they trust (stderr, so a
        // `--json` report on stdout is undisturbed).
        eprintln!(
            "Joined the vault with fingerprint {}. Compare it with `ah credentials device list` \
             on an enrolled device; if it differs, do not trust this server's enrollment relay: \
             delete the vault directory under {} and enroll again with --vault-fingerprint.",
            report.vault_fingerprint.short,
            credentials_dir.display()
        );
    }

    if args.pull {
        // Pull + materialize through the same path `ah credentials sync --pull`
        // uses, with the passphrase the device just chose.
        crate::credentials::sync::run_sync_command(
            cli_config,
            config,
            crate::credentials::sync::SyncArgs {
                push: false,
                pull: true,
                status: false,
                dry_run: false,
                server: args.server.clone(),
                passphrase: Some(passphrase),
                json,
                include_rotating: false,
                accounts: Vec::new(),
            },
        )
        .await?;
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "enrolled": true,
                "deviceId": report.device_id,
                "deviceFingerprint": report.device_fingerprint.short,
                "vaultFingerprint": report.vault_fingerprint.short,
                "devices": report.device_count,
                "pulled": args.pull,
            }))?
        );
    } else {
        println!(
            "Enrolled this host as device {} of the vault {} ({} devices); the vault is unlocked for \
             this session.",
            report.device_id, report.vault_fingerprint.short, report.device_count
        );
    }
    Ok(())
}

/// `ah credentials device pending`: the requests waiting for approval.
pub async fn run_pending(
    cli_config: &ConfigResult,
    config: &CredentialsConfig,
    server: Option<String>,
    json: bool,
) -> Result<()> {
    let credentials_dir = credentials_dir(config)?;
    let (_server, transport) =
        crate::credentials::sync::sync_transport(server.as_deref(), cli_config, &credentials_dir)?;
    let pending = pending_requests(&transport).await?;
    if json {
        let items: Vec<_> = pending
            .iter()
            .map(|p| {
                serde_json::json!({
                    "requestId": p.request_id,
                    "name": p.name,
                    "fingerprint": p.fingerprint.short,
                    "fingerprintPhrase": p.fingerprint.phrase,
                    "createdAtMs": p.created_at_ms,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "pending": items }))?
        );
    } else if pending.is_empty() {
        println!("No device enrollment is waiting for approval.");
    } else {
        println!("Pending device enrollments:");
        for p in &pending {
            println!(
                "  {}  {}  ({})",
                p.fingerprint.short, p.name, p.fingerprint.phrase
            );
        }
        println!("Approve one with `ah credentials device approve <fingerprint>`.");
    }
    Ok(())
}

/// `ah credentials device approve <FINGERPRINT>`.
pub async fn run_approve(
    cli_config: &ConfigResult,
    config: &CredentialsConfig,
    fingerprint: &str,
    server: Option<String>,
    passphrase: Option<String>,
    json: bool,
) -> Result<()> {
    let credentials_dir = credentials_dir(config)?;
    let mut vault = Vault::open(&credentials_dir);
    if !vault.is_initialized() {
        bail!("no vault on this device; only an enrolled device can approve another");
    }
    crate::credentials::vault_unlock::unlock_vault(&mut vault, passphrase)
        .context("the vault must be unlocked to approve a device")?;
    let (_server, transport) =
        crate::credentials::sync::sync_transport(server.as_deref(), cli_config, &credentials_dir)?;
    let approved = approve_pending(&mut vault, &transport, fingerprint).await?;
    vault.lock();
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "approved": true,
                "deviceId": approved.device_id,
                "name": approved.name,
                "fingerprint": approved.fingerprint.short,
            }))?
        );
    } else {
        println!(
            "Approved device {} ({}); it joins the vault when its `device enroll` finishes.",
            approved.name, approved.fingerprint.short
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn fingerprint_prefixes_match_case_and_separator_insensitively() {
        let request = new_enrollment_request(&generate_device(), "d");
        let fp = request.computed_fingerprint();
        assert!(fingerprint_matches(&fp.short, &fp));
        assert!(fingerprint_matches(&fp.short.to_lowercase(), &fp));
        assert!(fingerprint_matches(&fp.short.replace(':', " "), &fp));
        assert!(fingerprint_matches(&fp.digest_hex, &fp));
    }

    /// A pin too short or not hexadecimal is refused before any request is posted
    /// (the transport points at a closed port: reaching it would be a different error).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_vault_pin_that_is_too_short_is_refused_before_the_network() {
        let dir = tempfile::tempdir().unwrap();
        let mut vault = Vault::open(dir.path().join("credentials"));
        let transport =
            VaultSyncTransport::from_url_api_key("http://127.0.0.1:9", "unused").unwrap();
        for pin in ["", "ab", "ABCD:EF01", "zzzz:zzzz:zzzz:zzzz"] {
            let options = JoinOptions {
                server: "http://127.0.0.1:9".to_string(),
                device_name: "d".to_string(),
                passphrase: "p".to_string(),
                expect_vault_fingerprint: Some(pin.to_string()),
                wait: Duration::from_millis(10),
                poll_interval: Duration::from_millis(10),
            };
            let error = join_vault(&mut vault, &transport, &options, &mut |_, _| {})
                .await
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("--vault-fingerprint needs"),
                "{pin:?}: {error}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_short_or_wrong_fingerprint_matches_nothing() {
        let fp = new_enrollment_request(&generate_device(), "d").computed_fingerprint();
        let other = new_enrollment_request(&generate_device(), "e").computed_fingerprint();
        assert!(
            !fingerprint_matches(&fp.digest_hex[..8], &fp),
            "too short to name a device"
        );
        assert!(!fingerprint_matches(&other.short, &fp));
        assert!(!fingerprint_matches("", &fp));
        assert!(!fingerprint_matches("not-hex-at-all-zzzzzzzzzz", &fp));
    }
}
