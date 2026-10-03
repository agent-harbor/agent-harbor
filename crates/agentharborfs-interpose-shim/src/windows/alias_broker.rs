// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Drive-letter aliases defined inside the sandbox (`subst`,
//! `DefineDosDevice`, a drive-letter `NtCreateSymbolicLinkObject`).
//!
//! `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2 virtualizes such
//! an alias as an entry in the session's private device map (§ 5.8), owned by
//! the session: the launcher's alias broker
//! (`ah_sandbox_windows::drive_alias_broker`) creates it in the private
//! directory and holds it until it is removed or the session ends. This
//! module is the shim's side: it turns each call into an
//! [`AliasRequest`] for the broker, and it tells the classifier's alias cache
//! (`resolve_aliased_drive_path` in `mod.rs`) when what it cached may have
//! gone stale.
//!
//! Without a broker — the measurement-only posture with the § 5.8 safety net
//! off, which has no private device map — there is nowhere private to put an
//! alias: `DefineDosDevice` would reach CSRSS and the host's map. The request
//! is refused with `ERROR_ACCESS_DENIED` there (§ 2.1).

use ah_win_device_map::alias::{AliasRequest, ENV_ALIAS_BROKER_PIPE, ENV_ALIAS_GENERATION};
use once_cell::sync::OnceCell;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};

/// `ERROR_ACCESS_DENIED`.
pub(crate) const ERROR_ACCESS_DENIED: u32 = 5;
/// `ERROR_GEN_FAILURE` — the broker could not be reached.
pub(crate) const ERROR_GEN_FAILURE: u32 = 31;
/// `ERROR_INVALID_PARAMETER`.
pub(crate) const ERROR_INVALID_PARAMETER: u32 = 87;

static PIPE: OnceCell<Option<String>> = OnceCell::new();

/// The session's alias broker, when the launcher started one.
pub(crate) fn broker_pipe() -> Option<&'static str> {
    PIPE.get_or_init(|| {
        std::env::var(ENV_ALIAS_BROKER_PIPE)
            .ok()
            .filter(|p| p.starts_with(r"\\.\pipe\"))
    })
    .as_deref()
}

/// Send `request` to the broker; the Win32 error code the call reports
/// (`0` on success). An unreachable broker is `ERROR_GEN_FAILURE`.
pub(crate) fn send(request: &AliasRequest) -> u32 {
    let Some(pipe) = broker_pipe() else {
        return ERROR_ACCESS_DENIED;
    };
    // The pipe I/O must not re-enter this shim's own file hooks.
    let _guard = stackable_hooks::HookGuard::new();
    let result = (|| -> std::io::Result<u32> {
        let mut stream = agentharborfs_daemon::named_pipe::SyncNamedPipeStream::connect(pipe)?;
        stream.write_all(&request.encode())?;
        stream.flush()?;
        let mut reply = [0u8; 4];
        stream.read_exact(&mut reply)?;
        Ok(u32::from_le_bytes(reply))
    })();
    let code = match result {
        Ok(code) => code,
        Err(e) => {
            super::log::log_line_unconditional(&format!(
                "drive-alias broker {pipe} unreachable: {e}"
            ));
            ERROR_GEN_FAILURE
        }
    };
    // Whatever happened, this process's view of the letter may be stale.
    super::invalidate_drive_alias_cache();
    code
}

/// How long the classifier may trust what it cached about drive letters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AliasEpoch {
    /// No broker: nothing inside the session can define an alias, so a
    /// letter resolves the same way for the life of the process.
    Stable,
    /// The broker's generation: valid until it changes.
    Generation(u64),
    /// A broker without a readable generation: do not cache.
    Uncacheable,
}

/// Address of the broker's mapped generation counter (0: none).
static GENERATION_VIEW: OnceCell<usize> = OnceCell::new();

fn generation_view() -> usize {
    *GENERATION_VIEW.get_or_init(|| {
        use windows_sys::Win32::System::Memory::{FILE_MAP_READ, MapViewOfFile, OpenFileMappingW};
        let Ok(name) = std::env::var(ENV_ALIAS_GENERATION) else {
            return 0;
        };
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is NUL-terminated. The section handle is
        // deliberately kept open for the life of the process (the view needs
        // it to stay mapped only until unmapped, but it is never unmapped).
        unsafe {
            let section = OpenFileMappingW(FILE_MAP_READ, 0, wide.as_ptr());
            if section.is_null() {
                return 0;
            }
            let view = MapViewOfFile(section, FILE_MAP_READ, 0, 0, 8);
            view.Value as usize
        }
    })
}

