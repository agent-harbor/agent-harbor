// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Muse Code's Meta credentials, as `ah credentials add muse` / `import muse`
//! store them and `ah muse` projects them (`specs/Credential-Automation.md`
//! CRED-AREQ14 and § Credential Kinds and Multi-Executor Sync Strategy;
//! `specs/3rd-Party-Agents/Muse.md` § Credentials).
//!
//! Muse's file credential backend (`TBH_CREDENTIAL_BACKEND=file`) keeps one
//! document, `${XDG_CONFIG_HOME:-$HOME/.config}/muse/auth.json`, mode `0600`:
//!
//! ```json
//! {"schema_version": 1, "providers": {"meta": { … }}}
//! ```
//!
//! The `meta` entry is one of two credentials (measured against Muse 1.4.15,
//! Muse.md § Credentials):
//!
//! - a **Meta API key**, `{"api_key": "…"}` (`muse auth set --api-key-stdin`):
//!   a static key, reusable on every device;
//! - a **Meta-account login** (`muse login`, an OIDC device grant followed by a
//!   key mint): `{"mechanism": "oauth", "obtained_via": …, "access_token",
//!   "refresh_token", "expires_at", "api_key", "api_base_url", "user_*",
//!   "subs_active"}`. Muse recognises it only with both `mechanism: "oauth"`
//!   and `obtained_via`; the `api_key` in it is minted per holder from the
//!   access token (`POST <mint>/muse-code/key`), and Muse 1.4.15 never presents
//!   the refresh token.
//!
//! An account stores the `meta` entry verbatim (Muse's own fields round-trip
//! unchanged), and a launch writes it back inside the same document
//! ([`auth_file_from_meta_entry`]). Whether the login may have more than one
//! holder is the provider table's decision
//! ([`crate::kind::RefreshTokenSemantics::of`]), not this module's.
//!
//! Nothing here formats a credential value: every error names a field or a
//! shape, never a value.

use serde_json::{Map, Value};

/// The `schema_version` of Muse's `auth.json` this release reads and writes.
/// Muse 1.4.15 reads any other version as "not logged in" (measured), so an
/// import refuses it instead of guessing at its layout.
pub const AUTH_FILE_SCHEMA_VERSION: u64 = 1;

/// The provider key Muse keeps its Meta credential under.
pub const META_PROVIDER: &str = "meta";

/// The `mechanism` value of a Meta-account login.
pub const OAUTH_MECHANISM: &str = "oauth";

/// The variable that selects Muse's credential backend. Agent Harbor launches
/// Muse with `file` so it reads the projected `auth.json` and never the
/// operator's Keychain or Secret Service login.
pub const CREDENTIAL_BACKEND_ENV: &str = "TBH_CREDENTIAL_BACKEND";

/// Which of Muse's two Meta credentials a stored `meta` entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MuseCredentialShape {
    /// A Meta API key: `{"api_key": …}` with no `mechanism`.
    ApiKey,
    /// A Meta-account login: `mechanism: "oauth"` with `obtained_via` and an
    /// access token.
    AccountLogin,
}

impl MuseCredentialShape {
    /// A short name for messages (`api-key`, `account-login`).
    pub fn name(self) -> &'static str {
        match self {
            Self::ApiKey => "api-key",
            Self::AccountLogin => "account-login",
        }
    }
}

