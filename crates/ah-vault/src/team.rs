// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Team sharing: Team Key, recipient wrapping, membership, and epochs
//! (milestone M6).
//!
//! ## Model (design §"Team Sharing Model")
//!
//! A **team** has a set of **members**, each identified by an X25519 *identity*
//! public key (the same kind of recipient key a user's vault publishes in
//! [`crate::umk::WrappedVault`]). A team owns a random 256-bit **Team Key**
//! ([`ah_vault_crypto::SymmetricKey`]).
//!
//! - **Team Key wrapping** — the Team Key is wrapped *to each member's X25519
//!   public key* with the M0 recipient-wrapping primitive
//!   ([`ah_vault_crypto::wrap::wrap_to_recipient`]). Only the holder of the
//!   matching private key can unwrap it. This is `O(members)` ciphertext, once
//!   per team — not `O(members × secrets)`.
//! - **Shared secret** — a credential shared with a team is sealed under a fresh
//!   per-secret **DEK** (exactly like a personal object), but the DEK is wrapped
//!   **to the Team Key** (not the UMK). Every current member therefore decrypts
//!   the same secret: unwrap the Team Key with their private key, unwrap the DEK
//!   with the Team Key, open the secret with the DEK. A non-member cannot unwrap
//!   the Team Key, so the chain stops at the first step.
//!
//! ## Membership churn
//!
//! - **Add member** ([`TeamState::add_member`]) — fetch the new member's public
//!   key and wrap the *current* Team Key to it. **No** existing ciphertext or DEK
//!   wrapping is touched (the existing wraps already decrypt under the unchanged
//!   Team Key).
//! - **Remove member** ([`TeamState::remove_member`]) — the hard case. The
//!   removed member already saw any plaintext they could decrypt and may have
//!   cached ciphertext + their key, so stopping *future* wraps is not enough.
//!   Removal therefore **rotates the Team Key** (a fresh key + an incremented
//!   epoch), re-wraps the *new* Team Key to the **remaining** members only, and
//!   returns the old + new Team Keys so the caller can rewrap affected shared
//!   secrets. The removed member's stale wrapped Team Key cannot unwrap the new
//!   one. A [`RemovalOutcome`] is returned carrying the explicit
//!   **upstream-rotation requirement** (see below).
//!
//! ## Epochs / versioning (design §"Versioning / epochs")
//!
//! The Team Key carries an **epoch** counter (starts at 1, `+1` on every
//! rotation). Each shared object is tagged with the epoch of the Team Key its
//! DEK is wrapped under ([`SharedObject::team_key_epoch`]). A
//! [`TeamState::min_decryption_epoch`] lets retired epochs be archived: a client
//! that cannot read a secret can still **rewrap** its DEK from one Team-Key
//! epoch to the next *without seeing the plaintext*
//! ([`SharedObject::rewrap_dek`]) — which is exactly what makes an unprivileged
//! removal-rekey possible.
//!
//! ## True revocation
//!
//! Re-wrapping does **not** revoke knowledge of a secret the ex-member already
//! read. [`RemovalOutcome::requires_upstream_rotation`] is set on every removal
//! that touched shared secrets, and [`RemovalOutcome::secrets_to_rotate_upstream`]
//! lists them, so the caller (and ultimately the UI / refresh automation, M7)
//! surfaces upstream rotation as the explicit completing step. The module never
//! pretends re-wrapping alone revokes knowledge.

use crate::error::{Result, VaultError};
use crate::object::validate_object_id;
use crate::provenance::{RefresherDesignation, SharedProvenance};
use ah_vault_crypto::SymmetricKey;
use ah_vault_crypto::envelope::{generate_dek, open_secret, seal_secret, unwrap_dek, wrap_dek};
use ah_vault_crypto::sign::ProvenanceSigner;
use ah_vault_crypto::wrap::{
    RecipientKeypair, RecipientPublicKey, unwrap_with_recipient, wrap_to_recipient,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Current on-disk format version for [`TeamState`].
const TEAM_STATE_VERSION: u8 = 1;
/// Current on-disk format version for [`SharedObject`].
const SHARED_OBJECT_VERSION: u8 = 1;

/// Sanitize a logical team id into a single filesystem-safe path component, so a
/// team's state lives at `vault/teams/<sanitized>/team.json`. Mirrors
/// [`crate::object::object_id`]'s sanitization.
pub fn sanitize_team_id(team: &str) -> String {
    team.chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' | '.' => c,
            _ => '_',
        })
        .collect()
}

/// Validate that a team id is already in the canonical single-component form
/// accepted for `vault/teams/<team>/team.json`.
pub fn validate_team_id(team_id: &str) -> Result<()> {
    if team_id.is_empty() {
        return Err(VaultError::Malformed("team id must not be empty"));
    }
    if matches!(team_id, "." | "..") {
        return Err(VaultError::Malformed("team id must not be a dot segment"));
    }
    if sanitize_team_id(team_id) != team_id {
        return Err(VaultError::Malformed(
            "team id must be a single canonical filesystem-safe path component",
        ));
    }
    Ok(())
}

// =============================================================================
// Team Key
// =============================================================================

/// A team's symmetric **Team Key** tagged with its **epoch**. The key bytes
/// zeroize on drop (via [`SymmetricKey`]). A shared secret's DEK is wrapped under
/// the Team Key; the Team Key itself is wrapped to each member's X25519 public
/// key.
pub struct TeamKey {
    /// The 256-bit Team Key.
    pub key: SymmetricKey,
    /// The epoch this key belongs to (`1` at creation, `+1` on each rotation).
    pub epoch: u64,
}

impl TeamKey {
    /// Generate a fresh Team Key at the given epoch.
    fn generate(epoch: u64) -> Self {
        Self {
            key: SymmetricKey::generate(),
            epoch,
        }
    }
}

impl core::fmt::Debug for TeamKey {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TeamKey").field("epoch", &self.epoch).finish_non_exhaustive()
    }
}

// =============================================================================
// Member records + on-disk team state
// =============================================================================

/// One team member's public record. Holds **only** the member's X25519 public
/// key, a human id, and the current Team Key wrapped to that public key (opaque
/// ciphertext). No private material ever appears here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberRecord {
    /// Stable member id (e.g. a platform user id / handle).
    pub id: String,
    /// The member's X25519 identity public key (the Team Key is wrapped to this).
    #[serde(with = "crate::hex::array32")]
    pub x25519_public: [u8; 32],
    /// The **current-epoch** Team Key wrapped (sealed-box style) to this
    /// member's X25519 public key. Opaque ciphertext; only this member's private
    /// key can unwrap it.
    #[serde(with = "crate::hex::vec")]
    pub wrapped_team_key: Vec<u8>,
}

/// The on-disk per-team state (`vault/teams/<team>/team.json`): membership,
/// each member's current wrapped Team Key, and the current key epoch. All fields
/// are server-readable metadata or opaque ciphertext; never a plaintext key.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TeamState {
    /// On-disk format version.
    pub version: u8,
    /// The logical (unsanitized) team id.
    pub team_id: String,
    /// The current Team Key epoch (incremented on every rotation). Starts at 1.
    pub epoch: u64,
    /// The minimum Team-Key epoch a shared object may still be decrypted at.
    /// Shared objects wrapped under an epoch below this have been (or must be)
    /// rewrapped forward; retired epochs can then be archived (design
    /// §"`min_decryption_version`"). Starts at 1.
    pub min_decryption_epoch: u64,
    /// Enrolled members keyed by member id (`BTreeMap` keeps the JSON stable).
    pub members: BTreeMap<String, MemberRecord>,
    /// The team-wide **authorized refresher** (M7): the member id + published
    /// Ed25519 key authorized to write/refresh shared secrets that do not carry a
    /// per-secret override. `None` until a refresher is designated.
    #[serde(default)]
    pub default_refresher: Option<RefresherDesignation>,
    /// Per-secret authorized-refresher overrides (M7), keyed by the shared
    /// object's id. An entry here takes precedence over [`Self::default_refresher`]
    /// for that one secret.
    #[serde(default)]
    pub secret_refreshers: BTreeMap<String, RefresherDesignation>,
}

impl TeamState {
    /// The number of current members.
    pub fn member_count(&self) -> usize {
        self.members.len()
    }

