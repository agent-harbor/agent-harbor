// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Security.framework calls (macOS only). See the crate documentation.
//!
//! The legacy file-based keychain API is used on purpose: it is the one that
//! supports trusted-application access lists and keychains at a path, and it
//! is the keychain `apple-native-keyring-store` (and so the chat-history
//! master key) uses. The data-protection keychain would need a provisioning
//! profile, which command-line builds do not have.

use std::ffi::{CString, OsStr, c_char, c_void};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::ptr;

use core_foundation::array::CFArray;
use core_foundation::base::{CFType, TCFType};
use core_foundation::data::CFData;
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use core_foundation_sys::array::CFArrayRef;
use core_foundation_sys::base::{CFRelease, CFTypeRef, OSStatus};
use core_foundation_sys::data::CFDataRef;
use core_foundation_sys::string::CFStringRef;
use security_framework::certificate::SecCertificate;
use security_framework::os::macos::keychain::{CreateOptions, SecKeychain};
use security_framework_sys::base::{
    SecAccessRef, SecKeychainAttribute, SecKeychainAttributeList, SecKeychainItemRef,
    SecKeychainRef,
};
use security_framework_sys::keychain::SecKeychainFindGenericPassword;
use security_framework_sys::keychain_item::SecKeychainItemDelete;
use security_framework_sys::trust_settings::{
    SecTrustSettingsCopyTrustSettings, kSecTrustSettingsDomainAdmin, kSecTrustSettingsDomainUser,
    kSecTrustSettingsResultDeny, kSecTrustSettingsResultTrustAsRoot,
    kSecTrustSettingsResultTrustRoot,
};
use zeroize::Zeroizing;

use crate::{
    ERR_SEC_AUTH_FAILED, ERR_SEC_DUPLICATE_ITEM, ERR_SEC_INTERACTION_NOT_ALLOWED,
    ERR_SEC_ITEM_NOT_FOUND, ERR_SEC_NO_TRUST_SETTINGS, ERR_USER_CANCELED, ItemAccess,
    KeychainError, SslTrust, TrustDomain, TrustedApplication,
};

/// `SecTrustedApplicationRef` and `SecACLRef` are CoreFoundation objects.
type SecTrustedApplicationRef = CFTypeRef;
type SecAclRef = CFTypeRef;

/// `kSecTrustSettingsResult` values (SecTrustSettings.h).
const TRUST_ROOT: u32 = kSecTrustSettingsResultTrustRoot;
const TRUST_AS_ROOT: u32 = kSecTrustSettingsResultTrustAsRoot;
const DENY: u32 = kSecTrustSettingsResultDeny;

/// `kSecGenericPasswordItemClass` (`'genp'`).
const GENERIC_PASSWORD_CLASS: u32 = u32::from_be_bytes(*b"genp");
/// `kSecServiceItemAttr` (`'svce'`).
const SERVICE_ATTR: u32 = u32::from_be_bytes(*b"svce");
/// `kSecAccountItemAttr` (`'acct'`).
const ACCOUNT_ATTR: u32 = u32::from_be_bytes(*b"acct");
/// `kSecLabelItemAttr` (`'labl'`).
const LABEL_ATTR: u32 = u32::from_be_bytes(*b"labl");

// The legacy access-list API (Security/SecAccess.h, SecACL.h,
// SecTrustedApplication.h, SecKeychainItem.h, SecKeychain.h). Deprecated
// since macOS 10.10 in favour of the data-protection keychain, which command
// line tools cannot use, and still the API behind every login-keychain item.
#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecTrustedApplicationCreateFromPath(
        path: *const c_char,
        app: *mut SecTrustedApplicationRef,
    ) -> OSStatus;
    fn SecTrustedApplicationCopyData(
        app: SecTrustedApplicationRef,
        data: *mut CFDataRef,
    ) -> OSStatus;
    fn SecAccessCreate(
        descriptor: CFStringRef,
        trusted_list: CFArrayRef,
        access: *mut SecAccessRef,
    ) -> OSStatus;
    fn SecAccessCopyMatchingACLList(
        access: SecAccessRef,
        authorization_tag: CFTypeRef,
    ) -> CFArrayRef;
    fn SecACLCopyContents(
        acl: SecAclRef,
        application_list: *mut CFArrayRef,
        description: *mut CFStringRef,
        prompt_selector: *mut u16,
    ) -> OSStatus;
    fn SecKeychainItemCreateFromContent(
        item_class: u32,
        attr_list: *mut SecKeychainAttributeList,
        length: u32,
        data: *const c_void,
        keychain: SecKeychainRef,
        initial_access: SecAccessRef,
        item: *mut SecKeychainItemRef,
    ) -> OSStatus;
    fn SecKeychainItemCopyAccess(item: SecKeychainItemRef, access: *mut SecAccessRef) -> OSStatus;
    fn SecKeychainDelete(keychain_or_array: CFTypeRef) -> OSStatus;
    static kSecACLAuthorizationDecrypt: CFStringRef;
}

