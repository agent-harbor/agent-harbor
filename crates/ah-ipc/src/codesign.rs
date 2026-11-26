// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whether the peer of a Unix-domain socket is signed like this process
//! (macOS), the check the daemon's control socket applies before it mints a
//! UI credential (`specs/Sensitive-Data-Sources.md`, § "Daemon authentication
//! as implemented (SDS5)").
//!
//! The peer is identified by its **audit token**, which the kernel records at
//! `connect(2)` (`getsockopt(SOL_LOCAL, LOCAL_PEERTOKEN)`), never by a pid that
//! could be recycled. The token is resolved to the peer's `SecCode` with
//! `SecCodeCopyGuestWithAttributes` and `kSecGuestAttributeAudit`
//! (<https://developer.apple.com/documentation/security/1395107-seccodecopyguestwithattributes>),
//! and validated with `SecCodeCheckValidity` against a code requirement
//! (<https://developer.apple.com/library/archive/documentation/Security/Conceptual/CodeSigningGuide/RequirementLang/RequirementLang.html>):
//!
//! * a daemon signed by a team (a release build) requires
//!   `anchor apple generic and certificate leaf[subject.OU] = "<team>"`;
//! * an unsigned or ad-hoc-signed daemon (a developer build, or the Nix-built
//!   app) has no team, so it requires a validly signed peer that runs the
//!   daemon's own code (the same code-directory hash, however either path is
//!   spelled), or the CLI built from the same revision that the daemon's
//!   [same-build CLI record](same_build_cli) names by exact path and
//!   code-directory hash.

pub mod same_build_cli;
pub use same_build_cli::{SameBuildCli, attest_unsigned_peer};

/// The code requirement for a peer signed by `team_id`, or `None` when
/// `team_id` is not a well-formed Apple team identifier (ten upper-case
/// letters or digits). Validating it keeps the requirement text from being
/// anything but that one clause.
pub fn same_team_requirement(team_id: &str) -> Option<String> {
    let well_formed = team_id.len() == 10
        && team_id.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit());
    well_formed
        .then(|| format!("anchor apple generic and certificate leaf[subject.OU] = \"{team_id}\""))
}

#[cfg(target_os = "macos")]
pub(crate) mod macos {
    use super::{SameBuildCli, attest_unsigned_peer, same_team_requirement};
    use crate::peer::CodeSignatureAttestation;
    use std::ffi::{c_char, c_void};
    use std::os::fd::RawFd;

    type CFTypeRef = *const c_void;
    type CFIndex = isize;
    type OSStatus = i32;
    type SecCSFlags = u32;