    /// Whether `member_id` is a current member.
    pub fn contains(&self, member_id: &str) -> bool {
        self.members.contains_key(member_id)
    }

    /// Look up a member record by id.
    pub fn member(&self, member_id: &str) -> Option<&MemberRecord> {
        self.members.get(member_id)
    }

    /// The minimum Team-Key epoch a shared object may still be decrypted at.
    pub fn min_decryption_epoch(&self) -> u64 {
        self.min_decryption_epoch
    }

    /// Create a brand-new team at epoch 1 with an initial set of members. A
    /// fresh Team Key is generated and wrapped to every member's X25519 public
    /// key. Returns the persistable [`TeamState`] alongside the live
    /// [`TeamKey`] (so the creator need not immediately unwrap it).
    ///
    /// `members` is a list of `(member_id, x25519_public)` pairs. Duplicate ids
    /// are rejected with [`VaultError::MemberExists`]; an empty set is rejected
    /// with [`VaultError::LastMember`] (a team must have at least one member).
    pub fn create(team_id: &str, members: &[(String, [u8; 32])]) -> Result<(Self, TeamKey)> {
        validate_team_id(team_id)?;
        if members.is_empty() {
            return Err(VaultError::LastMember);
        }
        let team_key = TeamKey::generate(1);
        let mut roster = BTreeMap::new();
        for (id, pubkey) in members {
            if roster.contains_key(id) {
                return Err(VaultError::MemberExists(id.clone()));
            }
            let recipient = RecipientPublicKey::from_bytes(*pubkey);
            let wrapped_team_key = wrap_to_recipient(&recipient, &team_key.key)?;
            roster.insert(
                id.clone(),
                MemberRecord {
                    id: id.clone(),
                    x25519_public: *pubkey,
                    wrapped_team_key,
                },
            );
        }
        let state = TeamState {
            version: TEAM_STATE_VERSION,
            team_id: team_id.to_string(),
            epoch: 1,
            min_decryption_epoch: 1,
            members: roster,
            default_refresher: None,
            secret_refreshers: BTreeMap::new(),
        };
        Ok((state, team_key))
    }

    /// Designate the team-wide **authorized refresher** (M7): the member id +
    /// their published Ed25519 key authorized to write/refresh shared secrets.
    /// Applies to every shared secret without a per-secret override. The
    /// `member_id` must be a current member.
    pub fn set_default_refresher(
        &mut self,
        member_id: &str,
        ed25519_public: [u8; 32],
    ) -> Result<()> {
        if !self.members.contains_key(member_id) {
            return Err(VaultError::MemberNotFound(member_id.to_string()));
        }
        self.default_refresher = Some(RefresherDesignation::new(member_id, ed25519_public));
        Ok(())
    }

    /// Designate a **per-secret authorized-refresher override** (M7) for one
    /// shared object id, taking precedence over the team default for that secret.
    /// The `member_id` must be a current member.
    pub fn set_secret_refresher(
        &mut self,
        object_id: &str,
        member_id: &str,
        ed25519_public: [u8; 32],
    ) -> Result<()> {
        validate_object_id(object_id)?;
        if !self.members.contains_key(member_id) {
            return Err(VaultError::MemberNotFound(member_id.to_string()));
        }
        self.secret_refreshers.insert(
            object_id.to_string(),
            RefresherDesignation::new(member_id, ed25519_public),
        );
        Ok(())
    }

    /// Resolve the **authorized refresher** for a shared object id: the per-secret
    /// override if present, else the team default. Returns
    /// [`VaultError::NoRefresher`] if neither is designated — a member must not
    /// trust a shared version when no published key exists to verify it against.
    pub fn authorized_refresher(&self, object_id: &str) -> Result<&RefresherDesignation> {
        self.secret_refreshers
            .get(object_id)
            .or(self.default_refresher.as_ref())
            .ok_or_else(|| VaultError::NoRefresher(object_id.to_string()))
    }

    /// Unwrap the **current-epoch** Team Key for a member, using that member's
    /// X25519 recipient keypair. Returns [`VaultError::MemberNotFound`] when the
    /// keypair's public key is not on the roster, and
    /// [`VaultError::Crypto`]`(Decryption)` when the wrapped blob does not unwrap
    /// under this key (i.e. the caller is not the intended recipient).
    pub fn unwrap_team_key(&self, member_keypair: &RecipientKeypair) -> Result<TeamKey> {
        let member_pub = member_keypair.public().to_bytes();
        let record = self
            .members
            .values()
            .find(|m| m.x25519_public == member_pub)
            .ok_or_else(|| VaultError::MemberNotFound(crate::hex::encode(&member_pub)))?;
        let key = unwrap_with_recipient(member_keypair, &record.wrapped_team_key)?;
        Ok(TeamKey {
            key,
            epoch: self.epoch,
        })
    }

    /// **Add a member**: wrap the *current* Team Key to the new member's X25519
    /// public key and record them. This does **not** re-encrypt or re-wrap any
    /// existing object ciphertext or DEK — the new member can decrypt every
    /// already-shared secret because those DEKs are wrapped under the unchanged
    /// Team Key.
    ///
    /// Requires the live current Team Key (the caller obtained it via
    /// [`unwrap_team_key`](Self::unwrap_team_key)); its epoch must match this
    /// team's current epoch. Rejects a duplicate id with
    /// [`VaultError::MemberExists`].
    pub fn add_member(
        &mut self,
        team_key: &TeamKey,
        member_id: &str,
        x25519_public: [u8; 32],
    ) -> Result<()> {
        if team_key.epoch != self.epoch {
            return Err(VaultError::Malformed(
                "add_member: supplied Team Key epoch does not match the current team epoch",
            ));
        }
        if self.members.contains_key(member_id) {
            return Err(VaultError::MemberExists(member_id.to_string()));
        }
        let recipient = RecipientPublicKey::from_bytes(x25519_public);
        let wrapped_team_key = wrap_to_recipient(&recipient, &team_key.key)?;
        self.members.insert(
            member_id.to_string(),
            MemberRecord {
                id: member_id.to_string(),
                x25519_public,
                wrapped_team_key,
            },
        );
        Ok(())
    }

    /// **Remove a member**: rotate the Team Key (fresh key, epoch `+1`), drop the
    /// removed member, and re-wrap the *new* Team Key to the **remaining members
    /// only**. The removed member's stale wrapped Team Key (which they may have
    /// cached) cannot unwrap the new one.
    ///
    /// Requires the live *current* (pre-rotation) Team Key so it can return it
    /// alongside the new one — the caller uses the pair to rewrap affected shared
    /// secrets from the old Team Key to the new one
    /// ([`SharedObject::rewrap_dek`]) **without decrypting any payload**.
    ///
    /// Returns a [`RotatedTeamKeys`] holding both keys (old + new). Refuses to
    /// remove the last member ([`VaultError::LastMember`]) or an unknown member
    /// ([`VaultError::MemberNotFound`]).
    ///
    /// This method rotates the *key material only*; it does not itself touch
    /// shared objects (the vault facade does that, marking them must-rotate and
    /// optionally rewrapping). The "true revocation requires upstream rotation"
    /// follow-up is surfaced by [`Vault::remove_team_member`](crate::vault::Vault::remove_team_member).
    pub fn remove_member(
        &mut self,
        current_team_key: &TeamKey,
        member_id: &str,
    ) -> Result<RotatedTeamKeys> {
        if current_team_key.epoch != self.epoch {
            return Err(VaultError::Malformed(
                "remove_member: supplied Team Key epoch does not match the current team epoch",
            ));
        }
        if !self.members.contains_key(member_id) {
            return Err(VaultError::MemberNotFound(member_id.to_string()));
        }
        if self.members.len() <= 1 {
            return Err(VaultError::LastMember);
        }

        // Drop the removed member.
        self.members.remove(member_id);

        // Rotate: a fresh Team Key at the next epoch.
        let new_epoch = self.epoch + 1;
        let new_team_key = TeamKey::generate(new_epoch);

        // Re-wrap the NEW Team Key to each REMAINING member only.
        for record in self.members.values_mut() {
            let recipient = RecipientPublicKey::from_bytes(record.x25519_public);
            record.wrapped_team_key = wrap_to_recipient(&recipient, &new_team_key.key)?;
        }
        self.epoch = new_epoch;

        Ok(RotatedTeamKeys {
            old: TeamKey {
                key: SymmetricKey::from_bytes(*current_team_key.key.as_bytes()),
                epoch: current_team_key.epoch,
            },
            new: new_team_key,
        })
    }
}