/// `SecCodeRef`, `SecStaticCodeRef` and `SecRequirementRef` are
/// CoreFoundation objects.
type SecCodeRef = CFTypeRef;
type SecStaticCodeRef = CFTypeRef;
type SecRequirementRef = CFTypeRef;
type SecCsFlags = u32;

/// `kSecCSDefaultFlags`.
const CS_DEFAULT_FLAGS: SecCsFlags = 0;
/// `kSecCSSigningInformation` (SecCode.h).
const CS_SIGNING_INFORMATION: SecCsFlags = 1 << 1;
/// `kSecCSBasicValidateOnly` (SecStaticCode.h): `kSecCSDoNotValidateExecutable
/// | kSecCSDoNotValidateResources`, the flags `securityd` checks a client's
/// partition requirement with (`clientid.cpp`).
const CS_BASIC_VALIDATE_ONLY: SecCsFlags = (1 << 1) | (1 << 2);
/// `errSecCSUnsigned`: the code is not signed at all.
const ERR_SEC_CS_UNSIGNED: OSStatus = -67062;
/// `errSecCSReqFailed`: the code does not satisfy the requirement.
const ERR_SEC_CS_REQ_FAILED: OSStatus = -67050;

// The Code Signing Services calls (Security/SecCode.h, SecStaticCode.h,
// SecRequirement.h), public API:
// <https://developer.apple.com/documentation/security/code_signing_services>.
#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecCodeCopySelf(flags: SecCsFlags, code: *mut SecCodeRef) -> OSStatus;
    fn SecCodeCopyStaticCode(
        code: SecCodeRef,
        flags: SecCsFlags,
        static_code: *mut SecStaticCodeRef,
    ) -> OSStatus;
    fn SecStaticCodeCreateWithPath(
        path: core_foundation_sys::url::CFURLRef,
        flags: SecCsFlags,
        static_code: *mut SecStaticCodeRef,
    ) -> OSStatus;
    fn SecStaticCodeCheckValidity(
        static_code: SecStaticCodeRef,
        flags: SecCsFlags,
        requirement: SecRequirementRef,
    ) -> OSStatus;
    fn SecRequirementCreateWithString(
        text: CFStringRef,
        flags: SecCsFlags,
        requirement: *mut SecRequirementRef,
    ) -> OSStatus;
    fn SecCodeCopySigningInformation(
        code: SecStaticCodeRef,
        flags: SecCsFlags,
        information: *mut core_foundation_sys::dictionary::CFDictionaryRef,
    ) -> OSStatus;
    static kSecCodeInfoTeamIdentifier: CFStringRef;
}

// `dlsym` from libSystem, to find `SecTrustedApplicationCopyRequirement`.
unsafe extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

/// `RTLD_DEFAULT` on macOS (`<dlfcn.h>`: `((void *) -2)`).
const RTLD_DEFAULT: *mut c_void = -2_isize as *mut c_void;

/// `SecTrustedApplicationCopyRequirement` (SecTrustedApplicationPriv.h,
/// <https://github.com/apple-oss-distributions/Security/blob/main/OSX/libsecurity_keychain/lib/SecTrustedApplication.cpp>):
/// the code requirement an access-list entry admits callers by. It is
/// exported by Security.framework but declared in a private header, so it
/// is looked up at run time rather than linked: if a macOS release drops
/// it, entries are compared by path alone, as before decision Q108's
/// signing follow-up.
type CopyRequirementFn =
    unsafe extern "C" fn(SecTrustedApplicationRef, *mut SecRequirementRef) -> OSStatus;

fn copy_requirement_fn() -> Option<CopyRequirementFn> {
    // SAFETY: `dlsym` with RTLD_DEFAULT and a NUL-terminated name; it
    // returns NULL or the address of the exported function.
    let symbol = unsafe {
        dlsym(
            RTLD_DEFAULT,
            c"SecTrustedApplicationCopyRequirement".as_ptr(),
        )
    };
    if symbol.is_null() {
        None
    } else {
        // SAFETY: the symbol is the C function of the signature above.
        Some(unsafe { std::mem::transmute::<*mut c_void, CopyRequirementFn>(symbol) })
    }
}

/// The static code of the binary at `path`, or `None` when it has none
/// (missing file, unreadable).
fn static_code_at(path: &Path) -> Option<CFType> {
    let url = core_foundation::url::CFURL::from_path(path, false)?;
    let mut code: SecStaticCodeRef = ptr::null();
    // SAFETY: `url` is a live CFURL; `code` receives a +1 reference.
    let status = unsafe {
        SecStaticCodeCreateWithPath(url.as_concrete_TypeRef(), CS_DEFAULT_FLAGS, &mut code)
    };
    if status != 0 || code.is_null() {
        return None;
    }
    // SAFETY: a +1 reference returned by the call above.
    Some(unsafe { CFType::wrap_under_create_rule(code) })
}

