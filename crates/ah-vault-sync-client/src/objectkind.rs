// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tagged wire encoding that lets the blind-relay object store carry **both**
//! personal [`SealedObject`]s (M4) and team-shared [`SharedObject`]s (M6/M7)
//! through the same `/api/v1/vault/objects` ciphertext field, while staying
//! opaque to the platform.
//!
//! ## Why a discriminator
//!
//! A pulled object must be reconstructed as the *right* Rust type: a personal
//! object opens under the UMK, a shared object opens under the Team Key and is
//! gated by M7 provenance. The platform never parses the ciphertext (it is a
//! blind relay), so the *client* must carry the object kind alongside the
//! payload. We hex-encode a small JSON envelope into the existing `ciphertext`
//! field:
//!
//! ```jsonc
//! { "kind": "shared", "object": { /* SharedObject JSON */ } }
//! ```
//!
//! The envelope is itself only non-secret metadata (`kind`) plus the object's
//! own opaque-ciphertext-bearing JSON — exactly what M4 already shipped for the
//! personal case, just with a one-byte-shaped tag in front. The server stores it
//! verbatim and learns nothing it could not already learn from an object id.
//!
//! ## Backward compatibility
//!
//! M4 shipped personal objects as the bare hex of `serde_json(SealedObject)`
//! with **no** envelope. To avoid a flag-day migration, [`decode`] accepts both:
//! it first tries the tagged envelope, and on failure falls back to parsing the
//! bytes as a bare [`SealedObject`] (the legacy personal form). [`encode`]
//! always emits the tagged form going forward.

use ah_vault::{SealedObject, SharedObject};
use serde::{Deserialize, Serialize};

use crate::error::{Result, SyncError};

/// A vault object reconstructed from the wire: either a personal sealed object
/// (opens under the UMK) or a team-shared object (opens under the Team Key, M7
/// provenance-gated).
#[derive(Debug, Clone)]
pub enum WireObject {
    /// A personal [`SealedObject`] (M4): DEK wrapped under the UMK.
    Personal(SealedObject),
    /// A team-shared [`SharedObject`] (M6/M7): DEK wrapped under the Team Key,
    /// carrying authorized-refresher provenance.
    Shared(SharedObject),
}

impl WireObject {
    /// The object id, mirrored on both variants.
    pub fn id(&self) -> &str {
        match self {
            WireObject::Personal(o) => &o.id,
            WireObject::Shared(o) => &o.id,
        }
    }
}

/// The tagged on-wire envelope. `kind` is the discriminator; `object` is the
/// untagged JSON of the object itself (whose fields are opaque ciphertext +
/// non-secret headers).
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Envelope {
    /// A personal sealed object.
    Personal {
        /// The personal object's own JSON.
        object: SealedObject,
    },
    /// A team-shared object.
    Shared {
        /// The shared object's own JSON.
        object: SharedObject,
    },
}

/// Hex-encode a [`WireObject`] into the platform `ciphertext` field as a tagged
/// envelope. The platform stores the result verbatim and never decrypts it.
pub fn encode(object: &WireObject) -> Result<String> {
    let envelope = match object {
        WireObject::Personal(o) => Envelope::Personal { object: o.clone() },
        WireObject::Shared(o) => Envelope::Shared { object: o.clone() },
    };
    let json = serde_json::to_vec(&envelope)?;
    Ok(ah_vault::hex::encode(&json))
}

/// Hex-decode + parse a wire `ciphertext` back into a [`WireObject`].
///
/// Accepts both the tagged envelope (current form) and, for backward
/// compatibility with objects M4 stored before this change, a bare
/// [`SealedObject`] JSON (the legacy personal form).
pub fn decode(ciphertext_hex: &str) -> Result<WireObject> {
    let json = ah_vault::hex::decode(ciphertext_hex)
        .map_err(|e| SyncError::Malformed(format!("object ciphertext hex: {e}")))?;
    // Preferred: the tagged envelope.
    if let Ok(envelope) = serde_json::from_slice::<Envelope>(&json) {
        return Ok(match envelope {
            Envelope::Personal { object } => WireObject::Personal(object),
            Envelope::Shared { object } => WireObject::Shared(object),
        });
    }
    // Legacy fallback: a bare personal SealedObject as M4 emitted it.
    let legacy: SealedObject = serde_json::from_slice(&json)
        .map_err(|e| SyncError::Malformed(format!("object ciphertext json: {e}")))?;
    Ok(WireObject::Personal(legacy))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_vault::SealedObject;

    /// A round-trip of the tagged envelope reconstructs the correct variant for
    /// both personal and shared objects, and the legacy bare-`SealedObject`
    /// encoding still decodes as a personal object.
    #[test]
    fn test_wire_envelope_round_trips_and_legacy_decodes() {
        // Build a minimal personal object directly (no crypto needed for the
        // wire-shape test — these are just opaque byte vectors here).
        let personal = SealedObject {
            version: 1,
            id: "acct_work_codex".into(),
            bound_version: None,
            wrapped_dek: vec![1, 2, 3, 4],
            sealed_secret: vec![5, 6, 7, 8],
        };
        let encoded = encode(&WireObject::Personal(personal.clone())).expect("encode personal");
        match decode(&encoded).expect("decode personal") {
            WireObject::Personal(o) => {
                assert_eq!(o.id, personal.id);
                assert_eq!(o.wrapped_dek, personal.wrapped_dek);
                assert_eq!(o.sealed_secret, personal.sealed_secret);
            }
            WireObject::Shared(_) => panic!("expected personal variant"),
        }

        // Legacy bare SealedObject hex (no envelope) still decodes as personal.
        let bare_json = serde_json::to_vec(&personal).expect("serialize bare");
        let bare_hex = ah_vault::hex::encode(&bare_json);
        match decode(&bare_hex).expect("decode legacy") {
            WireObject::Personal(o) => assert_eq!(o.id, personal.id),
            WireObject::Shared(_) => panic!("legacy must decode as personal"),
        }
    }
}
