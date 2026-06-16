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
use ah_vault_crypto::SymmetricKey;
use ah_vault_crypto::envelope::{generate_dek, open_secret, seal_secret, unwrap_dek, wrap_dek};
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
        };
        Ok((state, team_key))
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
}

impl SharedObject {
    /// Seal `plaintext` into a new shared object under a team's Team Key: a fresh
    /// DEK seals the secret, and the DEK is wrapped to the Team Key. The object
    /// is tagged with the team id and the Team Key's epoch.
    pub fn seal(id: String, team_id: &str, team_key: &TeamKey, plaintext: &[u8]) -> Result<Self> {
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
        })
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
}