/// Whether `static_code` satisfies `requirement`, validated as `securityd`
/// does for partitions (basic validation only).
fn satisfies(static_code: &CFType, requirement: SecRequirementRef) -> bool {
    // SAFETY: both are live CoreFoundation objects of the right types.
    let status = unsafe {
        SecStaticCodeCheckValidity(
            static_code.as_CFTypeRef(),
            CS_BASIC_VALIDATE_ONLY,
            requirement,
        )
    };
    status == 0
}

/// The Apple team in whose Keychain partition this process creates items
/// (`teamid:<team>`), or `None` when it has no team partition: unsigned,
/// ad-hoc-signed or signed with a certificate that is not an Apple
/// development or Developer ID one, so that `securityd` gives it
/// `cdhash:<cdhash>`, which changes with every build (decision Q108,
/// `specs/Remote-LLM-Proxy-Trust.md` § Keychain access after an upgrade).
///
/// The check is `securityd`'s own: this process's static code against
/// [`crate::TEAM_PARTITION_REQUIREMENT`] with `kSecCSBasicValidateOnly`
/// (`ClientIdentification::partitionIdForProcess`). The team is the code's
/// `kSecCodeInfoTeamIdentifier`, which for an Apple-issued certificate is the
/// certificate's OU, the value `securityd` uses.
pub fn own_keychain_team() -> Result<Option<String>, KeychainError> {
    let mut code: SecCodeRef = ptr::null();
    // SAFETY: `code` receives a +1 reference.
    check("read this process's code signature", unsafe {
        SecCodeCopySelf(CS_DEFAULT_FLAGS, &mut code)
    })?;
    // SAFETY: a +1 reference returned by the call above.
    let code = unsafe { CFType::wrap_under_create_rule(code) };
    let mut static_code: SecStaticCodeRef = ptr::null();
    // SAFETY: `code` is live; `static_code` receives a +1 reference.
    check("read this process's code signature", unsafe {
        SecCodeCopyStaticCode(code.as_CFTypeRef(), CS_DEFAULT_FLAGS, &mut static_code)
    })?;
    // SAFETY: a +1 reference returned by the call above.
    let static_code = unsafe { CFType::wrap_under_create_rule(static_code) };
    let text = CFString::new(crate::TEAM_PARTITION_REQUIREMENT);
    let mut requirement: SecRequirementRef = ptr::null();
    // SAFETY: `text` is live; `requirement` receives a +1 reference.
    check("compile the team partition requirement", unsafe {
        SecRequirementCreateWithString(
            text.as_concrete_TypeRef(),
            CS_DEFAULT_FLAGS,
            &mut requirement,
        )
    })?;
    // SAFETY: a +1 reference returned by the call above.
    let requirement = unsafe { CFType::wrap_under_create_rule(requirement) };
    // SAFETY: both are live objects of the right types.
    match unsafe {
        SecStaticCodeCheckValidity(
            static_code.as_CFTypeRef(),
            CS_BASIC_VALIDATE_ONLY,
            requirement.as_CFTypeRef(),
        )
    } {
        0 => {}
        ERR_SEC_CS_UNSIGNED | ERR_SEC_CS_REQ_FAILED => return Ok(None),
        status => return Err(status_error("check this process's code signature", status)),
    }
    let mut information: core_foundation_sys::dictionary::CFDictionaryRef = ptr::null();
    // SAFETY: `static_code` is live; `information` receives a +1 reference.
    check("read this process's signing information", unsafe {
        SecCodeCopySigningInformation(
            static_code.as_CFTypeRef(),
            CS_SIGNING_INFORMATION,
            &mut information,
        )
    })?;
    if information.is_null() {
        return Ok(None);
    }
    // SAFETY: a +1 reference returned by the call above.
    let information = unsafe { CFType::wrap_under_create_rule(information as CFTypeRef) };
    // SAFETY: `information` is a live CFDictionary; the key is an Apple
    // constant; the value (if any) is borrowed from the dictionary.
    let team = unsafe {
        core_foundation_sys::dictionary::CFDictionaryGetValue(
            information.as_CFTypeRef() as core_foundation_sys::dictionary::CFDictionaryRef,
            kSecCodeInfoTeamIdentifier as *const c_void,
        )
    };
    if team.is_null() {
        return Err(KeychainError::Invalid(
            "this process is signed by an Apple team certificate but carries no team identifier"
                .into(),
        ));
    }
    // SAFETY: a borrowed reference that the dictionary keeps alive while
    // `information` lives; retained by `wrap_under_get_rule`.
    let team = unsafe { CFType::wrap_under_get_rule(team) };
    team.downcast::<CFString>().map(|team| Some(team.to_string())).ok_or_else(|| {
        KeychainError::Invalid("this process's team identifier is not a string".into())
    })
}

/// Map an `OSStatus` to a [`KeychainError`].
fn status_error(operation: &'static str, status: OSStatus) -> KeychainError {
    match status {
        ERR_SEC_DUPLICATE_ITEM => KeychainError::Duplicate,
        ERR_SEC_INTERACTION_NOT_ALLOWED | ERR_SEC_AUTH_FAILED | ERR_USER_CANCELED => {
            KeychainError::NotAuthorized { operation, status }
        }
        _ => KeychainError::Failed {
            operation,
            status,
            message: security_framework::base::Error::from_code(status)
                .message()
                .unwrap_or_else(|| "unknown error".to_string()),
        },
    }
}

