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
    EnrollmentGrant, EnrollmentRequest, Fingerprint, InvitedDeviceKeys, Vault, generate_device,
    identity_signed_all, new_enrollment_request,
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
    /// Whether a host that has a `this-device.json` its passphrase does not
    /// open as its own vault ([`Vault::opens_as_this_device`]) may join like a
    /// host holding a copy: its vault is moved aside once the grant is
    /// verified. False for `ah credentials device enroll`, which refuses any
    /// host that is a device; true for the per-user daemon's declared join
    /// (`specs/Self-Hosted-Fleet.md` §3.2.2), which is configured once and
    /// must converge on a host whose vault was deployed rather than enrolled.
    pub replace_unopenable_device_vault: bool,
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
    /// Where the vault this host held before joining was moved aside
    /// (`vault/displaced/<stamp>/`), when it held one.
    pub moved_aside: Option<std::path::PathBuf>,
    /// Whether the grant was checked against a vault pin (a declared or
    /// saved fingerprint, the vault this host held, or the roster of a held
    /// vault whose key was gone). When false, the host accepted whichever
    /// vault the relay answered with, and the operator must compare
    /// [`Self::vault_fingerprint`] with a trusted device's.
    pub pinned: bool,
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

/// What this host holds before it joins, as [`begin_join`] classifies it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostVault {
    /// No vault: nothing at `vault/umk.json`.
    Empty,
    /// This device's own vault under the given passphrase
    /// ([`Vault::opens_as_this_device`]): there is nothing to join.
    OwnDevice,
    /// A vault of which this host is not a device: a copied `umk.json`
    /// (possibly a symlink), or, when [`JoinOptions::replace_unopenable_device_vault`]
    /// allows it, a whole vault the passphrase does not open as this
    /// device's. The fingerprint is that vault's: the only one this host may
    /// join, and the one moved aside once its grant arrives.
    Held(Fingerprint),
    /// A vault whose key is gone: `vault/umk.json` is a dangling symlink
    /// ([`Vault::umk_is_dangling_symlink`]), typically a secrets manager's
    /// link whose deployment stopped deploying the file, while the rest of
    /// the vault (`this-device.json`, `devices.json`, `objects/`) stays. No
    /// vault opens from it, so the host may join (with either option), and
    /// its membership files, the link included, are moved aside once the
    /// grant verifies. Its fingerprint cannot be read; `signed_devices` is
    /// what pins the join instead: the invited devices of its roster
    /// ([`Vault::held_vault_signed_devices`]), every one of which the grant's
    /// vault identity must have signed. Empty when the roster records none:
    /// the join is then not pinned to a vault.
    HeldKeyMissing {
        /// The invited devices of the held roster.
        signed_devices: Vec<InvitedDeviceKeys>,
    },
}

