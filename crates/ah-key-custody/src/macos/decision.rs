// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The macOS decision key store (`specs/Interactive-Login-Requests.md`
//! APR-AREQ12, piece 2; provisional manager decision, Note 1219).
//!
//! An approval front-end's decision key is a P-256 key created in the Secure
//! Enclave, with access control `PrivateKeyUsage | UserPresence` and
//! `WhenUnlockedThisDeviceOnly`: the enclave signs only after Touch ID or the
//! login password, every time, and never releases the private half.
//!
//! The key is not a keychain item: a binary without a
//! `keychain-access-groups` entitlement (the Nix-built `ah` is ad-hoc signed)
//! is refused one (`errSecMissingEntitlement`, measured on macOS 26.5). The
//! store keeps instead the enclave's wrapped key blob, the key's token object
//! id (`toid`, the attribute CryptoKit's Secure Enclave keys are built on), in
//! a `0600` file. The blob is usable only by this Mac's enclave and only under
//! the key's access control.
//!
//! The limits of this, recorded in the spec as an open question: any process
//! of the same user that can read the blob can ask for a signature over a
//! message of its own, with a prompt of its own wording. The person cannot be
//! bypassed (the enclave asks them every time) but can be misled about what
//! they approve, so `ah approvals` names the request, the front-end and the
//! action in the prompt. A signed `ah` with a keychain-access-groups
//! entitlement would keep the key as a keychain item only `ah` can use; this
//! store sits behind `ah-cli`'s `DecisionKeys` trait so that backend only
//! replaces it.

use std::ffi::c_void;
use std::path::{Path, PathBuf};

use core_foundation::base::{CFType, TCFType};
use core_foundation::data::CFData;
use core_foundation::string::CFString;
use core_foundation_sys::base::kCFAllocatorDefault;
use core_foundation_sys::dictionary::{
    CFDictionaryCreateMutable, CFDictionarySetValue, CFMutableDictionaryRef,
    kCFTypeDictionaryKeyCallBacks, kCFTypeDictionaryValueCallBacks,
};
use core_foundation_sys::error::CFErrorRef;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2_foundation::NSString;
use security_framework::access_control::{ProtectionMode, SecAccessControl};
use security_framework::key::{Algorithm, GenerateKeyOptions, KeyType, SecKey, Token};
use security_framework_sys::access_control::{
    kSecAccessControlPrivateKeyUsage, kSecAccessControlUserPresence,
};
use security_framework_sys::item::{
    kSecAttrKeyClass, kSecAttrKeyClassPrivate, kSecAttrKeySizeInBits, kSecAttrKeyType,
    kSecAttrKeyTypeECSECPrimeRandom, kSecAttrTokenID, kSecAttrTokenIDSecureEnclave,
    kSecUseAuthenticationContext,
};
use security_framework_sys::key::SecKeyCreateWithData;

#[link(name = "LocalAuthentication", kind = "framework")]
extern "C" {}

/// The token object id attribute: the enclave's wrapped key.
const TOKEN_OBJECT_ID: &str = "toid";

/// `LAErrorNotInteractive`: user interaction was required and not allowed.
const LA_ERROR_NOT_INTERACTIVE: isize = -1004;

/// Why the store did not do what was asked.
#[derive(Debug, thiserror::Error)]
pub enum MacKeyError {
    /// The name is not a plain front-end name.
    #[error("a front-end name needs 1..=64 ASCII letters, digits, '-', '_' or '.'")]
    Malformed,
    /// A key of that name exists.
    #[error("a decision key for front-end {0} exists already on this Mac")]
    Exists(String),
    /// No key of that name.
    #[error("no decision key for front-end {0} on this Mac")]
    NoKey(String),
    /// The Secure Enclave could not create or load the key.
    #[error("the Secure Enclave: {0}")]
    SecureEnclave(String),
    /// The enclave did not sign: the person was not confirmed.
    #[error("the Secure Enclave did not sign: user presence was not confirmed ({0})")]
    NotConfirmed(String),
    /// A key file could not be read or written.
    #[error("the decision key file: {0}")]
    Io(#[from] std::io::Error),
}

/// Whether signing may prompt the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interaction {
    /// Touch ID or the login password may be asked for.
    Allowed,
    /// No prompt: the enclave refuses whatever needs the person.
    NotAllowed,
}

/// What a stored key is, as the enclave reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyFacts {
    /// The key lives in the Secure Enclave.
    pub secure_enclave: bool,
    /// Its private half can be exported (never, for an enclave key).
    pub private_exportable: bool,
    /// Signing without the person is refused as "interaction required".
    pub requires_user_presence: bool,
}