fn check(operation: &'static str, status: OSStatus) -> Result<(), KeychainError> {
    if status == 0 {
        Ok(())
    } else {
        Err(status_error(operation, status))
    }
}

/// A keychain: the user's default keychain search list (the login
/// keychain), or one file opened or created at a path.
pub struct Keychain {
    keychain: Option<SecKeychain>,
}

impl std::fmt::Debug for Keychain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.keychain.is_some() {
            "Keychain(<file>)"
        } else {
            "Keychain(<default>)"
        })
    }
}

impl Keychain {
    /// The user's default keychain (new items) and search list (lookups):
    /// the login keychain.
    pub fn default_keychain() -> Self {
        Self { keychain: None }
    }

    /// Open the keychain file at `path`.
    pub fn open(path: &Path) -> Result<Self, KeychainError> {
        let keychain =
            SecKeychain::open(path).map_err(|error| status_error("open", error.code()))?;
        Ok(Self {
            keychain: Some(keychain),
        })
    }

    /// Create a keychain file at `path` protected by `password` and unlock
    /// it. For tests: the item calls of a keychain opened this way never
    /// look at the login keychain.
    pub fn create_unlocked(path: &Path, password: &str) -> Result<Self, KeychainError> {
        let mut keychain = CreateOptions::new()
            .password(password)
            .prompt_user(false)
            .create(path)
            .map_err(|error| status_error("create keychain", error.code()))?;
        keychain
            .unlock(Some(password))
            .map_err(|error| status_error("unlock keychain", error.code()))?;
        Ok(Self {
            keychain: Some(keychain),
        })
    }

    /// Delete this keychain's file and drop it from the search list. Refused
    /// for the default keychain.
    pub fn delete(self) -> Result<(), KeychainError> {
        let Some(keychain) = self.keychain else {
            return Err(KeychainError::Invalid(
                "refusing to delete the default keychain".into(),
            ));
        };
        // SAFETY: `keychain` is a live SecKeychainRef owned by `keychain`.
        check("delete keychain", unsafe {
            SecKeychainDelete(keychain.as_CFTypeRef())
        })
    }

    /// The `keychainOrArray` argument of the legacy lookup calls: this
    /// keychain, or NULL for the default search list. The array (if any) is
    /// returned so the caller keeps it alive across the call.
    fn search_list(&self) -> Option<CFArray<SecKeychain>> {
        self.keychain
            .as_ref()
            .map(|keychain| CFArray::from_CFTypes(std::slice::from_ref(keychain)))
    }

    /// The item for `service`/`account`, without reading its secret (no
    /// access-list check, so no prompt).
    fn find_item(&self, service: &str, account: &str) -> Result<Option<CFType>, KeychainError> {
        let list = self.search_list();
        let keychain_or_array: CFTypeRef =
            list.as_ref().map_or(ptr::null(), |list| list.as_CFTypeRef());
        let mut item: SecKeychainItemRef = ptr::null_mut();
        // SAFETY: the name buffers outlive the call and their lengths are
        // passed; the password outputs are NULL, which the API documents as
        // "not required" (and then decrypts nothing); `item` receives a +1
        // reference that `wrap_under_create_rule` takes over.
        let status = unsafe {
            SecKeychainFindGenericPassword(
                keychain_or_array,
                u32_len(service)?,
                service.as_ptr().cast(),
                u32_len(account)?,
                account.as_ptr().cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut item,
            )
        };
        match status {
            0 if !item.is_null() => {
                // SAFETY: a +1 reference returned by the call above.
                Ok(Some(unsafe {
                    CFType::wrap_under_create_rule(item as CFTypeRef)
                }))
            }
            0 | ERR_SEC_ITEM_NOT_FOUND => Ok(None),
            status => Err(status_error("find the item", status)),
        }
    }

    /// Add a generic password readable without a prompt by exactly
    /// `trusted_apps`. Fails with [`KeychainError::Duplicate`] when the item
    /// exists (the caller deletes it first to replace it).
    pub fn add_generic_password(
        &self,
        service: &str,
        account: &str,
        label: &str,
        secret: &[u8],
        trusted_apps: &[PathBuf],
    ) -> Result<(), KeychainError> {
        if trusted_apps.is_empty() {
            return Err(KeychainError::Invalid(
                "an access list needs at least one trusted application".into(),
            ));
        }
        let access = create_access(label, trusted_apps)?;
        let mut attributes = [
            attribute(SERVICE_ATTR, service)?,
            attribute(ACCOUNT_ATTR, account)?,
            attribute(LABEL_ATTR, label)?,
        ];
        let mut list = SecKeychainAttributeList {
            count: attributes.len() as u32,
            attr: attributes.as_mut_ptr(),
        };
        let keychain: SecKeychainRef = self
            .keychain
            .as_ref()
            .map_or(ptr::null_mut(), |keychain| keychain.as_concrete_TypeRef());
        let length = u32::try_from(secret.len())
            .map_err(|_| KeychainError::Invalid("the secret is too long".into()))?;
        let mut item: SecKeychainItemRef = ptr::null_mut();
        // SAFETY: the attribute data points into `service`, `account` and
        // `label`, and the secret into `secret`, all alive for the call;
        // a NULL keychain means the default keychain; `access` is a live
        // SecAccessRef; the returned item reference is released below.
        let status = unsafe {
            SecKeychainItemCreateFromContent(
                GENERIC_PASSWORD_CLASS,
                &mut list,
                length,
                secret.as_ptr().cast(),
                keychain,
                access.as_CFTypeRef() as SecAccessRef,
                &mut item,
            )
        };
        if !item.is_null() {
            // SAFETY: a +1 reference returned by the call above.
            unsafe { CFRelease(item as CFTypeRef) };
        }
        check("store the item", status)
    }