/// Classify the vault on this host for a join with `options`.
///
/// A `umk.json` that is a dangling symlink (the entry is a link and its
/// target does not exist) is a held vault whose key is gone
/// ([`HostVault::HeldKeyMissing`]), pinned by its roster when that records an
/// invited device. Any other `umk.json` entry that exists but cannot be read
/// (an unreadable or malformed file, a link whose target cannot be read, a
/// link loop) is an error that changes nothing, never "no vault": joining
/// another vault over it, or moving it aside, could not be pinned to the
/// vault it holds. So is a roster beside a dangling key that cannot be read.
pub fn classify_host_vault(vault: &Vault, options: &JoinOptions) -> Result<HostVault> {
    let umk = vault.paths().umk_file();
    if std::fs::symlink_metadata(&umk).is_err() {
        return Ok(HostVault::Empty);
    }
    let held = if vault.umk_is_dangling_symlink() {
        None
    } else {
        Some(vault.vault_fingerprint().map_err(|e| {
            anyhow!(
                "the vault key file {} on this host cannot be read ({e}); nothing was changed",
                umk.display()
            )
        })?)
    };
    // A join moves the held vault's files aside and writes this device's in
    // their place; through a symlinked `vault/` both would land in the link's
    // target (a shared mount). Refused before anything is posted.
    if vault.vault_dir_is_symlink() {
        bail!(
            "the vault directory {} on this host is a symlink; joining would move and write \
             files in its target. Deploy `umk.json` alone, or replace the link with a \
             directory; nothing was changed",
            vault.paths().vault_dir().display()
        );
    }
    let Some(held) = held else {
        // Nothing opens without the key, so there is no device vault here to
        // protect from a mistyped passphrase: both the daemon and `device
        // enroll` may join, moving the link and the files beside it aside.
        let signed_devices = vault.held_vault_signed_devices().map_err(|e| {
            anyhow!(
                "the vault key file {} on this host is a dangling symlink, and the device roster \
                 {} beside it, which would pin the join to that vault, cannot be read ({e}); \
                 nothing was changed. Repair or remove the roster to join without that pin",
                umk.display(),
                vault.paths().devices_file().display()
            )
        })?;
        return Ok(HostVault::HeldKeyMissing { signed_devices });
    };
    if !vault.is_device() {
        return Ok(HostVault::Held(held));
    }
    if !options.replace_unopenable_device_vault {
        bail!("this host already has a vault; use `ah credentials unlock` to open it");
    }
    let own = vault.opens_as_this_device(&options.passphrase).map_err(|e| {
        anyhow!(
            "the vault on this host ({}) cannot be read ({e}); nothing was changed",
            vault.paths().vault_dir().display()
        )
    })?;
    Ok(if own {
        HostVault::OwnDevice
    } else {
        HostVault::Held(held)
    })
}

/// A request this host has posted (or resumed) and keeps the keypair of,
/// ready to be checked on the relay ([`poll_grant`]) and finished with its
/// grant ([`finish_join`]).
pub struct PreparedJoin {
    generated: ah_vault::GeneratedDevice,
    /// The request as posted.
    pub request: EnrollmentRequest,
    /// The vault pin saved with the request.
    saved_pin: Option<String>,
    /// Whether this run posted it or resumed an earlier one.
    pub origin: RequestOrigin,
    /// When the request was posted (Unix milliseconds).
    pub posted_at_ms: i64,
    /// The vault this host holds and may join only, if any.
    pub held: Option<Fingerprint>,
    /// The invited devices the grant's vault identity must have signed (a
    /// held vault whose key was gone; saved with the request).
    saved_signed_devices: Vec<InvitedDeviceKeys>,
    /// Whether the vault this host holds has lost its key (`umk.json` is a
    /// dangling symlink, [`HostVault::HeldKeyMissing`]).
    pub held_key_missing: bool,
}

impl PreparedJoin {
    /// Whether a grant for this request is checked against any vault pin:
    /// the one `options` declares, the one saved with the request, the vault
    /// this host holds, or the roster of a held vault whose key is gone.
    pub fn is_pinned(&self, options: &JoinOptions) -> bool {
        options.expect_vault_fingerprint.is_some()
            || self.saved_pin.is_some()
            || self.held.is_some()
            || !self.saved_signed_devices.is_empty()
    }

    /// How many invited devices of a keyless held vault's roster pin the
    /// request (0 when it is not pinned that way).
    pub fn pinned_signed_devices(&self) -> usize {
        self.saved_signed_devices.len()
    }
}

impl std::fmt::Debug for PreparedJoin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The keypair is never printed.
        f.debug_struct("PreparedJoin")
            .field("request", &self.request.id)
            .field("origin", &self.origin)
            .field("held", &self.held)
            .field("held_key_missing", &self.held_key_missing)
            .field("pinned_signed_devices", &self.saved_signed_devices.len())
            .finish_non_exhaustive()
    }
}

