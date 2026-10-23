// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The macOS Keychain and trust-settings calls behind the proxy CA key
//! custody and trust (`specs/Remote-LLM-Proxy-Trust.md` § CA trust and key
//! custody, RLP-AREQ2 and RLP-AREQ3).
//!
//! This crate is the only place those calls are made, and it is kept thin on
//! purpose: every caller reaches it through its own trait (the proxy CA key
//! store of `llm-api-proxy`, the system-trust probe of `ah`), and the
//! cross-platform tests use fakes of those traits. What it adds over
//! `security-framework` is:
//!
//! - **A generic password with a trusted-application access list.** The
//!   chat-history master key is a generic password created through
//!   `keyring_core`, whose access list trusts the application that created
//!   it. A proxy CA key is used by two binaries (`ah`, which creates and
//!   migrates it, and `llm-api-proxy`, which signs with it), so the item is
//!   created with an explicit access list of both
//!   ([`SecAccessCreate`](https://developer.apple.com/documentation/security/1393522-secaccesscreate),
//!   [`SecKeychainItemCreateFromContent`](https://developer.apple.com/documentation/security/1401059-seckeychainitemcreatefromcontent)).
//!   Any other binary that asks gets a visible prompt.
//! - **Reading that access list back** ([`Keychain::generic_password_access`]),
//!   so `ah health` can tell an item another build created, or one any
//!   application may read, from a correct one.
//! - **A Keychain at a path** ([`Keychain::create_unlocked`]), so the tests
//!   run against a throwaway keychain and never against the login keychain.
//! - **The SSL trust setting of a certificate** in the user or admin trust
//!   domain ([`ssl_trust`]), read only; the trust is changed by the `security`
//!   tool under administrator rights, never by this crate.
//!
//! Secret bytes are returned in [`zeroize::Zeroizing`] buffers and never
//! formatted into an error.

use std::path::PathBuf;

/// `errSecItemNotFound`.
pub const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
/// `errSecDuplicateItem`.
pub const ERR_SEC_DUPLICATE_ITEM: i32 = -25299;
/// `errSecInteractionNotAllowed`: the item needs the user's approval and the
/// process may not show a dialog (or the keychain is locked).
pub const ERR_SEC_INTERACTION_NOT_ALLOWED: i32 = -25308;
/// `errSecAuthFailed`: the user refused, or the keychain would not release
/// the item to this binary.
pub const ERR_SEC_AUTH_FAILED: i32 = -25293;
/// `userCanceledErr`: the user cancelled the dialog.
pub const ERR_USER_CANCELED: i32 = -128;
/// `errSecNoTrustSettings`: the domain holds no trust settings at all.
pub const ERR_SEC_NO_TRUST_SETTINGS: i32 = -25263;

/// A Keychain operation failed.
#[derive(Debug, thiserror::Error)]
pub enum KeychainError {
    /// An item with this service and account already exists.
    #[error("the Keychain already holds an item for this service and account")]
    Duplicate,
    /// The Keychain would not release or change the item without the user's
    /// approval, and none was given (no dialog was allowed, the dialog was
    /// refused, or the keychain is locked).
    #[error(
        "the Keychain did not grant this binary access ({operation}, OSStatus {status}): it is \
         not on the item's access list and no approval was given, or the keychain is locked"
    )]
    NotAuthorized {
        /// What was being done.
        operation: &'static str,
        /// The `OSStatus`.
        status: i32,
    },
    /// Any other failure.
    #[error("{operation} failed: {message} (OSStatus {status})")]
    Failed {
        /// What was being done.
        operation: &'static str,
        /// The `OSStatus`.
        status: i32,
        /// Apple's description of the status.
        message: String,
    },
    /// The request itself is unusable (a path with a NUL byte, an empty
    /// access list).
    #[error("{0}")]
    Invalid(String),
    /// This is not macOS.
    #[error("the macOS Keychain is not available on this platform")]
    Unsupported,
}

/// Which applications may read (decrypt) a Keychain item without a prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemAccess {
    /// Any application may read it: the access list does not restrict
    /// decryption at all.
    AnyApplication,
    /// Exactly these applications (by the path recorded in the access list;
    /// macOS matches them by code signature).
    TrustedApplications(Vec<PathBuf>),
}

/// A certificate's SSL trust setting in one trust domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SslTrust {
    /// Trusted as a root for SSL (`trustRoot` or `trustAsRoot`).
    Trusted,
    /// Explicitly distrusted.
    Denied,
    /// No SSL trust setting for this certificate in the domain.
    NotTrusted,
}

/// The trust-settings domain to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustDomain {
    /// The user's own trust settings (`security add-trusted-cert` without
    /// `-d`).
    User,
    /// The administrator's, system-wide trust settings (`-d`, which the
    /// installer and the repair command write).
    Admin,
}

#[cfg(target_os = "macos")]
mod imp;
#[cfg(target_os = "macos")]
pub use imp::{Keychain, ssl_trust, without_user_interaction};