    /// Read a generic password. `Ok(None)` when there is no such item. A
    /// binary that is not on the item's access list gets a dialog (or, with
    /// [`without_user_interaction`], [`KeychainError::NotAuthorized`]).
    pub fn find_generic_password(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, KeychainError> {
        let list = self.search_list();
        let keychains: Option<Vec<SecKeychain>> =
            list.map(|list| list.iter().map(|k| k.clone()).collect());
        match security_framework::os::macos::passwords::find_generic_password(
            keychains.as_deref(),
            service,
            account,
        ) {
            Ok((password, _item)) => Ok(Some(Zeroizing::new(password.to_vec()))),
            Err(error) if error.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(None),
            Err(error) => Err(status_error("read the item", error.code())),
        }
    }

    /// Delete a generic password. `Ok(false)` when there was none.
    pub fn delete_generic_password(
        &self,
        service: &str,
        account: &str,
    ) -> Result<bool, KeychainError> {
        let Some(item) = self.find_item(service, account)? else {
            return Ok(false);
        };
        // SAFETY: `item` is a live SecKeychainItemRef.
        check("delete the item", unsafe {
            SecKeychainItemDelete(item.as_CFTypeRef() as SecKeychainItemRef)
        })?;
        Ok(true)
    }

    /// Who may read the item without a prompt. `Ok(None)` when there is no
    /// such item. Reading the access list decrypts nothing, so it never
    /// prompts.
    ///
    /// Each listed application also says which of `candidates` its code
    /// requirement admits ([`TrustedApplication::admits`]): an entry of a
    /// team-signed build admits the later builds of the same team at their
    /// own paths, which a comparison of paths would call foreign.
    pub fn generic_password_access(
        &self,
        service: &str,
        account: &str,
        candidates: &[PathBuf],
    ) -> Result<Option<ItemAccess>, KeychainError> {
        let copy_requirement = copy_requirement_fn();
        let candidate_codes: Vec<(PathBuf, Option<CFType>)> =
            candidates.iter().map(|path| (path.clone(), static_code_at(path))).collect();
        let Some(item) = self.find_item(service, account)? else {
            return Ok(None);
        };
        let mut access: SecAccessRef = ptr::null_mut();
        // SAFETY: `item` is live; `access` receives a +1 reference.
        check("read the access list", unsafe {
            SecKeychainItemCopyAccess(item.as_CFTypeRef() as SecKeychainItemRef, &mut access)
        })?;
        // SAFETY: a +1 reference returned by the call above.
        let access = unsafe { CFType::wrap_under_create_rule(access as CFTypeRef) };
        // SAFETY: `access` is live; the tag is an Apple-provided constant;
        // the result is a +1 array or NULL.
        let acls = unsafe {
            SecAccessCopyMatchingACLList(
                access.as_CFTypeRef() as SecAccessRef,
                kSecACLAuthorizationDecrypt as CFTypeRef,
            )
        };
        if acls.is_null() {
            // No entry authorises decryption: nobody reads it without a
            // prompt.
            return Ok(Some(ItemAccess::TrustedApplications(Vec::new())));
        }
        // SAFETY: a +1 array returned by the call above.
        let acls: CFArray<CFType> = unsafe { CFArray::wrap_under_create_rule(acls) };
        let mut trusted = Vec::new();
        for acl in acls.iter() {
            let mut apps: CFArrayRef = ptr::null();
            let mut description: CFStringRef = ptr::null();
            let mut prompt: u16 = 0;
            // SAFETY: `acl` is a live SecACLRef; the outputs receive +1
            // references (or NULL) released below.
            check("read an access list entry", unsafe {
                SecACLCopyContents(acl.as_CFTypeRef(), &mut apps, &mut description, &mut prompt)
            })?;
            if !description.is_null() {
                // SAFETY: a +1 reference returned by the call above.
                unsafe { CFRelease(description as CFTypeRef) };
            }
            if apps.is_null() {
                // A NULL application list means "any application".
                return Ok(Some(ItemAccess::AnyApplication));
            }
            // SAFETY: a +1 array returned by the call above.
            let apps: CFArray<CFType> = unsafe { CFArray::wrap_under_create_rule(apps) };
            for app in apps.iter() {
                let mut data: CFDataRef = ptr::null();
                // SAFETY: `app` is a live SecTrustedApplicationRef; `data`
                // receives a +1 reference.
                check("read a trusted application", unsafe {
                    SecTrustedApplicationCopyData(app.as_CFTypeRef(), &mut data)
                })?;
                if data.is_null() {
                    continue;
                }
                // SAFETY: a +1 reference returned by the call above.
                let data = unsafe { CFData::wrap_under_create_rule(data) };
                let bytes = data.bytes();
                // The data is the application's path as a C string.
                let bytes = bytes.split(|byte| *byte == 0).next().unwrap_or_default();
                let mut admits = Vec::new();
                if let Some(copy_requirement) = copy_requirement {
                    let mut requirement: SecRequirementRef = ptr::null();
                    // SAFETY: `app` is a live SecTrustedApplicationRef;
                    // `requirement` receives a +1 reference or NULL (an
                    // entry without a requirement is not an error).
                    let status = unsafe { copy_requirement(app.as_CFTypeRef(), &mut requirement) };
                    if status == 0 && !requirement.is_null() {
                        // SAFETY: a +1 reference returned by the call above.
                        let requirement = unsafe { CFType::wrap_under_create_rule(requirement) };
                        for (path, code) in &candidate_codes {
                            if code
                                .as_ref()
                                .is_some_and(|code| satisfies(code, requirement.as_CFTypeRef()))
                            {
                                admits.push(path.clone());
                            }
                        }
                    }
                }
                trusted.push(TrustedApplication {
                    path: PathBuf::from(OsStr::from_bytes(bytes)),
                    admits,
                });
            }
        }
        Ok(Some(ItemAccess::TrustedApplications(trusted)))
    }
}

/// A `SecAccess` whose decrypt entry trusts exactly `apps`.
fn create_access(label: &str, apps: &[PathBuf]) -> Result<CFType, KeychainError> {
    let mut trusted = Vec::with_capacity(apps.len());
    for app in apps {
        let path = CString::new(app.as_os_str().as_bytes()).map_err(|_| {
            KeychainError::Invalid(format!("{} contains a NUL byte", app.display()))
        })?;
        let mut reference: SecTrustedApplicationRef = ptr::null();
        // SAFETY: `path` is a NUL-terminated string alive for the call;
        // `reference` receives a +1 reference.
        check("trust an application", unsafe {
            SecTrustedApplicationCreateFromPath(path.as_ptr(), &mut reference)
        })?;
        // SAFETY: a +1 reference returned by the call above.
        trusted.push(unsafe { CFType::wrap_under_create_rule(reference) });
    }
    let trusted = CFArray::from_CFTypes(&trusted);
    let descriptor = CFString::new(label);
    let mut access: SecAccessRef = ptr::null_mut();
    // SAFETY: the descriptor and array are live; `access` receives a +1
    // reference.
    check("create the access list", unsafe {
        SecAccessCreate(
            descriptor.as_concrete_TypeRef(),
            trusted.as_concrete_TypeRef(),
            &mut access,
        )
    })?;
    // SAFETY: a +1 reference returned by the call above.
    Ok(unsafe { CFType::wrap_under_create_rule(access as CFTypeRef) })
}

/// A keychain attribute pointing into `value` (which must outlive its use).
fn attribute(tag: u32, value: &str) -> Result<SecKeychainAttribute, KeychainError> {
    Ok(SecKeychainAttribute {
        tag,
        length: u32_len(value)?,
        data: value.as_ptr() as *mut c_void,
    })
}

fn u32_len(value: &str) -> Result<u32, KeychainError> {
    u32::try_from(value.len()).map_err(|_| KeychainError::Invalid("a name is too long".into()))
}

/// Run `f` with the Keychain's user interface turned off for this process:
/// an item this binary is not trusted for fails with
/// [`KeychainError::NotAuthorized`] instead of showing a dialog. Used where
/// nobody can answer one (a launch, a proxy process).
pub fn without_user_interaction<T>(f: impl FnOnce() -> T) -> Result<T, KeychainError> {
    let _guard = SecKeychain::disable_user_interaction()
        .map_err(|error| status_error("turn off the Keychain dialogs", error.code()))?;
    Ok(f())
}

/// The SSL trust setting of the DER certificate `cert_der` in `domain`.
///
/// Read with `SecTrustSettingsCopyTrustSettings`
/// (<https://developer.apple.com/documentation/security/1400133-sectrustsettingscopytrustsettings>):
/// no entry is [`SslTrust::NotTrusted`]; an empty settings array means
/// "always trust this root" (`trustRoot`); otherwise the first entry for the
/// `sslServer` policy (or for every policy) that is not `unspecified`
/// decides. This mirrors `security_framework::trust_settings`, which treats
/// the empty array as no setting.
pub fn ssl_trust(cert_der: &[u8], domain: TrustDomain) -> Result<SslTrust, KeychainError> {
    let certificate = SecCertificate::from_der(cert_der)
        .map_err(|error| status_error("parse the certificate", error.code()))?;
    let domain = match domain {
        TrustDomain::User => kSecTrustSettingsDomainUser,
        TrustDomain::Admin => kSecTrustSettingsDomainAdmin,
    };
    let mut array: CFArrayRef = ptr::null();
    // SAFETY: the certificate is live; `array` receives a +1 reference.
    let status = unsafe {
        SecTrustSettingsCopyTrustSettings(certificate.as_concrete_TypeRef(), domain, &mut array)
    };
    match status {
        0 => {}
        ERR_SEC_ITEM_NOT_FOUND | ERR_SEC_NO_TRUST_SETTINGS => return Ok(SslTrust::NotTrusted),
        status => return Err(status_error("read the trust settings", status)),
    }
    if array.is_null() {
        return Ok(SslTrust::Trusted);
    }
    // SAFETY: a +1 array returned by the call above.
    let settings: CFArray<CFDictionary> = unsafe { CFArray::wrap_under_create_rule(array) };
    if settings.is_empty() {
        return Ok(SslTrust::Trusted);
    }
    let policy_name_key = CFString::from_static_string("kSecTrustSettingsPolicyName");
    let result_key = CFString::from_static_string("kSecTrustSettingsResult");
    let ssl_policy = CFString::from_static_string("sslServer");
    for entry in settings.iter() {
        let policy = entry
            .find(policy_name_key.as_CFTypeRef().cast())
            // SAFETY: the value of this key is a CFString (SecTrustSettings.h).
            .map(|name| unsafe { CFString::wrap_under_get_rule((*name).cast()) });
        if matches!(policy, Some(ref name) if *name != ssl_policy) {
            continue;
        }
        let result = entry
            .find(result_key.as_CFTypeRef().cast())
            // SAFETY: the value of this key is a CFNumber (SecTrustSettings.h).
            .map(|number| unsafe { CFNumber::wrap_under_get_rule((*number).cast()) })
            .and_then(|number| number.to_i64())
            .unwrap_or(i64::from(kSecTrustSettingsResultTrustRoot));
        match u32::try_from(result) {
            Ok(TRUST_ROOT | TRUST_AS_ROOT) => return Ok(SslTrust::Trusted),
            Ok(DENY) => return Ok(SslTrust::Denied),
            _ => {}
        }
    }
    Ok(SslTrust::NotTrusted)
}

#[cfg(test)]
mod tests {
    //! Run against a throwaway keychain in a temporary directory, never the
    //! login keychain. Each test creates its own keychain and deletes it
    //! (which also drops it from the search list) when it ends.
    use super::*;

