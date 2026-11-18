// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hosted person credential (`specs/Interactive-Login-Requests.md`
//! APR-AREQ6, operator 2026-11-17): on a hosted (multi-tenant) deployment the
//! person confirms that it is them deciding an approval request, driving its
//! surface or granting the payment capability with a WebAuthn passkey
//! assertion with user verification (<https://www.w3.org/TR/webauthn-3/>).
//!
//! The ceremonies, in order:
//!
//! 1. `POST /api/v1/person-passkeys/registration/options`, then
//!    `navigator.credentials.create()` with the returned `publicKey`, then
//!    `POST /api/v1/person-passkeys/registration` with the credential.
//! 2. `POST /api/v1/person-passkeys/assertion/options` naming what is
//!    confirmed (an approval request, granting the payment capability, or
//!    registering another passkey), then `navigator.credentials.get()` with
//!    the returned `publicKey`, then `POST /api/v1/person-passkeys/assertion`
//!    with the credential. The server then holds a confirmation for that act,
//!    bound to the caller's credential, which the act's route accepts.
//!
//! Binary WebAuthn fields travel base64url-encoded without padding, as in
//! `PublicKeyCredential.toJSON()`
//! (<https://www.w3.org/TR/webauthn-3/#dom-publickeycredential-tojson>). Wire
//! spellings are camelCase.

use serde::{Deserialize, Serialize};

/// What a passkey assertion confirms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum PersonPasskeyPurpose {
    /// Deciding an approval request, opening its surface, its heartbeat and
    /// its remote view (`requestId` names the request).
    ApprovalRequest,
    /// Granting a session the payment capability, or making it a workspace
    /// default; each grant needs an assertion of its own.
    PaymentCapability,
    /// Registering another passkey when the person already has one.
    PasskeyRegistration,
}

/// Response of the two options routes: the WebAuthn options to pass to
/// `navigator.credentials.create()` or `.get()` as `publicKey`
/// (`PublicKeyCredentialCreationOptionsJSON` or
/// `PublicKeyCredentialRequestOptionsJSON`), whose `challenge` the server
/// issued for this caller and this purpose, single use, for a few minutes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PersonPasskeyOptions {
    /// The options, as the WebAuthn JSON types spell them.
    #[cfg_attr(feature = "utoipa", schema(value_type = Object))]
    pub public_key: serde_json::Value,
    /// When the challenge stops being accepted (RFC 3339).
    pub expires_at: String,
}

/// The `response` of a registration (`AuthenticatorAttestationResponseJSON`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct PersonPasskeyAttestationResponse {
    /// `clientDataJSON`, base64url.
    #[serde(rename = "clientDataJSON")]
    pub client_data_json: String,
    /// The CBOR attestation object, base64url.
    #[serde(rename = "attestationObject")]
    pub attestation_object: String,
}

/// The credential a registration created (`RegistrationResponseJSON`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct PersonPasskeyAttestationCredential {
    /// The credential id, base64url.
    pub id: String,
    /// `public-key`.
    #[serde(rename = "type", default = "public_key_type")]
    pub credential_type: String,
    /// The authenticator's response.
    pub response: PersonPasskeyAttestationResponse,
}

/// Body of `POST /api/v1/person-passkeys/registration`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RegisterPersonPasskey {
    /// A name for the passkey in the person's list (at most 64 characters).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nickname: Option<String>,
    /// The credential `navigator.credentials.create()` returned.
    pub credential: PersonPasskeyAttestationCredential,
}

/// Response of `POST /api/v1/person-passkeys/registration`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PersonPasskeyRegistered {
    /// The credential id, base64url.
    pub credential_id: String,
    /// Its name.
    pub nickname: String,
}

/// Body of `POST /api/v1/person-passkeys/assertion/options`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PersonPasskeyAssertionOptionsRequest {
    /// What the assertion will confirm.
    pub purpose: PersonPasskeyPurpose,
    /// The approval request, for [`PersonPasskeyPurpose::ApprovalRequest`]
    /// (the challenge carries it); absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

/// The `response` of an assertion (`AuthenticatorAssertionResponseJSON`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct PersonPasskeyAssertionResponse {
    /// `clientDataJSON`, base64url.
    #[serde(rename = "clientDataJSON")]
    pub client_data_json: String,
    /// The authenticator data, base64url.
    #[serde(rename = "authenticatorData")]
    pub authenticator_data: String,
    /// The DER-encoded ECDSA signature, base64url.
    pub signature: String,
    /// The user handle, base64url, when the authenticator returned one.
    #[serde(
        rename = "userHandle",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub user_handle: Option<String>,
}

/// The credential an assertion used (`AuthenticationResponseJSON`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct PersonPasskeyAssertionCredential {
    /// The credential id, base64url.
    pub id: String,
    /// `public-key`.
    #[serde(rename = "type", default = "public_key_type")]
    pub credential_type: String,
    /// The authenticator's response.
    pub response: PersonPasskeyAssertionResponse,
}

/// Body of `POST /api/v1/person-passkeys/assertion`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct PersonPasskeyAssertion {
    /// The credential `navigator.credentials.get()` returned.
    pub credential: PersonPasskeyAssertionCredential,
}

/// Response of `POST /api/v1/person-passkeys/assertion`: the confirmation the
/// server now holds for the caller's credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PersonPasskeyConfirmation {
    /// What it confirms.
    pub purpose: PersonPasskeyPurpose,
    /// The approval request it is bound to, for
    /// [`PersonPasskeyPurpose::ApprovalRequest`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// When it lapses unused (RFC 3339).
    pub expires_at: String,
}

fn public_key_type() -> String {
    "public-key".to_string()
}