/// The old + new Team Keys produced by a [`TeamState::remove_member`] rotation.
/// The caller uses the pair to rewrap affected shared secrets' DEKs forward
/// (old → new) without decrypting any payload.
pub struct RotatedTeamKeys {
    /// The pre-rotation Team Key (still needed to *unwrap* DEKs sealed before the
    /// rotation, so they can be rewrapped forward).
    pub old: TeamKey,
    /// The post-rotation Team Key (wrapped only to remaining members).
    pub new: TeamKey,
}

impl core::fmt::Debug for RotatedTeamKeys {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RotatedTeamKeys")
            .field("old_epoch", &self.old.epoch)
            .field("new_epoch", &self.new.epoch)
            .finish_non_exhaustive()
    }
}

/// The result of a member removal performed through the vault facade
/// ([`Vault::remove_team_member`](crate::vault::Vault::remove_team_member)).
///
/// It records the rotation outcome **and** the explicit, honest follow-up: a
/// removed member already saw any plaintext they could decrypt, so re-wrapping
/// the Team Key does **not** revoke that knowledge. True revocation of a
/// credential the ex-member already read requires rotating it *at the upstream
/// provider* (design §"True revocation"). This struct surfaces that as a flag +
/// the affected secret ids, never silently implying re-wrapping was sufficient.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemovalOutcome {
    /// The team's new (post-rotation) Team Key epoch.
    pub new_epoch: u64,
    /// Shared object ids whose Team Key was rotated out from under them and that
    /// were marked **must-rotate** (lazy) or already rewrapped (eager).
    pub affected_secrets: Vec<String>,
    /// `true` iff at least one shared secret was affected — meaning the removed
    /// member could previously read those secrets, so the platform / UI MUST
    /// drive an **upstream provider rotation** to truly revoke their access.
    /// Re-wrapping alone is insufficient.
    pub requires_upstream_rotation: bool,
    /// Whether the affected secrets were rewrapped eagerly (`true`, the "panic"
    /// path) or left marked must-rotate for lazy rewrap on next access
    /// (`false`).
    pub eager_rewrap: bool,
    /// The list of secret ids the caller must rotate at the upstream provider to
    /// truly revoke the ex-member's access (identical membership to
    /// `affected_secrets`; named explicitly for the surfaced follow-up).
    pub secrets_to_rotate_upstream: Vec<String>,
}

// =============================================================================
// Shared object (DEK wrapped to the Team Key)
// =============================================================================

/// A **team-shared** sealed credential object (`vault/objects/<id>.json` for a
/// shared secret). Like [`crate::object::SealedObject`], the credential is sealed
/// under a fresh per-secret DEK; unlike it, the DEK is wrapped **to the Team
/// Key** (not the UMK), so every current member decrypts.
///
/// The object is tagged with the **team id** it is shared with and the **Team
/// Key epoch** its DEK is wrapped under. The `must_rotate` flag marks a secret
/// whose Team Key has been rotated (member removal) but whose DEK has not yet
/// been rewrapped forward (lazy re-encryption).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SharedObject {
    /// On-disk format version.
    pub version: u8,
    /// The (sanitized) object id, mirrored here so the object is self-describing.
    pub id: String,
    /// The team this object is shared with (logical team id).
    pub team_id: String,
    /// The Team Key epoch the DEK below is wrapped under (à la Vault Transit's
    /// `vault:v<N>:` key-version prefix).
    pub team_key_epoch: u64,
    /// `true` when the Team Key was rotated (member removal) but this object's
    /// DEK has not yet been rewrapped to the new key — i.e. it still needs a
    /// lazy/eager rewrap. Cleared by [`rewrap_dek`](Self::rewrap_dek).
    #[serde(default)]
    pub must_rotate: bool,
    /// The DEK wrapped under the Team Key (of `team_key_epoch`).
    #[serde(with = "crate::hex::vec")]
    pub wrapped_dek: Vec<u8>,
    /// The credential plaintext sealed under the DEK (self-describing AEAD blob,
    /// including its algorithm id and commitment tag).
    #[serde(with = "crate::hex::vec")]
    pub sealed_secret: Vec<u8>,
    /// The **authorized-refresher provenance** for this version (M7): who signed
    /// it, at what version + timestamp, and the Ed25519 signature over
    /// `(secret-id, version, ciphertext, timestamp)`. `None` only for the legacy
    /// M6 unsigned [`seal`](Self::seal) path; members reject an unsigned version
    /// via [`verify_provenance`](Self::verify_provenance).
    #[serde(default)]
    pub provenance: Option<SharedProvenance>,
}

impl SharedObject {
    /// Seal `plaintext` into a new shared object under a team's Team Key: a fresh
    /// DEK seals the secret, and the DEK is wrapped to the Team Key. The object
    /// is tagged with the team id and the Team Key's epoch.
    pub fn seal(id: String, team_id: &str, team_key: &TeamKey, plaintext: &[u8]) -> Result<Self> {
        validate_object_id(&id)?;
        validate_team_id(team_id)?;
        let dek = generate_dek();
        let sealed_secret = seal_secret(&dek, plaintext)?;
        let wrapped_dek = wrap_dek(&team_key.key, &dek)?;
        Ok(Self {
            version: SHARED_OBJECT_VERSION,
            id,
            team_id: team_id.to_string(),
            team_key_epoch: team_key.epoch,
            must_rotate: false,
            wrapped_dek,
            sealed_secret,
            provenance: None,
        })
    }

    /// Seal `plaintext` into a new **signed** shared object (M7): like
    /// [`seal`](Self::seal), but the authorized refresher then signs the tuple
    /// `(secret-id, version, ciphertext, timestamp)` with their Ed25519 key and
    /// the signature is attached as [`SharedProvenance`]. The signed `secret-id`
    /// is the object's stable id; `ciphertext` is the object's `sealed_secret`
    /// AEAD blob (so the signature binds to the exact encrypted payload);
    /// `version` and `timestamp` are recorded on the provenance record.
    ///
    /// `signer_id` is the refresher's member id; `signer` is their Ed25519
    /// identity signer. Member clients later verify with
    /// [`verify_provenance`](Self::verify_provenance).
    #[allow(clippy::too_many_arguments)]
    pub fn seal_signed(
        id: String,
        team_id: &str,
        team_key: &TeamKey,
        plaintext: &[u8],
        signer_id: &str,
        signer: &ProvenanceSigner,
        version: u64,
        timestamp: i64,
    ) -> Result<Self> {
        let mut object = Self::seal(id, team_id, team_key, plaintext)?;
        object.provenance = Some(SharedProvenance::sign(
            signer_id,
            signer,
            &object.id,
            version,
            &object.sealed_secret,
            timestamp,
        ));
        Ok(object)
    }

    /// **Member-side provenance gate** (M7): verify this object's refresher
    /// signature against the team's *authorized refresher* designation, returning
    /// `Ok(())` only when the signature is present, well-formed, and verifies over
    /// this object's own `(id, version, sealed_secret, timestamp)`.
    ///
    /// Rejections:
    /// - [`VaultError::MissingProvenance`] — no signature attached at all;
    /// - [`VaultError::NoRefresher`] — the team designated no refresher to check
    ///   against (surfaced by [`TeamState::authorized_refresher`]);
    /// - [`VaultError::ProvenanceVerification`] — the signature is invalid,
    ///   tampered, or from a key other than the authorized refresher's (i.e. a
    ///   non-authorized member's write, even if relayed by the server).
    ///
    /// A member MUST call this and require `Ok(())` before trusting/using a new
    /// shared version. This is the authoritative guarantee; any server-side ACL
    /// is advisory.
    pub fn verify_provenance(&self, team: &TeamState) -> Result<()> {
        let prov = self
            .provenance
            .as_ref()
            .ok_or_else(|| VaultError::MissingProvenance(self.id.clone()))?;
        let authorized = team.authorized_refresher(&self.id)?;
        prov.verify(&self.id, &self.sealed_secret, authorized)
    }