    const SERVICE: &str = "agent-harbor.llm-proxy-ca.test";

    /// A keychain under a temporary directory, deleted on drop.
    struct TempKeychain {
        keychain: Option<Keychain>,
        _dir: tempfile::TempDir,
    }

    impl TempKeychain {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let keychain =
                Keychain::create_unlocked(&dir.path().join("test.keychain-db"), "test-only")
                    .expect("create a temporary keychain");
            Self {
                keychain: Some(keychain),
                _dir: dir,
            }
        }

        fn get(&self) -> &Keychain {
            self.keychain.as_ref().expect("keychain")
        }
    }

    impl Drop for TempKeychain {
        fn drop(&mut self) {
            if let Some(keychain) = self.keychain.take() {
                let _ = keychain.delete();
            }
        }
    }

    fn this_test_binary() -> PathBuf {
        std::env::current_exe().expect("current exe")
    }

    #[test]
    fn stores_reads_and_deletes_an_item_with_an_access_list() {
        let temp = TempKeychain::new();
        let keychain = temp.get();
        let account = "stores_reads_and_deletes";
        assert!(keychain.find_generic_password(SERVICE, account).expect("lookup").is_none());
        keychain
            .add_generic_password(
                SERVICE,
                account,
                "test CA key",
                b"secret-bytes",
                &[this_test_binary()],
            )
            .expect("add");
        let read = keychain
            .find_generic_password(SERVICE, account)
            .expect("read")
            .expect("present");
        assert_eq!(read.as_slice(), b"secret-bytes");
        assert!(matches!(
            keychain.add_generic_password(
                SERVICE,
                account,
                "test CA key",
                b"x",
                &[this_test_binary()]
            ),
            Err(KeychainError::Duplicate)
        ));
        assert!(keychain.delete_generic_password(SERVICE, account).expect("delete"));
        assert!(!keychain.delete_generic_password(SERVICE, account).expect("delete again"));
        assert!(keychain.find_generic_password(SERVICE, account).expect("lookup").is_none());
    }