/// The current [`AliasEpoch`].
pub(crate) fn epoch() -> AliasEpoch {
    if broker_pipe().is_none() {
        return AliasEpoch::Stable;
    }
    match generation_view() {
        0 => AliasEpoch::Uncacheable,
        // SAFETY: a live, read-only, 8-byte-aligned view of the broker's
        // `AtomicU64` (sections are page-aligned).
        view => {
            AliasEpoch::Generation(unsafe { (*(view as *const AtomicU64)).load(Ordering::SeqCst) })
        }
    }
}

/// Is a drive-letter object name the caller passes to
/// `NtCreateSymbolicLinkObject` (fully qualified: its root directory's name
/// joined with the relative name) in **this session's** private device map?
///
/// `\??\X:` and `\DosDevices\X:` name the caller's own device map when the
/// shim has bound it; the private directory's absolute name names it from
/// anywhere. Everything else — `\GLOBAL??\X:`, the logon session's
/// `\Sessions\0\DosDevices\<luid>\X:`, any other directory — is not.
pub(crate) fn names_session_map(full_name: &str, bound: bool, directory: Option<&str>) -> bool {
    let Some((parent, leaf)) = full_name.rsplit_once('\\') else {
        return false;
    };
    if ah_win_device_map::alias::drive_letter_of_device_name(leaf).is_none() {
        return false;
    }
    if bound && (parent.eq_ignore_ascii_case(r"\??") || parent.eq_ignore_ascii_case(r"\DosDevices"))
    {
        return true;
    }
    directory.is_some_and(|d| d.trim_end_matches('\\').eq_ignore_ascii_case(parent))
}

/// The NTSTATUS a drive-letter `NtCreateSymbolicLinkObject` reports for the
/// broker's Win32 `code`.
pub(crate) fn ntstatus_for(code: u32) -> i32 {
    match code {
        0 => 0,
        5 => 0xC000_0022_u32 as i32,   // STATUS_ACCESS_DENIED
        87 => 0xC000_000D_u32 as i32,  // STATUS_INVALID_PARAMETER
        183 => 0xC000_0035_u32 as i32, // STATUS_OBJECT_NAME_COLLISION
        32 => 0xC000_0043_u32 as i32,  // STATUS_SHARING_VIOLATION
        _ => 0xC000_0001_u32 as i32,   // STATUS_UNSUCCESSFUL
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_sessions_own_map_is_the_session_map() {
        let dir = Some(r"\Sessions\0\DosDevices\00000000-0001\ah-sandbox-7");
        assert!(names_session_map(r"\??\X:", true, dir));
        assert!(names_session_map(r"\DosDevices\x:", true, dir));
        assert!(names_session_map(
            r"\Sessions\0\DosDevices\00000000-0001\ah-sandbox-7\Q:",
            false,
            dir
        ));
        // Unbound, `\??` is the logon session's map — the host's.
        assert!(!names_session_map(r"\??\X:", false, dir));
        assert!(!names_session_map(r"\GLOBAL??\X:", true, dir));
        assert!(!names_session_map(
            r"\Sessions\0\DosDevices\00000000-0001\X:",
            true,
            dir
        ));
        assert!(!names_session_map(r"\BaseNamedObjects\X:", true, dir));
        assert!(!names_session_map(r"\??\COM5", true, dir));
        assert!(!names_session_map("X:", true, dir));
    }

    #[test]
    fn broker_codes_map_to_the_statuses_the_object_manager_reports() {
        assert_eq!(ntstatus_for(0), 0);
        assert_eq!(ntstatus_for(5) as u32, 0xC000_0022);
        assert_eq!(ntstatus_for(183) as u32, 0xC000_0035);
        assert_eq!(ntstatus_for(87) as u32, 0xC000_000D);
        assert_eq!(ntstatus_for(31) as u32, 0xC000_0001);
    }
}