/// Why an `auth.json` (or a stored entry) is not a Muse credential this
/// release accepts. No variant carries a value from the file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MuseAuthFileError {
    /// The document is not a JSON object.
    #[error("Muse's auth.json is not a JSON object")]
    NotAnObject,
    /// `schema_version` is missing, not a number, or not one this release
    /// reads.
    #[error(
        "Muse's auth.json has schema_version {found}; this release reads schema_version \
         {AUTH_FILE_SCHEMA_VERSION} only (a newer Muse may have changed the file's layout)"
    )]
    UnknownSchemaVersion {
        /// What the file holds, rendered without its value when it is not a
        /// number (`missing`, `not a number`).
        found: String,
    },
    /// `providers` is missing or is not an object.
    #[error("Muse's auth.json has no `providers` object")]
    NoProviders,
    /// `providers.meta` is absent: Muse is logged out, or keeps its login in
    /// another backend.
    #[error("Muse's auth.json holds no Meta credential (`providers.meta` is absent)")]
    NoMetaCredential,
    /// `providers.meta` is neither an API key nor a Meta-account login.
    #[error(
        "Muse's Meta credential has an unrecognised shape: expected an API key \
         (`api_key`) or a Meta-account login (`mechanism: \"oauth\"` with `obtained_via` and \
         `access_token`)"
    )]
    UnrecognisedShape,
}

/// A non-blank string at `key` of `object`.
fn present_string<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    object
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// The shape of `meta`, a stored Muse `meta` entry, or `None` when it is
/// neither of Muse's two credentials.
///
/// A Meta-account login carries a minted `api_key` too, so `mechanism` decides
/// first: an entry with `mechanism: "oauth"` is a login (when it has the
/// fields Muse needs to recognise it), never an API key; an entry with any
/// other `mechanism` is not recognised.
pub fn shape_of(meta: &Value) -> Option<MuseCredentialShape> {
    let object = meta.as_object()?;
    match object.get("mechanism") {
        Some(mechanism) => {
            let is_oauth = mechanism.as_str() == Some(OAUTH_MECHANISM);
            (is_oauth
                && present_string(object, "obtained_via").is_some()
                && present_string(object, "access_token").is_some())
            .then_some(MuseCredentialShape::AccountLogin)
        }
        None => present_string(object, "api_key").map(|_| MuseCredentialShape::ApiKey),
    }
}

/// Whether `payload`, a stored `muse` account, is a Meta-account login.
pub fn is_account_login(payload: &Value) -> bool {
    shape_of(payload) == Some(MuseCredentialShape::AccountLogin)
}

/// Whether `payload`, a stored `muse` account, is a Meta API key.
pub fn is_api_key(payload: &Value) -> bool {
    shape_of(payload) == Some(MuseCredentialShape::ApiKey)
}

/// The `providers.meta` entry of `file`, a parsed Muse `auth.json`, checked
/// to be a credential this release accepts.
///
/// # Errors
///
/// A [`MuseAuthFileError`] naming what is wrong; none quotes the file.
pub fn meta_entry_from_auth_file(file: &Value) -> Result<Value, MuseAuthFileError> {
    let object = file.as_object().ok_or(MuseAuthFileError::NotAnObject)?;
    match object.get("schema_version") {
        Some(Value::Number(number)) if number.as_u64() == Some(AUTH_FILE_SCHEMA_VERSION) => {}
        Some(Value::Number(number)) => {
            return Err(MuseAuthFileError::UnknownSchemaVersion {
                found: number.to_string(),
            });
        }
        Some(_) => {
            return Err(MuseAuthFileError::UnknownSchemaVersion {
                found: "that is not a number".to_string(),
            });
        }
        None => {
            return Err(MuseAuthFileError::UnknownSchemaVersion {
                found: "missing".to_string(),
            });
        }
    }
    let providers = object
        .get("providers")
        .and_then(Value::as_object)
        .ok_or(MuseAuthFileError::NoProviders)?;
    let meta = providers.get(META_PROVIDER).ok_or(MuseAuthFileError::NoMetaCredential)?;
    if shape_of(meta).is_none() {
        return Err(MuseAuthFileError::UnrecognisedShape);
    }
    Ok(meta.clone())
}

/// The `auth.json` document Muse's file backend reads, holding `meta` (a
/// stored `muse` account) as its Meta credential.
pub fn auth_file_from_meta_entry(meta: &Value) -> Value {
    let mut providers = Map::new();
    providers.insert(META_PROVIDER.to_string(), meta.clone());
    let mut file = Map::new();
    file.insert(
        "schema_version".to_string(),
        Value::from(AUTH_FILE_SCHEMA_VERSION),
    );
    file.insert("providers".to_string(), Value::Object(providers));
    Value::Object(file)
}