/// Post this host's enrollment request, or resume the one it saved
/// (`vault/pending-enrollment.json`), and return it ready to be checked. No
/// waiting and no output: the first half of [`join_vault`], and the whole of
/// what one pass of the per-user daemon's declared join does before it asks
/// the relay once (`specs/Self-Hosted-Fleet.md` §3.2.2).
///
/// Refuses a host whose vault is its own ([`HostVault::OwnDevice`]), a pin
/// that is not a fingerprint, and a pin that names another vault than the one
/// the host holds. On a host that holds a vault the request is saved pinned
/// to it, so that the pin survives the vault being moved aside; an earlier
/// saved request without that pin is given it. A held vault whose key is
/// gone ([`HostVault::HeldKeyMissing`]) pins it the same way by the invited
/// devices of its roster. Nothing of the host's vault is changed here.
pub async fn begin_join(
    vault: &mut Vault,
    transport: &VaultSyncTransport,
    options: &JoinOptions,
) -> Result<PreparedJoin> {
    if options.passphrase.is_empty() {
        bail!("a passphrase is required to protect the vault on this device");
    }
    // A pin that is too short to mean anything (or not a fingerprint at all) is an
    // error before a request is posted, never a pin that passes by chance.
    if let Some(pin) = &options.expect_vault_fingerprint {
        check_vault_pin(pin)?;
    }
    let (held, key_missing) = match classify_host_vault(vault, options)? {
        HostVault::Empty => (None, None),
        HostVault::OwnDevice => {
            bail!("this host is already a device of its vault; there is nothing to join")
        }
        HostVault::Held(fingerprint) => (Some(fingerprint), None),
        HostVault::HeldKeyMissing { signed_devices } => (None, Some(signed_devices)),
    };
    let held_key_missing = key_missing.is_some();
    // The roster pin of a held vault whose key is gone (empty: none).
    let held_signed_devices = key_missing.unwrap_or_default();
    if let (Some(pin), Some(held)) = (&options.expect_vault_fingerprint, &held) {
        if !pin_matches(pin, held) {
            bail!(
                "this host holds the vault {}, not the one the vault fingerprint pin names; \
                 nothing was posted",
                held.short
            );
        }
    }
    // The pin a held vault implies: its full digest, the strongest pin.
    let held_pin = held.as_ref().map(|held| held.digest_hex.clone());
    // A held vault with a `this-device.json` is one `classify_host_vault`
    // found is not this device's own (only the daemon's declared join allows
    // that): the request is saved beside it, which the plain save refuses.
    let beside_foreign_device = (held.is_some() || held_key_missing) && vault.is_device();
    let save = |vault: &Vault, pending: &ah_vault::PendingDeviceEnrollment| {
        if beside_foreign_device {
            vault.save_pending_enrollment_beside_foreign_vault(pending)
        } else {
            vault.save_pending_enrollment(pending)
        }
    };
    let saved_path = vault.pending_enrollment_path();
    let saved = vault.pending_enrollment().map_err(|e| {
        anyhow!(
            "read the pending enrollment at {}: {e}",
            saved_path.display()
        )
    })?;

    match saved {
        Some(mut saved) => {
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
            let mut repinned = false;
            if saved.expect_vault_fingerprint.is_none() && held_pin.is_some() {
                saved.expect_vault_fingerprint = held_pin;
                repinned = true;
            }
            if saved.expect_vault_signed_devices.is_empty() && !held_signed_devices.is_empty() {
                saved.expect_vault_signed_devices = held_signed_devices;
                repinned = true;
            }
            if repinned {
                save(&*vault, &saved).map_err(|e| {
                    anyhow!(
                        "could not pin the pending enrollment at {} to the vault this host \
                         holds ({e})",
                        saved_path.display()
                    )
                })?;
            }
            Ok(PreparedJoin {
                generated,
                request: saved.request,
                saved_pin: saved.expect_vault_fingerprint,
                origin: RequestOrigin::Resumed,
                posted_at_ms: saved.posted_at_ms,
                held,
                saved_signed_devices: saved.expect_vault_signed_devices,
                held_key_missing,
            })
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
            let saved_pin = options.expect_vault_fingerprint.clone().or(held_pin);
            let posted_at_ms = chrono::Utc::now().timestamp_millis();
            let saved = ah_vault::PendingDeviceEnrollment::seal(
                &generated,
                &request,
                &options.server,
                saved_pin.as_deref(),
                posted_at_ms,
                &options.passphrase,
            )
            .and_then(|mut saved| {
                saved.expect_vault_signed_devices = held_signed_devices.clone();
                save(&*vault, &saved)
            });
            if let Err(error) = saved {
                let _ = transport.delete_enrollment(&request.id).await;
                bail!(
                    "could not save the enrollment request at {} ({error}); it was withdrawn \
                     from the server",
                    saved_path.display()
                );
            }
            Ok(PreparedJoin {
                generated,
                request,
                saved_pin,
                origin: RequestOrigin::Posted,
                posted_at_ms,
                held,
                saved_signed_devices: held_signed_devices,
                held_key_missing,
            })
        }
    }
}