/// The decision keys of this user, one wrapped-blob file per front-end name.
#[derive(Debug, Clone)]
pub struct MacDecisionKeys {
    dir: PathBuf,
}

impl MacDecisionKeys {
    /// Where `ah` keeps them: `~/Library/Application Support/agent-harbor/decision-keys`.
    pub fn default_dir() -> Option<PathBuf> {
        let home = std::env::var_os("HOME")?;
        Some(PathBuf::from(home).join("Library/Application Support/agent-harbor/decision-keys"))
    }

    /// A store in `dir`, created owner-only if missing. An existing `dir`
    /// that is looser than owner-only is refused, not tightened (APR-AREQ14,
    /// SEC-761).
    pub fn new(dir: &Path) -> Result<Self, MacKeyError> {
        crate::owner_only::create_dir(dir)?;
        Ok(Self {
            dir: dir.to_path_buf(),
        })
    }

    fn path(&self, name: &str) -> Result<PathBuf, MacKeyError> {
        if !crate::decision::is_plain_name(name) {
            return Err(MacKeyError::Malformed);
        }
        Ok(self.dir.join(format!("{name}.se")))
    }

    /// Create `name`'s key in the enclave: its public half, uncompressed SEC1.
    pub fn create(&self, name: &str) -> Result<Vec<u8>, MacKeyError> {
        let path = self.path(name)?;
        if path.exists() {
            return Err(MacKeyError::Exists(name.to_string()));
        }
        let access = SecAccessControl::create_with_protection(
            Some(ProtectionMode::AccessibleWhenUnlockedThisDeviceOnly),
            kSecAccessControlPrivateKeyUsage | kSecAccessControlUserPresence,
        )
        .map_err(|error| MacKeyError::SecureEnclave(format!("access control: {error}")))?;
        let mut options = GenerateKeyOptions::default();
        options
            .set_key_type(KeyType::ec_sec_prime_random())
            .set_size_in_bits(256)
            .set_token(Token::SecureEnclave)
            .set_access_control(access);
        let key = SecKey::new(&options)
            .map_err(|error| MacKeyError::SecureEnclave(format!("create the key: {error}")))?;
        let blob = token_object_id(&key)?;
        let public = public_half(&key)?;
        crate::decision::write_new(&self.dir, &path, &blob).map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                MacKeyError::Exists(name.to_string())
            } else {
                MacKeyError::Io(error)
            }
        })?;
        Ok(public)
    }

    /// `name`'s public half.
    pub fn public_key(&self, name: &str) -> Result<Vec<u8>, MacKeyError> {
        public_half(&self.load(name, None)?)
    }

    /// Sign `message` (ECDSA P-256, SHA-256; DER) with `name`'s key once the
    /// person has confirmed, shown `prompt`.
    pub fn sign(&self, name: &str, message: &[u8], prompt: &str) -> Result<Vec<u8>, MacKeyError> {
        self.sign_with(name, message, prompt, Interaction::Allowed)
    }

    /// [`Self::sign`], with or without a prompt allowed.
    pub fn sign_with(
        &self,
        name: &str,
        message: &[u8],
        prompt: &str,
        interaction: Interaction,
    ) -> Result<Vec<u8>, MacKeyError> {
        let context = la_context(prompt, interaction)?;
        let key = self.load(name, Some(&context))?;
        key.create_signature(Algorithm::ECDSASignatureMessageX962SHA256, message)
            .map_err(|error| MacKeyError::NotConfirmed(error.to_string()))
    }

    /// Delete `name`'s key; nothing to delete is not an error.
    pub fn delete(&self, name: &str) -> Result<(), MacKeyError> {
        match std::fs::remove_file(self.path(name)?) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// What `name`'s key is, as the enclave reports it, without prompting.
    pub fn inspect(&self, name: &str) -> Result<KeyFacts, MacKeyError> {
        let key = self.load(name, None)?;
        let token: Option<String> = key
            .attributes()
            .find(unsafe { kSecAttrTokenID }.cast::<c_void>())
            .map(|value| unsafe { CFType::wrap_under_get_rule(*value as _) })
            .and_then(|value| value.downcast::<CFString>())
            .map(|value| value.to_string());
        let quiet = la_context("inspect", Interaction::NotAllowed)?;
        let gated = match self
            .load(name, Some(&quiet))?
            .create_signature(Algorithm::ECDSASignatureMessageX962SHA256, b"inspect")
        {
            Ok(_) => false,
            Err(error) => error.code() == LA_ERROR_NOT_INTERACTIVE,
        };
        Ok(KeyFacts {
            secure_enclave: token.as_deref() == Some("com.apple.setoken"),
            private_exportable: key.external_representation().is_some(),
            requires_user_presence: gated,
        })
    }

    /// The key of `name`, rebuilt from its wrapped blob, with `context` as
    /// its authentication context when given.
    fn load(
        &self,
        name: &str,
        context: Option<&Retained<AnyObject>>,
    ) -> Result<SecKey, MacKeyError> {
        let path = self.path(name)?;
        let blob = match crate::owner_only::open(&path).and_then(|mut file| {
            use std::io::Read as _;
            let mut blob = Vec::new();
            file.read_to_end(&mut blob).map(|_| blob)
        }) {
            Ok(blob) => blob,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(MacKeyError::NoKey(name.to_string()));
            }
            Err(error) => return Err(error.into()),
        };
        let blob = CFData::from_buffer(&blob);
        let toid = CFString::new(TOKEN_OBJECT_ID);
        let size = core_foundation::number::CFNumber::from(256i32);
        // SAFETY: a CF dictionary with CF callbacks retains every key and
        // value it is given (an NSObject is a CF object), and every pointer
        // passed is alive for the call.
        unsafe {
            let attributes: CFMutableDictionaryRef = CFDictionaryCreateMutable(
                kCFAllocatorDefault,
                0,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            );
            let set = |key: *const c_void, value: *const c_void| {
                CFDictionarySetValue(attributes, key, value);
            };
            set(
                kSecAttrKeyType.cast(),
                kSecAttrKeyTypeECSECPrimeRandom.cast(),
            );
            set(kSecAttrKeySizeInBits.cast(), size.as_CFTypeRef());
            set(kSecAttrKeyClass.cast(), kSecAttrKeyClassPrivate.cast());
            set(kSecAttrTokenID.cast(), kSecAttrTokenIDSecureEnclave.cast());
            set(toid.as_CFTypeRef(), blob.as_CFTypeRef());
            if let Some(context) = context {
                set(
                    kSecUseAuthenticationContext.cast(),
                    Retained::as_ptr(context).cast(),
                );
            }
            let empty = CFData::from_buffer(&[]);
            let mut error: CFErrorRef = std::ptr::null_mut();
            let key = SecKeyCreateWithData(empty.as_concrete_TypeRef(), attributes, &mut error);
            core_foundation_sys::base::CFRelease(attributes.cast());
            if key.is_null() {
                let why = if error.is_null() {
                    "unknown error".to_string()
                } else {
                    core_foundation::error::CFError::wrap_under_create_rule(error).to_string()
                };
                return Err(MacKeyError::SecureEnclave(format!("load the key: {why}")));
            }
            Ok(SecKey::wrap_under_create_rule(key))
        }
    }
}