/// The stored payload of a Meta API key: the same `{"api_key": …}` entry
/// `muse auth set --api-key-stdin` writes.
pub fn api_key_payload(key: &str) -> Value {
    let mut entry = Map::new();
    entry.insert("api_key".to_string(), Value::String(key.to_string()));
    Value::Object(entry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn login() -> Value {
        json!({
            "mechanism": "oauth",
            "obtained_via": "device_code",
            "access_token": "at-unit",
            "refresh_token": "rt-unit",
            "expires_at": 1000,
        })
    }

    #[test]
    fn shapes_follow_what_muse_recognises() {
        assert_eq!(
            shape_of(&json!({"api_key": "k"})),
            Some(MuseCredentialShape::ApiKey)
        );
        assert_eq!(shape_of(&login()), Some(MuseCredentialShape::AccountLogin));
        // After a mint the login carries a minted `api_key`: still a login.
        let mut minted = login();
        minted["api_key"] = json!("minted");
        assert_eq!(shape_of(&minted), Some(MuseCredentialShape::AccountLogin));
        // Muse needs both `mechanism` and `obtained_via` (measured).
        let mut no_via = login();
        no_via.as_object_mut().unwrap().remove("obtained_via");
        assert_eq!(shape_of(&no_via), None);
        let mut no_mechanism = login();
        no_mechanism.as_object_mut().unwrap().remove("mechanism");
        assert_eq!(shape_of(&no_mechanism), None);
        assert_eq!(shape_of(&json!({"oauth": login()})), None);
        assert_eq!(shape_of(&json!({"api_key": "  "})), None);
        assert_eq!(
            shape_of(&json!({"mechanism": "other", "api_key": "k"})),
            None
        );
        assert_eq!(shape_of(&json!("k")), None);
    }

    #[test]
    fn the_auth_file_round_trips_its_meta_entry() {
        let file = auth_file_from_meta_entry(&login());
        assert_eq!(file["schema_version"], json!(1));
        assert_eq!(meta_entry_from_auth_file(&file), Ok(login()));
    }

    #[test]
    fn unknown_files_are_refused_without_quoting_them() {
        let secret = "secret-value-never-quoted";
        let cases = [
            (json!([secret]), MuseAuthFileError::NotAnObject),
            (
                json!({"schema_version": 2, "providers": {"meta": {"api_key": secret}}}),
                MuseAuthFileError::UnknownSchemaVersion {
                    found: "2".to_string(),
                },
            ),
            (
                json!({"schema_version": secret, "providers": {}}),
                MuseAuthFileError::UnknownSchemaVersion {
                    found: "that is not a number".to_string(),
                },
            ),
            (
                json!({"providers": {"meta": {"api_key": secret}}}),
                MuseAuthFileError::UnknownSchemaVersion {
                    found: "missing".to_string(),
                },
            ),
            (json!({"schema_version": 1}), MuseAuthFileError::NoProviders),
            (
                json!({"schema_version": 1, "providers": {}}),
                MuseAuthFileError::NoMetaCredential,
            ),
            (
                json!({"schema_version": 1, "providers": {"meta": {"token": secret}}}),
                MuseAuthFileError::UnrecognisedShape,
            ),
        ];
        for (file, expected) in cases {
            let error = meta_entry_from_auth_file(&file).expect_err("refused");
            assert_eq!(error, expected);
            assert!(!error.to_string().contains(secret), "{error}");
        }
    }

    #[test]
    fn the_api_key_payload_is_muses_own_entry() {
        assert_eq!(api_key_payload("k"), json!({"api_key": "k"}));
        assert!(is_api_key(&api_key_payload("k")));
        assert!(!is_account_login(&api_key_payload("k")));
    }
}