/// What the relay answered for a request, asked once.
pub enum GrantPoll {
    /// An enrolled device approved it (boxed: the grant is far larger than
    /// the other outcomes).
    Granted(Box<EnrollmentGrant>),
    /// It is still waiting for an approval.
    Pending,
    /// The relay no longer has it (expired after an hour, or removed).
    Gone,
}

/// Ask the relay once about `request`. A relay that cannot be reached is an
/// error (the saved request is kept for the next attempt).
pub async fn poll_grant(
    transport: &VaultSyncTransport,
    request: &EnrollmentRequest,
) -> Result<GrantPoll> {
    let Some(entry) = transport
        .get_enrollment(&request.id)
        .await
        .context("poll for the enrollment approval")?
    else {
        return Ok(GrantPoll::Gone);
    };
    match entry.grant {
        Some(grant) => serde_json::from_value(grant)
            .map(|grant| GrantPoll::Granted(Box::new(grant)))
            .context("the enrollment grant on the relay is malformed"),
        None => Ok(GrantPoll::Pending),
    }
}

/// Forget a request the relay no longer has: delete the saved copy, and say
/// so in the terms both callers use.
pub fn drop_gone_request(vault: &Vault, request: &EnrollmentRequest) -> anyhow::Error {
    let _ = vault.clear_pending_enrollment();
    anyhow!(
        "the enrollment request this host posted (fingerprint {}) is no longer on the \
         server: it expired (the server keeps a request for one hour) or was removed. \
         Nothing was joined and the saved request was deleted; run `ah credentials \
         device enroll` again to post a new one",
        request.computed_fingerprint().short
    )
}