    /// Opaque layout of the CoreFoundation callback structures; only their
    /// addresses are passed.
    #[repr(C)]
    struct Opaque {
        _private: [u8; 0],
    }

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_SEC_CS_DEFAULT_FLAGS: SecCSFlags = 0;
    /// `kSecCSSigningInformation`.
    const K_SEC_CS_SIGNING_INFORMATION: SecCSFlags = 1 << 1;
    /// `SOL_LOCAL` and `LOCAL_PEERTOKEN` from `<sys/un.h>`.
    const SOL_LOCAL: libc::c_int = 0;
    const LOCAL_PEERTOKEN: libc::c_int = 0x006;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFTypeDictionaryKeyCallBacks: Opaque;
        static kCFTypeDictionaryValueCallBacks: Opaque;
        fn CFRelease(cf: CFTypeRef);
        fn CFDataCreate(allocator: CFTypeRef, bytes: *const u8, length: CFIndex) -> CFTypeRef;
        fn CFDictionaryCreate(
            allocator: CFTypeRef,
            keys: *const CFTypeRef,
            values: *const CFTypeRef,
            count: CFIndex,
            key_callbacks: *const Opaque,
            value_callbacks: *const Opaque,
        ) -> CFTypeRef;
        fn CFDictionaryGetValue(dictionary: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
        fn CFGetTypeID(cf: CFTypeRef) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFDataGetTypeID() -> usize;
        fn CFDataGetLength(data: CFTypeRef) -> CFIndex;
        fn CFDataGetBytePtr(data: CFTypeRef) -> *const u8;
        fn CFStringCreateWithBytes(
            allocator: CFTypeRef,
            bytes: *const u8,
            count: CFIndex,
            encoding: u32,
            is_external: u8,
        ) -> CFTypeRef;
        fn CFStringGetCString(
            string: CFTypeRef,
            buffer: *mut c_char,
            size: CFIndex,
            encoding: u32,
        ) -> u8;
        fn CFURLGetFileSystemRepresentation(
            url: CFTypeRef,
            resolve_against_base: u8,
            buffer: *mut u8,
            size: CFIndex,
        ) -> u8;
    }

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        static kSecGuestAttributeAudit: CFTypeRef;
        static kSecCodeInfoTeamIdentifier: CFTypeRef;
        static kSecCodeInfoUnique: CFTypeRef;
        fn SecCodeCopySelf(flags: SecCSFlags, code: *mut CFTypeRef) -> OSStatus;
        fn SecCodeCopyGuestWithAttributes(
            host: CFTypeRef,
            attributes: CFTypeRef,
            flags: SecCSFlags,
            guest: *mut CFTypeRef,
        ) -> OSStatus;
        fn SecCodeCheckValidity(
            code: CFTypeRef,
            flags: SecCSFlags,
            requirement: CFTypeRef,
        ) -> OSStatus;
        fn SecCodeCopySigningInformation(
            code: CFTypeRef,
            flags: SecCSFlags,
            information: *mut CFTypeRef,
        ) -> OSStatus;
        fn SecCodeCopyPath(code: CFTypeRef, flags: SecCSFlags, path: *mut CFTypeRef) -> OSStatus;
        fn SecRequirementCreateWithString(
            text: CFTypeRef,
            flags: SecCSFlags,
            requirement: *mut CFTypeRef,
        ) -> OSStatus;
    }

    /// An owned CoreFoundation reference, released on drop.
    struct Owned(CFTypeRef);

    impl Owned {
        fn new(reference: CFTypeRef) -> Option<Self> {
            (!reference.is_null()).then_some(Self(reference))
        }
    }

    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a non-null reference this value owns.
            unsafe { CFRelease(self.0) };
        }
    }

    /// The audit token of the connected peer of `socket`.
    pub(crate) fn peer_audit_token(socket: RawFd) -> Option<[u32; 8]> {
        let mut token = [0u32; 8];
        let mut len = std::mem::size_of_val(&token) as libc::socklen_t;
        // SAFETY: `token` and `len` are valid for writes of the sizes given.
        let rc = unsafe {
            libc::getsockopt(
                socket,
                SOL_LOCAL,
                LOCAL_PEERTOKEN,
                token.as_mut_ptr().cast(),
                &mut len,
            )
        };
        (rc == 0 && len as usize == std::mem::size_of_val(&token)).then_some(token)
    }

    fn cf_string(text: &str) -> Option<Owned> {
        // SAFETY: the bytes are valid for `len`; a null allocator is the default.
        Owned::new(unsafe {
            CFStringCreateWithBytes(
                std::ptr::null(),
                text.as_ptr(),
                text.len() as CFIndex,
                K_CF_STRING_ENCODING_UTF8,
                0,
            )
        })
    }

    fn rust_string(string: CFTypeRef) -> Option<String> {
        // SAFETY: type ids are plain queries on a valid reference.
        if string.is_null() || unsafe { CFGetTypeID(string) != CFStringGetTypeID() } {
            return None;
        }
        let mut buffer = vec![0 as c_char; 256];
        // SAFETY: `buffer` holds `buffer.len()` bytes.
        let ok = unsafe {
            CFStringGetCString(
                string,
                buffer.as_mut_ptr(),
                buffer.len() as CFIndex,
                K_CF_STRING_ENCODING_UTF8,
            )
        };
        if ok == 0 {
            return None;
        }
        // SAFETY: CFStringGetCString NUL-terminated the buffer on success.
        let text = unsafe { std::ffi::CStr::from_ptr(buffer.as_ptr()) };
        text.to_str().ok().map(str::to_string)
    }

    fn own_code() -> Result<Owned, String> {
        let mut code: CFTypeRef = std::ptr::null();
        // SAFETY: `code` receives a +1 reference on success.
        let status = unsafe { SecCodeCopySelf(K_SEC_CS_DEFAULT_FLAGS, &mut code) };
        if status != 0 {
            return Err(format!("SecCodeCopySelf failed ({status})"));
        }
        Owned::new(code).ok_or_else(|| "SecCodeCopySelf returned no code".to_string())
    }

    fn guest_code(audit_token: &[u32; 8]) -> Result<Owned, String> {
        // SAFETY: the token is 32 readable bytes.
        let data = Owned::new(unsafe {
            CFDataCreate(
                std::ptr::null(),
                audit_token.as_ptr().cast(),
                std::mem::size_of_val(audit_token) as CFIndex,
            )
        })
        .ok_or_else(|| "CFDataCreate failed".to_string())?;
        // SAFETY: one key and one value, both valid CF references; the
        // callbacks are CoreFoundation's own.
        let attributes = Owned::new(unsafe {
            let keys = [kSecGuestAttributeAudit];
            let values = [data.0];
            CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                1,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            )
        })
        .ok_or_else(|| "CFDictionaryCreate failed".to_string())?;
        let mut guest: CFTypeRef = std::ptr::null();
        // SAFETY: a null host asks the kernel; `guest` receives a +1 reference.
        let status = unsafe {
            SecCodeCopyGuestWithAttributes(
                std::ptr::null(),
                attributes.0,
                K_SEC_CS_DEFAULT_FLAGS,
                &mut guest,
            )
        };
        if status != 0 {
            return Err(format!(
                "the peer's code could not be resolved from its audit token ({status})"
            ));
        }
        Owned::new(guest).ok_or_else(|| "no code for the peer's audit token".to_string())
    }

    fn signing_information(code: &Owned) -> Result<Owned, String> {
        let mut info: CFTypeRef = std::ptr::null();
        // SAFETY: a `SecCodeRef` is accepted where a `SecStaticCodeRef` is
        // expected; `info` receives a +1 dictionary.
        let status = unsafe {
            SecCodeCopySigningInformation(code.0, K_SEC_CS_SIGNING_INFORMATION, &mut info)
        };
        if status != 0 {
            return Err(format!("SecCodeCopySigningInformation failed ({status})"));
        }
        Owned::new(info).ok_or_else(|| "no signing information".to_string())
    }

    /// The team identifier `code` is signed by, if any (none for unsigned and
    /// ad-hoc-signed code).
    fn team_identifier(code: &Owned) -> Result<Option<String>, String> {
        let info = signing_information(code)?;
        // SAFETY: a lookup in a valid dictionary; the value is borrowed.
        let team = unsafe { CFDictionaryGetValue(info.0, kSecCodeInfoTeamIdentifier) };
        Ok(rust_string(team))
    }

    /// The code-directory hash of `code` (`kSecCodeInfoUnique`): the hash of
    /// the code directory macOS selects for it, the one the kernel validates
    /// its pages against. Read only after `check_validity` accepted `code`,
    /// which also confirms that the file on disk is what is running
    /// (`errSecCSStaticCodeChanged` otherwise).
    /// <https://developer.apple.com/documentation/security/ksecodeinfounique>
    fn cdhash(code: &Owned) -> Result<Vec<u8>, String> {
        let info = signing_information(code)?;
        // SAFETY: a lookup in a valid dictionary; the value is borrowed.
        let unique = unsafe { CFDictionaryGetValue(info.0, kSecCodeInfoUnique) };
        // SAFETY: type ids are plain queries on a valid reference.
        if unique.is_null() || unsafe { CFGetTypeID(unique) != CFDataGetTypeID() } {
            return Err("the peer's code has no code-directory hash".to_string());
        }
        // SAFETY: `unique` is a CFData; its bytes are valid for its length
        // while `info` holds it.
        let bytes = unsafe {
            let length = CFDataGetLength(unique);
            let pointer = CFDataGetBytePtr(unique);
            if pointer.is_null() || length < 0 {
                return Err("the peer's code-directory hash is unreadable".to_string());
            }
            std::slice::from_raw_parts(pointer, length as usize).to_vec()
        };
        Ok(bytes)
    }

    /// The code-directory hash of this process's own running code, read
    /// only after `SecCodeCheckValidity` accepted it, so a daemon whose
    /// executable was replaced on disk after it started
    /// (`errSecCSStaticCodeChanged`) compares nothing instead of comparing
    /// its peers against a file it does not run.
    fn own_cdhash(own: &Owned) -> Result<Vec<u8>, String> {
        check_validity(own, None)
            .map_err(|reason| format!("this process's own code is not valid: {reason}"))?;
        cdhash(own).map_err(|reason| format!("this process's own code: {reason}"))
    }

    fn executable_path(code: &Owned) -> Result<std::path::PathBuf, String> {
        let mut url: CFTypeRef = std::ptr::null();
        // SAFETY: as for the signing information above.
        let status = unsafe { SecCodeCopyPath(code.0, K_SEC_CS_DEFAULT_FLAGS, &mut url) };
        if status != 0 {
            return Err(format!("SecCodeCopyPath failed ({status})"));
        }
        let url = Owned::new(url).ok_or_else(|| "no path for the code".to_string())?;
        let mut buffer = vec![0u8; libc::PATH_MAX as usize];
        // SAFETY: `buffer` holds `buffer.len()` bytes.
        let ok = unsafe {
            CFURLGetFileSystemRepresentation(url.0, 1, buffer.as_mut_ptr(), buffer.len() as CFIndex)
        };
        if ok == 0 {
            return Err("the code's path is not a file-system path".to_string());
        }
        let end = buffer.iter().position(|byte| *byte == 0).unwrap_or(buffer.len());
        use std::os::unix::ffi::OsStrExt as _;
        let path = std::path::Path::new(std::ffi::OsStr::from_bytes(&buffer[..end]));
        Ok(path.canonicalize().unwrap_or_else(|_| path.to_path_buf()))
    }

    fn check_validity(code: &Owned, requirement: Option<&str>) -> Result<(), String> {
        let requirement = match requirement {
            Some(text) => {
                let text = cf_string(text).ok_or_else(|| "CFStringCreate failed".to_string())?;
                let mut requirement: CFTypeRef = std::ptr::null();
                // SAFETY: `requirement` receives a +1 reference on success.
                let status = unsafe {
                    SecRequirementCreateWithString(text.0, K_SEC_CS_DEFAULT_FLAGS, &mut requirement)
                };
                if status != 0 {
                    return Err(format!("the code requirement does not compile ({status})"));
                }
                Some(Owned::new(requirement).ok_or_else(|| "no requirement".to_string())?)
            }
            None => None,
        };
        let requirement_ref = requirement.as_ref().map_or(std::ptr::null(), |owned| owned.0);
        // SAFETY: valid code and (possibly null) requirement references.
        let status =
            unsafe { SecCodeCheckValidity(code.0, K_SEC_CS_DEFAULT_FLAGS, requirement_ref) };
        if status == 0 {
            Ok(())
        } else {
            Err(format!(
                "the peer's signature does not satisfy the requirement ({status})"
            ))
        }
    }

    /// Whether the peer identified by `audit_token` is signed like this process.
    pub(crate) fn attest(audit_token: Option<&[u32; 8]>) -> CodeSignatureAttestation {
        attest_with(audit_token, SameBuildCli::load_beside)
    }

    /// [`attest`], with the source of the same-build CLI record supplied, so
    /// the macOS tests can name a peer of their own choosing.
    fn attest_with(
        audit_token: Option<&[u32; 8]>,
        load_record: impl FnOnce(&std::path::Path) -> Result<Option<SameBuildCli>, String>,
    ) -> CodeSignatureAttestation {
        let Some(audit_token) = audit_token else {
            return CodeSignatureAttestation::Unknown(
                "the kernel reported no audit token for the peer".to_string(),
            );
        };
        let own = match own_code() {
            Ok(own) => own,
            Err(reason) => return CodeSignatureAttestation::Unknown(reason),
        };
        let guest = match guest_code(audit_token) {
            Ok(guest) => guest,
            Err(reason) => return CodeSignatureAttestation::Mismatch(reason),
        };
        match team_identifier(&own) {
            Ok(Some(team)) => {
                let Some(requirement) = same_team_requirement(&team) else {
                    return CodeSignatureAttestation::Unknown(
                        "this process's team identifier is malformed".to_string(),
                    );
                };
                match check_validity(&guest, Some(&requirement)) {
                    Ok(()) => CodeSignatureAttestation::SameSigner,
                    Err(reason) => CodeSignatureAttestation::Mismatch(reason),
                }
            }
            Ok(None) => {
                // A developer build or the Nix-built app: no team to compare,
                // so the peer must be validly signed (ad hoc is enough) and run
                // this process's own code (equal cdhashes, whatever its path)
                // or be the recorded same-build CLI.
                if let Err(reason) = check_validity(&guest, None) {
                    return CodeSignatureAttestation::Mismatch(reason);
                }
                match (executable_path(&own), executable_path(&guest)) {
                    (Ok(own_path), Ok(peer_path)) => attest_unsigned_peer(
                        &own_path,
                        &peer_path,
                        || own_cdhash(&own),
                        load_record,
                        || cdhash(&guest),
                    ),
                    (Err(reason), _) | (_, Err(reason)) => {
                        CodeSignatureAttestation::Unknown(reason)
                    }
                }
            }
            Err(reason) => CodeSignatureAttestation::Unknown(reason),
        }
    }

    /// The same-build CLI rule against real peers, on macOS CI. The peer is
    /// `/usr/bin/nc`, a validly signed executable other than this test
    /// binary (which is an unsigned developer build, so the no-team branch
    /// applies). The only substitution: the record is handed to
    /// [`attest_with`] instead of being written beside the test binary in
    /// `target/`, which other tests share.
    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::fd::AsRawFd as _;

        fn record(executable: &str, cdhash: &[u8]) -> SameBuildCli {
            let hex: String = cdhash.iter().map(|byte| format!("{byte:02x}")).collect();
            SameBuildCli::parse(&format!(
                "format=1\nexecutable={executable}\ncdhash={hex}\n"
            ))
            .expect("record")
        }

        #[tokio::test]
        async fn only_the_recorded_same_build_cli_is_signed_like_the_daemon() {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("peer.sock");
            let listener = tokio::net::UnixListener::bind(&path).expect("bind");
            let mut nc = std::process::Command::new("/usr/bin/nc")
                .arg("-U")
                .arg(&path)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("spawn /usr/bin/nc");
            let (server, _) =
                tokio::time::timeout(std::time::Duration::from_secs(10), listener.accept())
                    .await
                    .expect("nc connects within 10s")
                    .expect("accept nc");
            let token = peer_audit_token(server.as_raw_fd()).expect("audit token");
            let guest = guest_code(&token).expect("nc's code");
            let nc_path = executable_path(&guest).expect("nc's path");
            let nc_cdhash = cdhash(&guest).expect("nc's cdhash");
            assert_eq!(nc_cdhash.len(), crate::codesign::same_build_cli::CDHASH_LEN);
            let nc_path_text = nc_path.to_str().expect("utf-8 path").to_string();

            let with = |record: Option<SameBuildCli>| attest_with(Some(&token), |_| Ok(record));
            let unrecorded = with(None);
            let recorded = with(Some(record(&nc_path_text, &nc_cdhash)));
            let mut other_hash = nc_cdhash.clone();
            other_hash[0] ^= 1;
            let modified = with(Some(record(&nc_path_text, &other_hash)));
            let elsewhere = with(Some(record("/usr/bin/true", &nc_cdhash)));
            let _ = nc.kill();
            let _ = nc.wait();

            assert!(
                matches!(unrecorded, CodeSignatureAttestation::Mismatch(_)),
                "without a record another executable is refused: {unrecorded:?}"
            );
            assert_eq!(recorded, CodeSignatureAttestation::SameSigner);
            assert!(
                matches!(modified, CodeSignatureAttestation::Mismatch(_)),
                "a different cdhash is refused: {modified:?}"
            );
            assert!(
                matches!(elsewhere, CodeSignatureAttestation::Mismatch(_)),
                "a record naming another path is refused: {elsewhere:?}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::same_team_requirement;

    #[test]
    fn the_requirement_names_exactly_a_well_formed_team() {
        assert_eq!(
            same_team_requirement("ABCDE12345").as_deref(),
            Some("anchor apple generic and certificate leaf[subject.OU] = \"ABCDE12345\"")
        );
        for malformed in [
            "",
            "abcde12345",
            "ABCDE1234",
            "ABCDE123456",
            "ABCDE\"1234",
            "ABC\" or x=1",
        ] {
            assert_eq!(same_team_requirement(malformed), None, "{malformed:?}");
        }
    }
}