    /// Open this shared object **only if** its refresher provenance verifies
    /// against the team's authorized refresher (M7). Combines
    /// [`verify_provenance`](Self::verify_provenance) with [`open`](Self::open) so
    /// a caller cannot accidentally use an unverified version. Returns the
    /// provenance error before ever unwrapping the DEK on a bad signature.
    pub fn open_verified(&self, team: &TeamState, team_key: &TeamKey) -> Result<Vec<u8>> {
        self.verify_provenance(team)?;
        self.open(team_key)
    }

    /// Open this shared object under `team_key`, returning the original
    /// plaintext bytes. The supplied Team Key's epoch must match the object's
    /// tag, otherwise the DEK was wrapped under a different key
    /// ([`VaultError::Crypto`]`(Decryption)`). A non-member never reaches this
    /// (they cannot unwrap the Team Key in the first place).
    pub fn open(&self, team_key: &TeamKey) -> Result<Vec<u8>> {
        if self.version != SHARED_OBJECT_VERSION {
            return Err(VaultError::Malformed("unsupported shared-object version"));
        }
        let dek = unwrap_dek(&team_key.key, &self.wrapped_dek)?;
        Ok(open_secret(&dek, &self.sealed_secret)?)
    }

    /// **Unprivileged rewrap** (design §"unprivileged removal-rekeys"): re-wrap
    /// this object's DEK from `old_team_key` to `new_team_key`, advancing the
    /// object's epoch tag and clearing [`must_rotate`](Self::must_rotate).
    ///
    /// Crucially this **never decrypts the secret payload** — it unwraps the DEK
    /// under the old Team Key and re-wraps the *same* DEK under the new Team Key.
    /// The `sealed_secret` ciphertext is left byte-for-byte unchanged. A client
    /// that holds both Team Keys but is not authorized to read the payload can
    /// still perform this rewrap.
    pub fn rewrap_dek(&mut self, old_team_key: &TeamKey, new_team_key: &TeamKey) -> Result<()> {
        if self.version != SHARED_OBJECT_VERSION {
            return Err(VaultError::Malformed("unsupported shared-object version"));
        }
        // Unwrap the DEK under the old Team Key (no secret payload touched).
        let dek = unwrap_dek(&old_team_key.key, &self.wrapped_dek)?;
        // Re-wrap the SAME DEK under the new Team Key.
        self.wrapped_dek = wrap_dek(&new_team_key.key, &dek)?;
        self.team_key_epoch = new_team_key.epoch;
        self.must_rotate = false;
        Ok(())
    }