/// Join the vault with `grant`, the second half of [`join_vault`]: check the
/// grant against every pin (the one given now, the one saved with the
/// request, the vault this host holds, and the roster of a held vault whose
/// key was gone), then join, moving the vault this
/// host held aside ([`Vault::join_with_grant_moving_aside`]) and leaving the
/// joined vault unlocked under `options.passphrase`. A grant from another
/// vault removes the request from the relay and from the host and writes
/// nothing.
pub async fn finish_join(
    vault: &mut Vault,
    transport: &VaultSyncTransport,
    prepared: PreparedJoin,
    grant: EnrollmentGrant,
    options: &JoinOptions,
) -> Result<JoinReport> {
    let pinned = prepared.is_pinned(options);
    let PreparedJoin {
        generated,
        request,
        saved_pin,
        held,
        saved_signed_devices,
        ..
    } = prepared;
    let saved_path = vault.pending_enrollment_path();
    // Another join may have completed while the request waited (an
    // interactive `ah credentials device enroll` beside the daemon's pass, or
    // the reverse): a vault that is now this device's own is never moved
    // aside, and `ah credentials device enroll` still refuses any device.
    if classify_host_vault(vault, options)? == HostVault::OwnDevice {
        bail!(
            "this host became a device of its vault while the request waited; nothing was \
             changed"
        );
    }
    let vault_fingerprint = grant.vault_fingerprint();
    // The vault this host holds first, so a refusal names it; then every pin
    // (the one given now, and the one saved with the request).
    if let Some(held) = &held {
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
    for expected in [
        options.expect_vault_fingerprint.as_ref(),
        saved_pin.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        if !pin_matches(expected, &vault_fingerprint) {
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
    // A held vault whose key was gone: its fingerprint could not be read, so
    // the grant's identity must have signed the devices its roster listed.
    if !saved_signed_devices.is_empty()
        && !identity_signed_all(&grant.upload.identity_ed25519_public, &saved_signed_devices)
    {
        let _ = transport.delete_enrollment(&request.id).await;
        let _ = vault.clear_pending_enrollment();
        bail!(
            "the enrollment was granted by the vault with fingerprint {}, which did not sign the \
             devices of the vault this host held (its key file was a dangling symlink, so its \
             device roster pins the join); nothing was joined. Approve the request on a device \
             of the vault this host held.",
            vault_fingerprint.short,
        );
    }
    let moved_aside = vault
        .join_with_grant_moving_aside(generated, &grant, &options.passphrase)
        .map_err(|e| {
            anyhow!(
                "join the vault: {e}; the request is kept: run `ah credentials device enroll` \
                 again, or delete {} to start over",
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
        moved_aside,
        pinned,
    })
}

/// Enroll this host as a device of the vault behind `transport`, waiting up
/// to `options.wait` for the approval.
///
/// When the host has a saved pending request (an earlier run that was not
/// approved in time, or was interrupted), it is resumed: its keypair is opened
/// with `options.passphrase`, and the relay is asked for it. Otherwise a device
/// keypair is generated, the request is posted, and the request and keypair are
/// saved ([`ah_vault::PendingDeviceEnrollment`]) before anything waits on it
/// ([`begin_join`]). `on_waiting` is called before waiting (the caller shows
/// the fingerprint so the operator can approve). Leaves `vault` initialized,
/// protected by `options.passphrase`, and unlocked ([`finish_join`]).
///
/// A host that holds a copy of a vault (`vault/umk.json`) but is not one of
/// its devices joins **that** vault: the grant must be for the vault the
/// copy belongs to (as if `options.expect_vault_fingerprint` named it), and
/// the join moves the copy aside and writes this device's own wrapping in its
/// place (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § The proxy host's
/// vault device, decision Q49; `specs/Self-Hosted-Fleet.md` §3.2.2).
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
    let prepared = begin_join(vault, transport, options).await?;
    let deadline = tokio::time::Instant::now() + options.wait;
    let mut announced = false;
    let grant = loop {
        match poll_grant(transport, &prepared.request).await? {
            GrantPoll::Granted(grant) => break *grant,
            GrantPoll::Gone => return Err(drop_gone_request(vault, &prepared.request)),
            GrantPoll::Pending => {}
        }
        if !announced {
            on_waiting(&prepared.request, prepared.origin);
            announced = true;
        }
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "no device approved the enrollment within {} seconds. The request stays on the \
                 server (for one hour after it was posted) and this host keeps it: approve it \
                 with `ah credentials device approve {}` on an enrolled device, then run `ah \
                 credentials device enroll` here again to finish",
                options.wait.as_secs(),
                prepared.request.computed_fingerprint().short
            );
        }
        tokio::time::sleep(options.poll_interval).await;
    };
    finish_join(vault, transport, prepared, grant, options).await
}

/// Whether `pin` (as typed or saved) names `fingerprint`: a prefix of its
/// digest. An empty pin names nothing.
fn pin_matches(pin: &str, fingerprint: &Fingerprint) -> bool {
    let expected = normalize_fingerprint(pin);
    !expected.is_empty() && fingerprint.digest_hex.starts_with(&expected)
}

/// Refuse a `--vault-fingerprint` that cannot name a vault.
pub(crate) fn check_vault_pin(pin: &str) -> Result<()> {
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
pub(crate) fn same_server(a: &str, b: &str) -> bool {
    a.trim_end_matches('/') == b.trim_end_matches('/')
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

/// The name a joining device posts: the one given, else this host's name,
/// else `this-device`. Shared by `ah credentials device enroll` and the
/// daemon's declared join.
pub fn device_name_or_default(given: Option<&str>) -> String {
    let name = given
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| gethostname::gethostname().to_string_lossy().trim().to_string());
    if name.is_empty() {
        "this-device".to_string()
    } else {
        name
    }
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
    // A held vault whose key file is a dangling symlink opens nothing: the
    // host enrolls like a new one, and the link and the files beside it are
    // moved aside once the grant verifies (Self-Hosted-Fleet.md §3.2.2).
    if vault.umk_is_dangling_symlink() {
        let signed = vault.held_vault_signed_devices().map(|d| d.len()).unwrap_or(0);
        let pin = if args.vault_fingerprint.is_some() {
            "the join is pinned to the --vault-fingerprint given".to_string()
        } else if signed > 0 {
            format!(
                "the join is pinned to the vault that signed the {signed} invited device(s) its \
                 roster lists (a grant from any other vault is refused)"
            )
        } else {
            "its roster records no device the vault signed, so the join is NOT pinned to a \
             vault: compare the vault fingerprint it prints with `ah credentials device list` \
             on a trusted device, or pass --vault-fingerprint"
                .to_string()
        };
        eprintln!(
            "The vault key file {} on this host is a dangling symlink (its target is missing), \
             so the vault there cannot be opened. Enrolling makes this host a device of a vault; \
             once approved, the link (never followed) and the vault's membership files are moved \
             aside (kept under {}); {pin}.",
            vault.paths().umk_file().display(),
            vault.paths().displaced_dir().display()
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
             refused); once approved, its copied key file is moved aside (kept under {}) and \
             replaced by this device's own, protected by the passphrase given now.",
            held.short,
            credentials_dir.display(),
            vault.paths().displaced_dir().display()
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
    let options = JoinOptions {
        server: server.clone(),
        device_name: device_name_or_default(args.device_name.as_deref()),
        passphrase: passphrase.clone(),
        expect_vault_fingerprint: args.vault_fingerprint.clone(),
        wait: args.wait,
        poll_interval: DEFAULT_POLL_INTERVAL,
        replace_unopenable_device_vault: false,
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
    if let Some(moved) = &report.moved_aside {
        eprintln!(
            "The vault this host held was moved aside to {}.",
            moved.display()
        );
    }
    // A pinned join (a copied vault pins the vault itself) leaves nothing to
    // compare.
    if !report.pinned {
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
                replace_unopenable_device_vault: false,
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

    /// A per-test log (AGENTS.md), kept only when the test fails.
    struct TestLog(std::path::PathBuf);

    impl TestLog {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "ah-cli-device-enrollment-{name}-{}.log",
                std::process::id()
            ));
            let _ = std::fs::write(&path, format!("{name}\n"));
            Self(path)
        }

        fn record(&self, line: impl AsRef<str>) {
            use std::io::Write as _;
            if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(&self.0) {
                let _ = writeln!(file, "{}", line.as_ref());
            }
        }

        fn context(&self) -> String {
            let size = std::fs::metadata(&self.0).map(|m| m.len()).unwrap_or(0);
            format!("log: {} ({size} bytes)", self.0.display())
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                let _ = std::fs::remove_file(&self.0);
            }
        }
    }

    fn options(replace_unopenable_device_vault: bool) -> JoinOptions {
        JoinOptions {
            server: "http://127.0.0.1:9".to_string(),
            device_name: "d".to_string(),
            passphrase: "joiner-passphrase".to_string(),
            expect_vault_fingerprint: None,
            wait: Duration::from_millis(10),
            poll_interval: Duration::from_millis(10),
            replace_unopenable_device_vault,
        }
    }

    /// A vault of device A that invited one more device, and a host holding
    /// A's `this-device.json` and `devices.json` with no `umk.json` yet.
    fn vault_a_and_host() -> (tempfile::TempDir, Vault, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let mut a = Vault::open(dir.path().join("a"));
        a.create_first_device("a-passphrase", "device-a").unwrap();
        let request = new_enrollment_request(&generate_device(), "device-c");
        a.approve_enrollment(&request, &request.computed_fingerprint()).unwrap();
        let host = dir.path().join("host");
        let vault_dir = host.join("vault");
        std::fs::create_dir_all(&vault_dir).unwrap();
        for name in ["this-device.json", "devices.json"] {
            std::fs::copy(a.paths().vault_dir().join(name), vault_dir.join(name)).unwrap();
        }
        (dir, a, host)
    }

    /// Only a `umk.json` symlink whose target is missing is a held vault whose
    /// key is gone; it is joinable by the daemon and by `device enroll` alike,
    /// pinned by the invited device of its roster. A link whose target exists
    /// is the vault it names; a regular file that does not parse, and a roster
    /// beside a dangling key that does not parse, are errors.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn only_a_dangling_key_link_is_a_held_vault_without_its_key() {
        let log = TestLog::new("classify-dangling");
        let (dir, a, host) = vault_a_and_host();
        let umk = host.join("vault").join("umk.json");
        let target = dir.path().join("secrets").join("umk.json");
        std::os::unix::fs::symlink(&target, &umk).unwrap();
        let vault = Vault::open(&host);
        for replace in [true, false] {
            let classified = classify_host_vault(&vault, &options(replace));
            log.record(format!("dangling, replace={replace}: {classified:?}"));
            match classified {
                Ok(HostVault::HeldKeyMissing { signed_devices }) => {
                    assert_eq!(signed_devices.len(), 1, "{}", log.context());
                }
                other => panic!("{other:?}; {}", log.context()),
            }
        }

        // The roster beside a dangling key does not parse: an error.
        let devices = host.join("vault").join("devices.json");
        let roster = std::fs::read(&devices).unwrap();
        std::fs::write(&devices, b"{ not a roster").unwrap();
        let error = classify_host_vault(&vault, &options(true)).unwrap_err().to_string();
        log.record(format!("malformed roster: {error}"));
        assert!(
            error.contains("dangling symlink") && error.contains("nothing was changed"),
            "{error}; {}",
            log.context()
        );
        // One readable sentence: no source indentation leaked into it.
        assert!(!error.contains("  "), "{error}; {}", log.context());
        std::fs::write(&devices, roster).unwrap();

        // The link's target appears: the vault it names, read through it.
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::copy(a.paths().umk_file(), &target).unwrap();
        let classified = classify_host_vault(&vault, &options(true)).unwrap();
        log.record(format!("readable link: {classified:?}"));
        assert_eq!(
            classified,
            HostVault::Held(a.vault_fingerprint().unwrap()),
            "{}",
            log.context()
        );

        // A regular file that cannot be parsed: an error, never "no key".
        std::fs::remove_file(&umk).unwrap();
        std::fs::write(&umk, b"not a vault key").unwrap();
        let error = classify_host_vault(&vault, &options(true)).unwrap_err().to_string();
        log.record(format!("malformed file: {error}"));
        assert!(
            error.contains("cannot be read") && error.contains("nothing was changed"),
            "{error}; {}",
            log.context()
        );
        assert!(!error.contains("dangling"), "{error}");
    }

    /// A dangling key whose roster lists only the self-enrolled first device
    /// is still joinable, but pins nothing.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_dangling_key_with_a_first_device_roster_pins_nothing() {
        let log = TestLog::new("classify-unpinned");
        let dir = tempfile::tempdir().unwrap();
        let mut a = Vault::open(dir.path().join("a"));
        a.create_first_device("a-passphrase", "device-a").unwrap();
        let vault_dir = dir.path().join("host").join("vault");
        std::fs::create_dir_all(&vault_dir).unwrap();
        std::fs::copy(a.paths().devices_file(), vault_dir.join("devices.json")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("missing"), vault_dir.join("umk.json")).unwrap();
        let classified =
            classify_host_vault(&Vault::open(dir.path().join("host")), &options(false));
        log.record(format!("{classified:?}"));
        assert_eq!(
            classified.unwrap(),
            HostVault::HeldKeyMissing {
                signed_devices: Vec::new()
            },
            "{}",
            log.context()
        );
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