    #[test]
    fn the_access_list_names_exactly_the_trusted_applications() {
        let temp = TempKeychain::new();
        let keychain = temp.get();
        let account = "access_list";
        let other = PathBuf::from("/usr/bin/true");
        keychain
            .add_generic_password(
                SERVICE,
                account,
                "test CA key",
                b"k",
                &[this_test_binary(), other.clone()],
            )
            .expect("add");
        let Some(ItemAccess::TrustedApplications(apps)) = keychain
            .generic_password_access(SERVICE, account, &[this_test_binary()])
            .expect("access")
        else {
            panic!("a restricted access list");
        };
        let canonical =
            |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let listed: Vec<PathBuf> = apps.iter().map(|app| canonical(&app.path)).collect();
        assert!(listed.contains(&canonical(&this_test_binary())), "{apps:?}");
        assert!(listed.contains(&canonical(&other)), "{apps:?}");
        assert_eq!(listed.len(), 2, "{apps:?}");
        // The test binary's entry records its designated requirement (its
        // cdhash: the linker signs ad hoc), which the binary satisfies;
        // `/usr/bin/true`'s does not admit it.
        for app in &apps {
            let ours = canonical(&app.path) == canonical(&this_test_binary());
            assert_eq!(app.admits == vec![this_test_binary()], ours, "{apps:?}");
        }
        assert!(
            keychain
                .generic_password_access(SERVICE, "absent", &[])
                .expect("access")
                .is_none()
        );
    }