    /// Mark this object as needing a Team-Key rewrap (lazy re-encryption after a
    /// member removal). Idempotent.
    pub fn mark_must_rotate(&mut self) {
        self.must_rotate = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_vault_crypto::CryptoError;

    /// A realistic shared-credential payload (a subscription token), serialized
    /// to the exact bytes the registry would store.
    fn payload() -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "agent": "claude",
            "account": "team-shared",
            "auth": {
                "type": "oauth",
                "access_token": "sk-team-SHARED-secret-abc123",
                "refresh_token": "rt_team_9f8e7d6c"
            },
            "expiresAt": "2026-12-31T23:59:59Z"
        }))
        .expect("payload serializes")
    }

    fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
        if needle.is_empty() || needle.len() > haystack.len() {
            return false;
        }
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    fn write_test_log(test_name: &str, message: &str) -> std::path::PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before unix epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "agent-harbor-ah-vault-{test_name}-{}-{nonce}.log",
            std::process::id(),
        ));
        std::fs::write(&path, message).expect("write test log");
        path
    }

    #[test]
    fn test_validate_team_id_rejects_noncanonical_path_components() {
        let log_path = write_test_log(
            "test_validate_team_id_rejects_noncanonical_path_components",
            "Testing team id canonicality\n",
        );

        for team_id in ["", ".", "..", "eng/prod", "eng prod"] {
            assert!(
                matches!(validate_team_id(team_id), Err(VaultError::Malformed(message)) if message.contains("team id")),
                "team id {team_id:?} must be rejected"
            );
        }
        assert!(validate_team_id("eng_prod").is_ok());
        std::fs::write(&log_path, "Team id canonicality completed\n").expect("write test log");
    }

    /// test_team_key_shared_dek_wrap_to_members — two members (two X25519
    /// keypairs) BOTH decrypt a shared secret via the Team Key, and a non-member's
    /// key CANNOT (it fails to unwrap the Team Key, and its private key cannot
    /// unwrap the DEK).
    #[test]
    fn test_team_key_shared_dek_wrap_to_members() {
        // Two members + one outsider, each with their own X25519 identity key.
        let alice = RecipientKeypair::generate();
        let bob = RecipientKeypair::generate();
        let mallory = RecipientKeypair::generate();

        let members = vec![
            ("alice".to_string(), alice.public().to_bytes()),
            ("bob".to_string(), bob.public().to_bytes()),
        ];
        let (state, creator_team_key) = TeamState::create("eng", &members).expect("create team");
        assert_eq!(state.epoch, 1);
        assert_eq!(state.member_count(), 2);

        // The shared secret's DEK is wrapped to the TEAM KEY (not any UMK).
        let pt = payload();
        let object = SharedObject::seal(
            "acct_team-shared_claude".into(),
            "eng",
            &creator_team_key,
            &pt,
        )
        .expect("seal shared object");
        assert_eq!(object.team_key_epoch, 1);
        assert!(!object.must_rotate);

        // The stored object must contain only ciphertext — no plaintext secret.
        let serialized = serde_json::to_vec(&object).expect("serialize object");
        for needle in [b"sk-team-SHARED".as_slice(), b"rt_team_9f8e".as_slice()] {
            assert!(
                !contains_subslice(&serialized, needle),
                "shared object must not contain plaintext secret bytes"
            );
        }

        // BOTH members unwrap the SAME Team Key from their own member record and
        // open the shared secret to byte-identical plaintext.
        for (member, kp) in [("alice", &alice), ("bob", &bob)] {
            let tk = state.unwrap_team_key(kp).unwrap_or_else(|e| {
                panic!("member {member} unwraps team key: {e:?}");
            });
            assert_eq!(tk.epoch, 1);
            // Each member recovers the EXACT Team Key the creator used.
            assert_eq!(
                tk.key.as_bytes(),
                creator_team_key.key.as_bytes(),
                "member {member} recovers the creator's Team Key"
            );
            let opened = object.open(&tk).unwrap_or_else(|e| {
                panic!("member {member} opens shared secret: {e:?}");
            });
            assert_eq!(opened, pt, "member {member} round-trip is byte-identical");
        }

        // NON-MEMBER: Mallory is not on the roster, so unwrap_team_key reports
        // MemberNotFound (her public key is not present).
        assert!(
            matches!(
                state.unwrap_team_key(&mallory),
                Err(VaultError::MemberNotFound(_))
            ),
            "a non-member must not be on the roster"
        );

        // Even if Mallory somehow obtains a member's wrapped-Team-Key blob, her
        // private key cannot unwrap it (recipient wrapping is to the member key).
        let alice_blob = &state.member("alice").expect("alice record").wrapped_team_key;
        assert!(
            matches!(
                unwrap_with_recipient(&mallory, alice_blob),
                Err(CryptoError::Decryption)
            ),
            "a non-member's key must not unwrap a member's wrapped Team Key"
        );

        // And a forged/random Team Key cannot open the DEK (so even guessing the
        // wrapping is useless): construct a wrong Team Key and attempt to open.
        let wrong = TeamKey {
            key: SymmetricKey::generate(),
            epoch: 1,
        };
        assert!(
            matches!(
                object.open(&wrong),
                Err(VaultError::Crypto(CryptoError::Decryption))
            ),
            "a wrong Team Key must not open the shared object"
        );
    }

    /// test_add_member_no_reencryption — adding a member ONLY wraps the current
    /// Team Key to them; the existing shared-object ciphertext + the existing
    /// members' DEK/Team-Key wrappings are byte-identical before/after, and the
    /// new member decrypts the already-shared secret.
    #[test]
    fn test_add_member_no_reencryption() {
        let alice = RecipientKeypair::generate();
        let bob = RecipientKeypair::generate();
        let carol = RecipientKeypair::generate();

        let members = vec![("alice".to_string(), alice.public().to_bytes())];
        let (mut state, team_key) = TeamState::create("eng", &members).expect("create team");

        // Seal a shared secret BEFORE adding the second member.
        let pt = payload();
        let object = SharedObject::seal("acct_team-shared_claude".into(), "eng", &team_key, &pt)
            .expect("seal");

        // Snapshot the pre-add state: the existing member's wrapped Team Key, the
        // object ciphertext, the object's wrapped DEK, and the team epoch.
        let alice_blob_before = state.member("alice").expect("alice").wrapped_team_key.clone();
        let object_before = serde_json::to_vec(&object).expect("serialize object before");
        let wrapped_dek_before = object.wrapped_dek.clone();
        let sealed_before = object.sealed_secret.clone();
        let epoch_before = state.epoch;

        // ADD BOB. This must only wrap the Team Key to Bob — nothing else.
        state.add_member(&team_key, "bob", bob.public().to_bytes()).expect("add bob");

        // CRITICAL: epoch unchanged (no rotation on add).
        assert_eq!(
            state.epoch, epoch_before,
            "adding a member does not rotate the Team Key"
        );
        assert_eq!(state.member_count(), 2);

        // CRITICAL: the existing member's wrapped Team Key is byte-identical
        // (not re-wrapped), and the object ciphertext + wrapped DEK are untouched.
        assert_eq!(
            state.member("alice").expect("alice").wrapped_team_key,
            alice_blob_before,
            "existing member's wrapped Team Key must be byte-identical (no re-wrap)"
        );
        let object_after = serde_json::to_vec(&object).expect("serialize object after");
        assert_eq!(
            object_after, object_before,
            "existing shared object must be byte-identical (no re-encryption)"
        );
        assert_eq!(
            object.wrapped_dek, wrapped_dek_before,
            "wrapped DEK untouched"
        );
        assert_eq!(
            object.sealed_secret, sealed_before,
            "sealed secret untouched"
        );

        // Bob's entry is NEW and is a fresh wrap (different ciphertext from Alice's
        // because each recipient wrap uses a fresh ephemeral key and a distinct
        // recipient public key).
        let bob_blob = state.member("bob").expect("bob").wrapped_team_key.clone();
        assert_ne!(
            bob_blob, alice_blob_before,
            "Bob's wrap differs from Alice's"
        );

        // Bob now decrypts the SAME, pre-existing shared secret via his own key.
        let bob_tk = state.unwrap_team_key(&bob).expect("bob unwraps team key");
        assert_eq!(bob_tk.key.as_bytes(), team_key.key.as_bytes());
        assert_eq!(object.open(&bob_tk).expect("bob opens"), pt);

        // Alice still decrypts (her access is unaffected by the add).
        let alice_tk = state.unwrap_team_key(&alice).expect("alice unwraps team key");
        assert_eq!(object.open(&alice_tk).expect("alice opens"), pt);

        // A duplicate add is rejected, and a third independent key (carol, never
        // added) cannot read.
        assert!(matches!(
            state.add_member(&team_key, "bob", bob.public().to_bytes()),
            Err(VaultError::MemberExists(_))
        ));
        assert!(matches!(
            state.unwrap_team_key(&carol),
            Err(VaultError::MemberNotFound(_))
        ));
    }

    /// test_remove_member_rotates_team_key_lazy — removing a member rotates the
    /// Team Key (epoch bumps), the new Team Key is wrapped to remaining members
    /// only, the removed member's OLD wrapped Team Key cannot unwrap the new one,
    /// the affected secret is marked must-rotate, the DEK rewrap to the new Team
    /// Key happens WITHOUT decrypting the payload, and remaining members still
    /// open the secret.
    #[test]
    fn test_remove_member_rotates_team_key_lazy() {
        let alice = RecipientKeypair::generate();
        let bob = RecipientKeypair::generate();
        let evil = RecipientKeypair::generate();

        let members = vec![
            ("alice".to_string(), alice.public().to_bytes()),
            ("bob".to_string(), bob.public().to_bytes()),
            ("evil".to_string(), evil.public().to_bytes()),
        ];
        let (mut state, team_key_v1) = TeamState::create("eng", &members).expect("create team");

        // Seal a shared secret under epoch-1 Team Key.
        let pt = payload();
        let mut object =
            SharedObject::seal("acct_team-shared_claude".into(), "eng", &team_key_v1, &pt)
                .expect("seal");
        assert_eq!(object.team_key_epoch, 1);

        // Capture what the removed member ("evil") could cache before removal:
        // their wrapped Team Key (epoch 1) and the object ciphertext.
        let evil_blob_v1 = state.member("evil").expect("evil").wrapped_team_key.clone();
        let evil_tk_v1 = state.unwrap_team_key(&evil).expect("evil unwraps v1 team key");
        assert_eq!(evil_tk_v1.key.as_bytes(), team_key_v1.key.as_bytes());
        let sealed_before = object.sealed_secret.clone();

        // REMOVE evil. Caller holds the live current (epoch-1) Team Key.
        let rotated = state.remove_member(&team_key_v1, "evil").expect("remove evil");

        // Epoch bumped; evil dropped; remaining members are alice + bob.
        assert_eq!(state.epoch, 2, "removal rotates the Team Key (epoch bump)");
        assert_eq!(rotated.new.epoch, 2);
        assert!(!state.contains("evil"));
        assert_eq!(state.member_count(), 2);
        // The rotated key actually changed.
        assert_ne!(
            rotated.new.key.as_bytes(),
            team_key_v1.key.as_bytes(),
            "rotation produces fresh Team-Key bytes"
        );
        assert_eq!(rotated.old.key.as_bytes(), team_key_v1.key.as_bytes());

        // The new Team Key is wrapped to the REMAINING members only, and they
        // recover the new key from their (re-wrapped) records.
        for (name, kp) in [("alice", &alice), ("bob", &bob)] {
            let tk = state.unwrap_team_key(kp).expect("remaining member unwraps new key");
            assert_eq!(tk.epoch, 2);
            assert_eq!(
                tk.key.as_bytes(),
                rotated.new.key.as_bytes(),
                "{name} recovers the NEW Team Key"
            );
        }

        // CRITICAL revocation: evil is no longer on the roster, so unwrap fails;
        // and evil's CACHED epoch-1 wrapped Team Key (the bytes they kept) still
        // only yields the OLD key — it cannot unwrap the NEW key, and the OLD key
        // is no longer wrapped to anyone.
        assert!(matches!(
            state.unwrap_team_key(&evil),
            Err(VaultError::MemberNotFound(_))
        ));
        let stale =
            unwrap_with_recipient(&evil, &evil_blob_v1).expect("old ciphertext still opens");
        assert_eq!(
            stale.as_bytes(),
            team_key_v1.key.as_bytes(),
            "evil's cache is the OLD key"
        );
        assert_ne!(
            stale.as_bytes(),
            rotated.new.key.as_bytes(),
            "evil's cached key is NOT the rotated key"
        );

        // LAZY: the affected secret is marked must-rotate (not yet rewrapped).
        object.mark_must_rotate();
        assert!(object.must_rotate);
        assert_eq!(
            object.team_key_epoch, 1,
            "still tagged at the old epoch until rewrapped"
        );

        // UNPRIVILEGED REWRAP WITHOUT DECRYPTING THE PAYLOAD: rewrap the DEK from
        // the old Team Key to the new one. The sealed payload ciphertext must be
        // byte-identical afterward (proving no decrypt/re-encrypt happened).
        object.rewrap_dek(&rotated.old, &rotated.new).expect("unprivileged DEK rewrap");
        assert_eq!(
            object.sealed_secret, sealed_before,
            "rewrap must NOT touch the sealed payload (no decryption of the secret)"
        );
        assert_eq!(object.team_key_epoch, 2, "object advanced to the new epoch");
        assert!(!object.must_rotate, "rewrap clears the must-rotate flag");

        // After rewrap, REMAINING members still open the secret (now via new key).
        let alice_tk = state.unwrap_team_key(&alice).expect("alice new key");
        let bob_tk = state.unwrap_team_key(&bob).expect("bob new key");
        assert_eq!(object.open(&alice_tk).expect("alice opens post-rewrap"), pt);
        assert_eq!(object.open(&bob_tk).expect("bob opens post-rewrap"), pt);

        // CRITICAL: evil's OLD key can no longer open the REWRAPPED object (its
        // DEK is now wrapped under the new Team Key).
        assert!(
            matches!(
                object.open(&evil_tk_v1),
                Err(VaultError::Crypto(CryptoError::Decryption))
            ),
            "the removed member's old key must not open the rewrapped object"
        );

        // Removing the last member is refused; removing an unknown member errors.
        let team_key_v2 = state.unwrap_team_key(&alice).expect("v2 key");
        assert!(matches!(
            state.remove_member(&team_key_v2, "ghost"),
            Err(VaultError::MemberNotFound(_))
        ));
        // Remove bob (leaving only alice), then refuse to remove the last member.
        let _ = state.remove_member(&team_key_v2, "bob").expect("remove bob");
        let team_key_v3 = state.unwrap_team_key(&alice).expect("v3 key");
        assert!(matches!(
            state.remove_member(&team_key_v3, "alice"),
            Err(VaultError::LastMember)
        ));
    }

    /// Vault-facade coverage: create a team on disk, share a secret, remove a
    /// member lazily through the facade, and assert the surfaced upstream-rotation
    /// follow-up flag + must-rotate marking + persisted epoch bump.
    #[test]
    fn test_vault_facade_remove_member_surfaces_upstream_rotation() {
        use crate::vault::Vault;

        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials");

        let mut v = Vault::open(&creds);
        v.create("team-facade-passphrase").expect("create vault");

        let alice = RecipientKeypair::generate();
        let bob = RecipientKeypair::generate();
        let members = vec![
            ("alice".to_string(), alice.public().to_bytes()),
            ("bob".to_string(), bob.public().to_bytes()),
        ];
        let team_key = v.create_team("eng", &members).expect("create team");

        let pt = payload();
        let id = v
            .seal_shared_credential("eng", &team_key, "team-shared", "claude", &pt)
            .expect("seal shared");

        // Both members can open through the facade.
        let state = v.read_team("eng").expect("read team");
        let alice_tk = state.unwrap_team_key(&alice).expect("alice key");
        assert_eq!(
            v.open_shared_object(&id, &alice_tk).expect("alice opens"),
            pt
        );

        // Lazy removal of bob: surfaces the upstream-rotation requirement and
        // marks the secret must-rotate; the team epoch bumps on disk.
        let outcome = v.remove_team_member("eng", &team_key, "bob", false).expect("remove bob");
        assert!(
            outcome.requires_upstream_rotation,
            "removal must flag upstream rotation"
        );
        assert!(!outcome.eager_rewrap, "lazy path");
        assert_eq!(outcome.affected_secrets, vec![id.clone()]);
        assert_eq!(outcome.secrets_to_rotate_upstream, vec![id.clone()]);
        assert_eq!(outcome.new_epoch, 2);

        let state2 = v.read_team("eng").expect("read team after removal");
        assert_eq!(state2.epoch, 2);
        assert!(!state2.contains("bob"));
        let obj = v.read_shared_object(&id).expect("read shared").expect("present");
        assert!(obj.must_rotate, "lazy removal marks the secret must-rotate");
        assert_eq!(obj.team_key_epoch, 1, "not yet rewrapped (lazy)");

        // Alice can still get the new key and lazily rewrap, then open.
        let new_tk = state2.unwrap_team_key(&alice).expect("alice new key");
        let did = v.lazy_rewrap_shared_object(&id, &team_key, &new_tk).expect("lazy rewrap");
        assert!(did);
        assert_eq!(
            v.open_shared_object(&id, &new_tk).expect("alice opens new"),
            pt
        );
    }

    /// verify_credential_share_rewraps_single_dek — sharing a `figma-pat` named
    /// **service** credential to a team seals it as a shared object whose single
    /// per-secret DEK is wrapped once to the Team Key (read granted to every
    /// member); membership churn re-wraps exactly that ONE DEK forward to the new
    /// Team Key **without decrypting the payload**, per the existing team model.
    /// No new crypto.
    #[test]
    fn verify_credential_share_rewraps_single_dek() {
        use crate::vault::Vault;

        // A figma-pat is a `bearer_token`; its sealed payload carries the token
        // that must never appear in cleartext on disk.
        let token = "figd_TEAM-figma-pat-SHARED-secret-xyz789";
        let payload = serde_json::to_vec(&serde_json::json!({
            "name": "figma-pat",
            "service": "figma",
            "kind": crate::object::ServiceCredentialKind::BearerToken.as_str(),
            "token": token,
        }))
        .expect("payload serializes");

        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials");
        let mut v = Vault::open(&creds);
        v.create("svc-share-passphrase").expect("create vault");

        // A three-member team so a removal can rotate + still keep two members.
        let alice = RecipientKeypair::generate();
        let bob = RecipientKeypair::generate();
        let carol = RecipientKeypair::generate();
        let members = vec![
            ("alice".to_string(), alice.public().to_bytes()),
            ("bob".to_string(), bob.public().to_bytes()),
            ("carol".to_string(), carol.public().to_bytes()),
        ];
        let team_key = v.create_team("eng", &members).expect("create team");

        // SHARE the service credential to the team: exactly ONE DEK is wrapped to
        // the Team Key. The object id is the service namespace (svc/…), not an
        // agent-login acct/… id.
        let id = v
            .seal_shared_service_credential("figma-pat", "figma", "eng", &team_key, &payload)
            .expect("share service credential");
        assert_eq!(id, crate::object::svc_object_id("figma-pat", "figma"));

        let shared = v.read_shared_object(&id).expect("read shared").expect("present");
        assert_eq!(shared.team_key_epoch, 1);
        assert!(
            !shared.wrapped_dek.is_empty(),
            "exactly one DEK wrapped to the Team Key"
        );
        assert!(!shared.must_rotate);
        // The stored object holds only ciphertext — never the plaintext token.
        let serialized = serde_json::to_vec(&shared).expect("serialize");
        assert!(
            !contains_subslice(&serialized, token.as_bytes()),
            "shared service object must not contain the plaintext token"
        );

        // READ IS GRANTED TO MEMBERS: both current members open byte-identically.
        let state = v.read_team("eng").expect("read team");
        for (name, kp) in [("alice", &alice), ("bob", &bob)] {
            let tk = state.unwrap_team_key(kp).expect("member unwraps team key");
            assert_eq!(
                v.open_shared_object(&id, &tk).unwrap_or_else(|e| panic!("{name} opens: {e:?}")),
                payload,
                "{name} round-trip is byte-identical"
            );
        }

        // Capture the sealed payload before the rewrap: a single-DEK rewrap must
        // leave the encrypted payload byte-for-byte unchanged (no decrypt).
        let sealed_before = shared.sealed_secret.clone();

        // MEMBERSHIP CHURN: remove carol (eager). This rotates the Team Key and
        // re-wraps exactly the ONE shared object's DEK forward — the affected set
        // is precisely this one secret.
        let outcome = v.remove_team_member("eng", &team_key, "carol", true).expect("remove carol");
        assert!(outcome.eager_rewrap);
        assert!(outcome.requires_upstream_rotation);
        assert_eq!(
            outcome.affected_secrets,
            vec![id.clone()],
            "exactly one DEK (this shared secret) was re-wrapped to the team"
        );

        let after = v.read_shared_object(&id).expect("read shared").expect("present");
        assert_eq!(
            after.team_key_epoch, 2,
            "object advanced to the rotated epoch"
        );
        assert!(!after.must_rotate, "eager rewrap clears must-rotate");
        assert_eq!(
            after.sealed_secret, sealed_before,
            "the single-DEK rewrap must NOT touch the sealed payload (no decryption)"
        );

        // Remaining members still read via the new Team Key; carol is gone.
        let state2 = v.read_team("eng").expect("read team after removal");
        assert!(!state2.contains("carol"));
        for (name, kp) in [("alice", &alice), ("bob", &bob)] {
            let tk = state2.unwrap_team_key(kp).expect("member unwraps new team key");
            assert_eq!(
                v.open_shared_object(&id, &tk)
                    .unwrap_or_else(|e| panic!("{name} reopens: {e:?}")),
                payload,
                "{name} reads via the rotated Team Key"
            );
        }
    }

    /// Team ids become directory names under vault/teams/ and must not be able to
    /// escape that tree through dot segments.
    #[test]
    fn test_vault_rejects_dot_segment_team_id_before_writing() {
        use crate::vault::Vault;

        let log_path = write_test_log(
            "test_vault_rejects_dot_segment_team_id_before_writing",
            "Testing dot-segment team id rejection\n",
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials");
        let mut v = Vault::open(&creds);

        let alice = RecipientKeypair::generate();
        let members = vec![("alice".to_string(), alice.public().to_bytes())];
        let result = v.create_team("..", &members);

        assert!(
            matches!(result, Err(VaultError::Malformed(message)) if message.contains("team id")),
            "dot-segment team id must be rejected before filesystem writes, got {result:?}"
        );
        assert!(
            !creds.join("vault").join("team.json").exists(),
            "team id '..' must not write vault/team.json outside vault/teams/"
        );
        std::fs::write(&log_path, "Dot-segment team id rejection completed\n")
            .expect("write test log");
    }

    /// Team ids that sanitize to another team's directory must not read that
    /// team's state.
    #[test]
    fn test_read_team_rejects_sanitized_id_collision() {
        use crate::vault::Vault;

        let log_path = write_test_log(
            "test_read_team_rejects_sanitized_id_collision",
            "Testing sanitized team id collision rejection\n",
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials");
        let mut v = Vault::open(&creds);

        let alice = RecipientKeypair::generate();
        let members = vec![("alice".to_string(), alice.public().to_bytes())];
        v.create_team("eng_prod", &members).expect("create team");

        let result = v.read_team("eng/prod");
        assert!(
            matches!(result, Err(VaultError::Malformed(message)) if message.contains("team id")),
            "non-canonical team id must not resolve to eng_prod state, got {result:?}"
        );
        std::fs::write(
            &log_path,
            "Sanitized team id collision rejection completed\n",
        )
        .expect("write test log");
    }

    /// Vault-facade coverage: the eager/"panic" path rewraps every shared secret
    /// immediately (no must-rotate left), without decrypting payloads.
    #[test]
    fn test_vault_facade_eager_panic_rewrap() {
        use crate::vault::Vault;

        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials");
        let mut v = Vault::open(&creds);
        v.create("eager-passphrase").expect("create vault");

        let alice = RecipientKeypair::generate();
        let bob = RecipientKeypair::generate();
        let members = vec![
            ("alice".to_string(), alice.public().to_bytes()),
            ("bob".to_string(), bob.public().to_bytes()),
        ];
        let team_key = v.create_team("ops", &members).expect("create team");

        let pt = payload();
        let id = v
            .seal_shared_credential("ops", &team_key, "team-shared", "claude", &pt)
            .expect("seal");
        let sealed_before =
            v.read_shared_object(&id).expect("read").expect("present").sealed_secret;

        let outcome = v.remove_team_member("ops", &team_key, "bob", true).expect("eager remove");
        assert!(outcome.eager_rewrap);
        assert!(outcome.requires_upstream_rotation);

        let obj = v.read_shared_object(&id).expect("read").expect("present");
        assert!(
            !obj.must_rotate,
            "eager path leaves nothing marked must-rotate"
        );
        assert_eq!(obj.team_key_epoch, 2, "object rewrapped to the new epoch");
        assert_eq!(
            obj.sealed_secret, sealed_before,
            "payload ciphertext untouched by rewrap"
        );

        // Alice opens via the new key directly (already rewrapped).
        let state = v.read_team("ops").expect("team");
        let new_tk = state.unwrap_team_key(&alice).expect("alice new key");
        assert_eq!(v.open_shared_object(&id, &new_tk).expect("open"), pt);
    }

    /// test_shared_credential_provenance_required — a member REJECTS a
    /// shared-credential update that lacks a valid refresher signature, whether
    /// the signature is entirely missing or tampered. Proves the member-side gate
    /// requires a present, well-formed, authorized signature before trusting a
    /// version, and that a tampered ciphertext/version/timestamp/signature all
    /// fail.
    #[test]
    fn test_shared_credential_provenance_required() {
        let alice = RecipientKeypair::generate();
        let bob = RecipientKeypair::generate();
        let members = vec![
            ("alice".to_string(), alice.public().to_bytes()),
            ("bob".to_string(), bob.public().to_bytes()),
        ];
        let (mut state, team_key) = TeamState::create("eng", &members).expect("create team");

        // Alice is the authorized refresher, identified by her Ed25519 key.
        let alice_signer = ProvenanceSigner::generate();
        state
            .set_default_refresher("alice", alice_signer.verifying_key().to_bytes())
            .expect("designate refresher");

        let pt = payload();
        let id = crate::object::object_id("team-shared", "claude");

        // (1) A correctly SIGNED version verifies and opens for a member (Bob).
        let signed = SharedObject::seal_signed(
            id.clone(),
            "eng",
            &team_key,
            &pt,
            "alice",
            &alice_signer,
            1,
            1_750_000_000,
        )
        .expect("seal signed");
        signed.verify_provenance(&state).expect("valid signature verifies");
        let bob_tk = state.unwrap_team_key(&bob).expect("bob team key");
        assert_eq!(
            signed.open_verified(&state, &bob_tk).expect("bob opens verified"),
            pt
        );

        // (2) MISSING provenance: the legacy unsigned seal path is rejected by a
        // member. The DEK still opens (it is a structurally valid shared object),
        // but the member-side gate refuses it BEFORE trusting the version.
        let unsigned =
            SharedObject::seal(id.clone(), "eng", &team_key, &pt).expect("seal unsigned");
        assert!(unsigned.provenance.is_none());
        assert!(
            matches!(
                unsigned.verify_provenance(&state),
                Err(VaultError::MissingProvenance(_))
            ),
            "a member must reject an unsigned shared version"
        );
        assert!(
            matches!(
                unsigned.open_verified(&state, &bob_tk),
                Err(VaultError::MissingProvenance(_))
            ),
            "open_verified must refuse to decrypt an unsigned version"
        );

        // (3) TAMPERED ciphertext: take the valid signed object but mutate the
        // sealed payload after signing. The signature no longer covers these
        // bytes, so verification fails (and we never reach a decrypt).
        let mut tampered_ct = signed.clone();
        tampered_ct.sealed_secret[0] ^= 0x01;
        assert!(
            matches!(
                tampered_ct.verify_provenance(&state),
                Err(VaultError::ProvenanceVerification(_))
            ),
            "tampering the ciphertext invalidates the signature"
        );

        // (4) TAMPERED signature byte.
        let mut tampered_sig = signed.clone();
        if let Some(p) = tampered_sig.provenance.as_mut() {
            p.signature[0] ^= 0x01;
        }
        assert!(matches!(
            tampered_sig.verify_provenance(&state),
            Err(VaultError::ProvenanceVerification(_))
        ));

        // (5) TAMPERED committed version / timestamp (the signature commits to
        // the exact version + timestamp; changing either breaks it).
        let mut tampered_ver = signed.clone();
        if let Some(p) = tampered_ver.provenance.as_mut() {
            p.version += 1;
        }
        assert!(matches!(
            tampered_ver.verify_provenance(&state),
            Err(VaultError::ProvenanceVerification(_))
        ));
        let mut tampered_ts = signed.clone();
        if let Some(p) = tampered_ts.provenance.as_mut() {
            p.timestamp += 1;
        }
        assert!(matches!(
            tampered_ts.verify_provenance(&state),
            Err(VaultError::ProvenanceVerification(_))
        ));

        // (6) NO refresher designated: a team that designated no refresher has no
        // key to verify against, so even a signed version is refused (the member
        // cannot establish authority). Build a separate team without a refresher.
        let (no_ref_state, no_ref_key) =
            TeamState::create("eng2", &[("alice".to_string(), alice.public().to_bytes())])
                .expect("create team 2");
        let signed2 = SharedObject::seal_signed(
            crate::object::object_id("team-shared", "claude"),
            "eng2",
            &no_ref_key,
            &pt,
            "alice",
            &alice_signer,
            1,
            1_750_000_000,
        )
        .expect("seal signed 2");
        assert!(matches!(
            signed2.verify_provenance(&no_ref_state),
            Err(VaultError::NoRefresher(_))
        ));
    }

    /// test_non_refresher_write_rejected_cryptographically — an update SIGNED by a
    /// NON-authorized member is not accepted by member clients even if a malicious
    /// server relays it as the right version. This proves the guarantee is the
    /// CRYPTOGRAPHIC signature (verified against the authorized refresher's key),
    /// not merely an ACL: the non-refresher's signature is a perfectly valid
    /// Ed25519 signature, yet it fails because it is verified against alice's key.
    #[test]
    fn test_non_refresher_write_rejected_cryptographically() {
        let alice = RecipientKeypair::generate();
        let mallory = RecipientKeypair::generate();
        let members = vec![
            ("alice".to_string(), alice.public().to_bytes()),
            // Mallory is a *legitimate team member* (she can decrypt via the Team
            // Key) but is NOT the authorized refresher.
            ("mallory".to_string(), mallory.public().to_bytes()),
        ];
        let (mut state, team_key) = TeamState::create("eng", &members).expect("create team");

        // Alice is the sole authorized refresher.
        let alice_signer = ProvenanceSigner::generate();
        state
            .set_default_refresher("alice", alice_signer.verifying_key().to_bytes())
            .expect("designate alice");

        // Mallory has her own (valid) Ed25519 identity key.
        let mallory_signer = ProvenanceSigner::generate();
        assert_ne!(
            mallory_signer.verifying_key().to_bytes(),
            alice_signer.verifying_key().to_bytes()
        );

        let pt = payload();
        let id = crate::object::object_id("team-shared", "claude");

        // MALLORY forges a "refresh": she seals a version and signs it with HER
        // OWN key, even stamping alice's id in the signer_id field (as a malicious
        // relay might). The signature itself is a valid Ed25519 signature over the
        // tuple under Mallory's key.
        let malicious = SharedObject::seal_signed(
            id.clone(),
            "eng",
            &team_key,
            &pt,
            "alice", // lies about the signer id
            &mallory_signer,
            1,
            1_750_000_000,
        )
        .expect("mallory seals");

        // Sanity: Mallory's signature IS valid under Mallory's own key — so this
        // is not a broken/empty signature; the rejection is purely "wrong signer".
        let mallory_designation = crate::provenance::RefresherDesignation::new(
            "mallory",
            mallory_signer.verifying_key().to_bytes(),
        );
        malicious
            .provenance
            .as_ref()
            .expect("provenance present")
            .verify(
                &malicious.id,
                &malicious.sealed_secret,
                &mallory_designation,
            )
            .expect("mallory's sig is valid under mallory's own key");

        // CRYPTOGRAPHIC REJECTION: the member verifies against the AUTHORIZED
        // refresher (alice). Mallory's signature does not verify against alice's
        // key, so the member rejects the version — even though the server relayed
        // it claiming signer_id = "alice". This is the signature, not an ACL.
        assert!(
            matches!(
                malicious.verify_provenance(&state),
                Err(VaultError::ProvenanceVerification(_))
            ),
            "a non-refresher's write must fail cryptographic verification against the authorized key"
        );

        // And the verified-open path likewise refuses to decrypt it for a member.
        let alice_tk = state.unwrap_team_key(&alice).expect("alice team key");
        assert!(matches!(
            malicious.open_verified(&state, &alice_tk),
            Err(VaultError::ProvenanceVerification(_))
        ));

        // Whereas a genuine refresh signed by ALICE (the authorized key) is
        // accepted — confirming the gate is specific to the authorized key, not a
        // blanket rejection.
        let genuine = SharedObject::seal_signed(
            id.clone(),
            "eng",
            &team_key,
            &pt,
            "alice",
            &alice_signer,
            1,
            1_750_000_000,
        )
        .expect("alice seals");
        assert_eq!(
            genuine.open_verified(&state, &alice_tk).expect("alice's signed version opens"),
            pt
        );
    }

    /// test_remote_operator_without_refresher_role_blocked — the M9 remote-refresh
    /// permission guarantee. The remote path runs the refresh adapter on an
    /// executor driven by some *operator*; only the credential's **authorized
    /// refresher** may produce a version members accept. This proves that a
    /// remote-desktop operator who is NOT the authorized refresher cannot mint an
    /// accepted credential, even though they can drive the executor's browser and
    /// produce a structurally valid signed shared object.
    ///
    /// Concretely: the executor signs the refreshed credential with the operator's
    /// (non-refresher) Ed25519 identity. Member clients verify against the team's
    /// published *authorized refresher* key, so the operator's version is rejected
    /// by the same M7 [`SharedObject::verify_provenance`] gate the local path uses
    /// — the guarantee is the signature the server cannot forge, NOT a server ACL.
    #[test]
    fn test_remote_operator_without_refresher_role_blocked() {
        // Team of two members. Alice is the designated authorized refresher; the
        // remote-desktop operator is a *legitimate member* (can decrypt via the
        // Team Key) but is NOT authorized to write/refresh.
        let alice = RecipientKeypair::generate();
        let operator = RecipientKeypair::generate();
        let members = vec![
            ("alice".to_string(), alice.public().to_bytes()),
            ("operator".to_string(), operator.public().to_bytes()),
        ];
        let (mut state, team_key) = TeamState::create("eng", &members).expect("create team");

        // Alice's published Ed25519 key is the authorized-refresher designation.
        let alice_signer = ProvenanceSigner::generate();
        state
            .set_default_refresher("alice", alice_signer.verifying_key().to_bytes())
            .expect("designate alice as authorized refresher");

        // The operator has their own valid Ed25519 identity (their device's key).
        let operator_signer = ProvenanceSigner::generate();
        assert_ne!(
            operator_signer.verifying_key().to_bytes(),
            alice_signer.verifying_key().to_bytes(),
            "operator's key differs from the authorized refresher's"
        );

        let pt = payload();
        let id = crate::object::object_id("team-shared", "claude");

        // REMOTE REFRESH BY A NON-REFRESHER: the operator drives the executor,
        // the executor mints a fresh credential, and it is signed with the
        // operator's key (this is what the remote path's reseal would do on a
        // host whose vault identity is the operator, not the refresher). The
        // operator even stamps "alice" in the signer_id, as a malicious relay
        // might claim — verification ignores that claim and checks the key.
        let operator_version = SharedObject::seal_signed(
            id.clone(),
            "eng",
            &team_key,
            &pt,
            "alice", // claimed signer id — not trusted by verification
            &operator_signer,
            1,
            1_750_000_000,
        )
        .expect("operator seals a version on the executor");

        // The operator's signature IS a valid Ed25519 signature under their own
        // key (so this is genuinely "wrong signer", not a broken signature).
        let operator_designation = crate::provenance::RefresherDesignation::new(
            "operator",
            operator_signer.verifying_key().to_bytes(),
        );
        operator_version
            .provenance
            .as_ref()
            .expect("provenance present")
            .verify(
                &operator_version.id,
                &operator_version.sealed_secret,
                &operator_designation,
            )
            .expect("operator's signature is valid under the operator's own key");

        // CRYPTOGRAPHIC BLOCK: member clients verify against the AUTHORIZED
        // refresher (alice). The operator's version fails the provenance gate,
        // so members will NOT accept it — the remote operator could not mint an
        // accepted credential.
        assert!(
            matches!(
                operator_version.verify_provenance(&state),
                Err(VaultError::ProvenanceVerification(_))
            ),
            "a non-refresher remote operator's signed version must be rejected by members"
        );

        // The verified-open path likewise refuses to decrypt it for any member.
        let alice_tk = state.unwrap_team_key(&alice).expect("alice team key");
        let operator_tk = state.unwrap_team_key(&operator).expect("operator team key");
        assert!(matches!(
            operator_version.open_verified(&state, &alice_tk),
            Err(VaultError::ProvenanceVerification(_))
        ));
        assert!(matches!(
            operator_version.open_verified(&state, &operator_tk),
            Err(VaultError::ProvenanceVerification(_))
        ));

        // Contrast: when the SAME remote refresh is signed by the AUTHORIZED
        // refresher (alice's key — i.e. the executor's vault identity IS the
        // refresher), members accept it. This confirms the block is specific to
        // the authorized key, not a blanket rejection of remote-minted versions.
        let authorized_version = SharedObject::seal_signed(
            id.clone(),
            "eng",
            &team_key,
            &pt,
            "alice",
            &alice_signer,
            2,
            1_750_000_100,
        )
        .expect("authorized refresher seals on the executor");
        assert_eq!(
            authorized_version
                .open_verified(&state, &operator_tk)
                .expect("a member opens the authorized refresher's remote version"),
            pt,
            "members accept a remote version signed by the authorized refresher"
        );
    }
}