/// The key's wrapped blob, its token object id.
fn token_object_id(key: &SecKey) -> Result<Vec<u8>, MacKeyError> {
    let toid = CFString::new(TOKEN_OBJECT_ID);
    key.attributes()
        .find(toid.as_CFTypeRef())
        .map(|value| unsafe { CFType::wrap_under_get_rule(*value as _) })
        .and_then(|value| value.downcast::<CFData>())
        .map(|data| data.bytes().to_vec())
        .ok_or_else(|| {
            MacKeyError::SecureEnclave("the key has no token object id (not an enclave key)".into())
        })
}

/// The public half, uncompressed SEC1 (X9.63).
fn public_half(key: &SecKey) -> Result<Vec<u8>, MacKeyError> {
    key.public_key()
        .and_then(|public| public.external_representation())
        .map(|data| data.bytes().to_vec())
        .ok_or_else(|| MacKeyError::SecureEnclave("the key has no public half".into()))
}

/// An `LAContext` showing `prompt`, with interaction allowed or not.
fn la_context(prompt: &str, interaction: Interaction) -> Result<Retained<AnyObject>, MacKeyError> {
    let class = AnyClass::get(c"LAContext").ok_or_else(|| {
        MacKeyError::SecureEnclave("the LocalAuthentication framework is not loaded".into())
    })?;
    // SAFETY: `new` on an NSObject class returns a retained instance or nil.
    let context: Option<Retained<AnyObject>> = unsafe { msg_send![class, new] };
    let context = context
        .ok_or_else(|| MacKeyError::SecureEnclave("LAContext could not be created".into()))?;
    let reason = NSString::from_str(prompt);
    // SAFETY: both are LAContext properties (macOS 10.13 and 10.11).
    unsafe {
        let _: () = msg_send![&*context, setLocalizedReason: &*reason];
        let _: () = msg_send![
            &*context,
            setInteractionNotAllowed: Bool::new(interaction == Interaction::NotAllowed)
        ];
    }
    Ok(context)
}