    /// The test binary is signed ad hoc by the linker, so `securityd` gives
    /// it a `cdhash:` partition, not a team's (decision Q108).
    #[test]
    fn an_ad_hoc_signed_binary_has_no_team_partition() {
        assert_eq!(own_keychain_team().expect("own signature"), None);
    }

    /// A binary that is not on the access list does not get the secret
    /// without a dialog: with the dialogs off, the read is refused.
    #[test]
    fn a_binary_outside_the_access_list_is_refused_without_a_dialog() {
        let temp = TempKeychain::new();
        let keychain = temp.get();
        let account = "outside_access_list";
        keychain
            .add_generic_password(
                SERVICE,
                account,
                "test CA key",
                b"k",
                &[PathBuf::from("/usr/bin/true")],
            )
            .expect("add");
        let outcome = without_user_interaction(|| keychain.find_generic_password(SERVICE, account))
            .expect("dialogs off");
        assert!(
            matches!(outcome, Err(KeychainError::NotAuthorized { .. })),
            "{outcome:?}"
        );
    }

    /// Decision Q108 (`specs/Remote-LLM-Proxy-Trust.md` § Keychain access
    /// after an upgrade): being on an item's access list is not enough. The
    /// item is also in the partition of the binary that created it, here
    /// `/usr/bin/security` (`apple-tool:`), so this test binary, which the
    /// access list names, is still refused without a dialog. This is why
    /// the device CA key is read by `ah`, which creates it, and handed to
    /// `llm-api-proxy` rather than read by both.
    #[test]
    #[ignore = "macOS 26.5.1 allows this read: the assertion gets \
                Ok(Some([107])) rather than NotAuthorized, identically in CI \
                (three consecutive aarch64-darwin runs) and on a developer \
                Mac (3/3). `security add-generic-password -T <binary>` leaves \
                the named binary able to read, and `set-key-partition-list` \
                is key-only (\"Set the partition list of a key\"), so the CLI \
                cannot build the case this test wants for a generic password. \
                Q108 is a security decision, so the assertion is left as the \
                decision states it rather than rewritten to match what was \
                observed; see issues/\
                2026-11-03-q108s-partition-premise-does-not-hold-on-macos-26.org"]
    fn a_binary_on_the_access_list_is_refused_outside_the_items_partition() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("partition.keychain-db");
        let keychain = Keychain::create_unlocked(&path, "test-only").expect("create a keychain");
        let account = "outside_partition";
        let status = std::process::Command::new("/usr/bin/security")
            .args([
                "add-generic-password",
                "-s",
                SERVICE,
                "-a",
                account,
                "-w",
                "k",
                "-T",
            ])
            .arg(this_test_binary())
            .arg(&path)
            .status()
            .expect("run security");
        assert!(status.success(), "security add-generic-password: {status}");
        let Some(ItemAccess::TrustedApplications(apps)) =
            keychain.generic_password_access(SERVICE, account, &[]).expect("access")
        else {
            panic!("a restricted access list");
        };
        let canonical =
            |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        assert!(
            apps.iter().any(|app| canonical(&app.path) == canonical(&this_test_binary())),
            "{apps:?}"
        );
        let outcome = without_user_interaction(|| keychain.find_generic_password(SERVICE, account))
            .expect("dialogs off");
        assert!(
            matches!(outcome, Err(KeychainError::NotAuthorized { .. })),
            "{outcome:?}"
        );
        let _ = keychain.delete();
    }

    /// A freshly generated certificate has no trust setting in either
    /// domain. Only the read path is exercised: changing trust settings is
    /// domain-wide (not per keychain), so no test changes them.
    #[test]
    fn an_unknown_certificate_is_not_trusted() {
        // A self-signed CA certificate generated for this test only.
        let der = include_bytes!("../tests/fixtures/untrusted-test-ca.der");
        assert_eq!(
            ssl_trust(der, TrustDomain::User).expect("user"),
            SslTrust::NotTrusted
        );
        assert_eq!(
            ssl_trust(der, TrustDomain::Admin).expect("admin"),
            SslTrust::NotTrusted
        );
    }
}
