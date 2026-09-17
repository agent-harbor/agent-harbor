// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FUSE preflight capability probe.
//!
//! Determines, at runtime, whether this host can successfully mount an AgentHarborFS
//! FUSE filesystem with the options the daemon actually requests — most
//! importantly `allow_other`, which AgentHarborFS sets so that sandboxed agent
//! processes (potentially running under a different uid) can see the mount.
//!
//! On Linux, `allow_other`/`allow_root` are only honored by `fusermount` when
//! the caller is root **or** `user_allow_other` is enabled in `/etc/fuse.conf`.
//! A host that lacks that line cannot mount AgentHarborFS in its default
//! configuration, and the mount fails with:
//!
//! ```text
//! fusermount3: option allow_other only allowed if 'user_allow_other' is set in /etc/fuse.conf
//! ```
//!
//! This probe is the single source of truth consumed by:
//!   * `ah health` — surfaces a clear diagnostic + remediation;
//!   * `scripts/run-test-suite.sh` — exports `AH_TEST_FUSE_UNAVAILABLE` so
//!     FUSE-dependent tests record a *tracked* skip rather than failing/hanging;
//!   * the agentharborfs FUSE integration tests' skip guard;
//!   * CLI surfaces (`ah agent start`, `ah sandbox`, agent launchers) that need
//!     to fail loudly with remediation when FUSE is explicitly requested.

/// Env var the test runner sets when the preflight probe determines FUSE is
/// unusable on this host. Its (non-empty) value is a short human-readable
/// reason. FUSE-dependent tests consult it via the `ci_skip_tracker` skip
/// macros so the skip is tracked and visible.
pub const FUSE_UNAVAILABLE_ENV: &str = "AH_TEST_FUSE_UNAVAILABLE";

/// Outcome of a FUSE preflight probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FusePreflight {
    /// `true` when a FUSE mount with AgentHarborFS's default options (`allow_other`)
    /// is expected to succeed on this host.
    pub usable: bool,
    /// Human-readable reason when `!usable` (suitable for skip records and
    /// diagnostics). `None` when usable.
    pub reason: Option<String>,
    /// Concrete remediation steps when `!usable`. `None` when usable.
    pub remediation: Option<String>,
}

impl FusePreflight {
    fn ok() -> Self {
        Self {
            usable: true,
            reason: None,
            remediation: None,
        }
    }

    fn unusable(reason: impl Into<String>, remediation: impl Into<String>) -> Self {
        Self {
            usable: false,
            reason: Some(reason.into()),
            remediation: Some(remediation.into()),
        }
    }

    /// A one-line summary combining reason and remediation, for logs/skips.
    pub fn summary(&self) -> Option<String> {
        match (&self.reason, &self.remediation) {
            (Some(r), Some(fix)) => Some(format!("{r}. Remediation: {fix}")),
            (Some(r), None) => Some(r.clone()),
            _ => None,
        }
    }
}

/// Probe whether AgentHarborFS can mount a FUSE filesystem on this host with its
/// default options.
pub fn probe() -> FusePreflight {
    probe_impl()
}

/// Returns `Some(reason)` if FUSE is unusable on this host, or `None` if it is
/// expected to work. Honors the `AH_TEST_FUSE_UNAVAILABLE` env var first (set
/// by the test runner's startup probe) so individual tests and the live probe
/// agree without each having to re-run the full check.
pub fn unavailable_reason() -> Option<String> {
    if let Ok(detail) = std::env::var(FUSE_UNAVAILABLE_ENV) {
        if !detail.is_empty() {
            return Some(detail);
        }
    }
    probe().summary()
}

#[cfg(target_os = "linux")]
fn probe_impl() -> FusePreflight {
    use std::path::Path;

    if !Path::new("/dev/fuse").exists() {
        return FusePreflight::unusable(
            "/dev/fuse is missing (FUSE kernel module not available)",
            "Load the kernel module with `modprobe fuse`, or run on a host with FUSE support.",
        );
    }

    if std::fs::OpenOptions::new().read(true).write(true).open("/dev/fuse").is_err() {
        return FusePreflight::unusable(
            "/dev/fuse exists but is not readable/writable by the current user",
            "Add your user to the `fuse` group (or adjust /dev/fuse permissions) and re-login.",
        );
    }

    // AgentHarborFS mounts with `allow_other`. On Linux that is only permitted for
    // root, or when `/etc/fuse.conf` enables `user_allow_other`.
    let is_root = unsafe { libc::geteuid() } == 0;
    if !is_root && !user_allow_other_enabled() {
        return FusePreflight::unusable(
            "AgentHarborFS mounts use `allow_other`, but `user_allow_other` is not enabled in /etc/fuse.conf and this process is not root",
            "Enable it by uncommenting (or adding) a `user_allow_other` line in /etc/fuse.conf. \
             On a Nix-managed host set `programs.fuse.userAllowOther = true;` (NixOS) and rebuild, \
             then re-run.",
        );
    }

    FusePreflight::ok()
}

/// Returns true if `/etc/fuse.conf` contains an active (uncommented)
/// `user_allow_other` directive.
#[cfg(target_os = "linux")]
fn user_allow_other_enabled() -> bool {
    match std::fs::read_to_string("/etc/fuse.conf") {
        Ok(contents) => contents.lines().any(|line| {
            let trimmed = line.trim();
            !trimmed.starts_with('#')
                && trimmed.split_whitespace().next() == Some("user_allow_other")
        }),
        Err(_) => false,
    }
}

#[cfg(target_os = "macos")]
fn probe_impl() -> FusePreflight {
    use std::path::Path;

    if Path::new("/Library/Filesystems/macfuse.fs").exists()
        || Path::new("/Library/Filesystems/fuse-t.fs").exists()
    {
        FusePreflight::ok()
    } else {
        FusePreflight::unusable(
            "macFUSE/FUSE-T is not installed",
            "Install with `brew install --cask macfuse` and reboot to enable the system extension.",
        )
    }
}

/// On Windows, the `agentharborfs-fuse` provider name is a cross-platform alias
/// for "AgentHarborFS using the kernel-mount overlay backend", which is **WinFsp**
/// on Windows (see `crates/ah-cli/src/sandbox.rs` where the `AgentHarborFsFuse`
/// arm's docstring pins this contract).  A "FUSE" preflight on Windows must
/// therefore probe for **WinFsp**, not fail hard as "FUSE unsupported"
/// (which was the state that made `ah agent sandbox --fs-snapshots
/// agentharborfs-fuse` unreachable on Windows).
///
/// WinFsp's installer drops a launcher exe (`launcher-x64.exe` on x64,
/// `launcher-a64.exe` on arm64) plus a registry key at
/// `HKLM\SOFTWARE\WOW6432Node\WinFsp\InstallDir` (or `HKLM\SOFTWARE\WinFsp`).
/// The registry key is the definitive signal; fall back to a Program Files
/// probe when it isn't present.  Mirrors the detection in
/// `bench/ah_bench.py::_agentharborfs_fuse_available`.
#[cfg(target_os = "windows")]
fn probe_impl() -> FusePreflight {
    use std::path::PathBuf;

    fn arch_launcher_name() -> &'static str {
        // arm64 tag `a64`, everything else `x64` — matches the WinFsp
        // installer's naming.
        match std::env::consts::ARCH {
            "aarch64" => "launcher-a64.exe",
            _ => "launcher-x64.exe",
        }
    }

    let launcher = arch_launcher_name();

    // Registry lookup — WOW6432Node holds the definitive InstallDir on
    // 64-bit hosts (WinFsp registers its keys under the 32-bit view).
    let reg_paths = [r"SOFTWARE\WOW6432Node\WinFsp", r"SOFTWARE\WinFsp"];
    for subkey in reg_paths {
        if let Some(install_dir) = read_winfsp_install_dir(subkey) {
            let candidate = PathBuf::from(&install_dir).join("bin").join(launcher);
            if candidate.exists() {
                return FusePreflight::ok();
            }
        }
    }

    // Program Files fallback.
    for env_var in ["PROGRAMFILES(X86)", "PROGRAMFILES"] {
        if let Ok(base) = std::env::var(env_var) {
            let candidate = PathBuf::from(base).join("WinFsp").join("bin").join(launcher);
            if candidate.exists() {
                return FusePreflight::ok();
            }
        }
    }

    FusePreflight::unusable(
        "WinFsp is not installed (required to mount AgentHarborFS on Windows — the \
         cross-platform `agentharborfs-fuse` provider maps to WinFsp on this host)",
        "Install WinFsp from https://winfsp.dev/ (or run `just diy-sync-windows` \
         to install it via the DIY toolchain).",
    )
}

/// Read `InstallDir` from `HKLM\<subkey>`.  Returns `None` on any failure
/// (missing key, missing value, or wrong value type).  Uses raw Win32 rather
/// than the `winreg` crate to keep this preflight probe dependency-free.
#[cfg(target_os = "windows")]
fn read_winfsp_install_dir(subkey: &str) -> Option<String> {
    use std::ffi::OsString;
    use std::iter::once;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    // Bind the Win32 API surface via the `windows-sys` crate re-exported by
    // `windows`, if available; otherwise fall back to raw FFI.  The crate is
    // already in the dep graph via other Windows-only crates, but this
    // module compiles standalone, so declare the extern block locally.
    #[allow(non_snake_case)]
    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            hkey: isize,
            lpSubKey: *const u16,
            ulOptions: u32,
            samDesired: u32,
            phkResult: *mut isize,
        ) -> i32;
        fn RegQueryValueExW(
            hKey: isize,
            lpValueName: *const u16,
            lpReserved: *mut u32,
            lpType: *mut u32,
            lpData: *mut u8,
            lpcbData: *mut u32,
        ) -> i32;
        fn RegCloseKey(hkey: isize) -> i32;
    }
    const HKEY_LOCAL_MACHINE: isize = 0x80000002_u32 as i32 as isize;
    const KEY_READ: u32 = 0x20019;
    const ERROR_SUCCESS: i32 = 0;
    const REG_SZ: u32 = 1;
    const REG_EXPAND_SZ: u32 = 2;

    let subkey_wide: Vec<u16> = std::ffi::OsStr::new(subkey).encode_wide().chain(once(0)).collect();
    let value_wide: Vec<u16> =
        std::ffi::OsStr::new("InstallDir").encode_wide().chain(once(0)).collect();

    let mut hkey: isize = 0;
    // SAFETY: FFI call to advapi32 with valid null-terminated wide strings
    // and out-pointers.  We check the error code before dereferencing.
    let rc = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            subkey_wide.as_ptr(),
            0,
            KEY_READ,
            &mut hkey,
        )
    };
    if rc != ERROR_SUCCESS {
        return None;
    }
    struct Guard(isize);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }
    let _guard = Guard(hkey);

    // First query the size.
    let mut cb: u32 = 0;
    let mut ty: u32 = 0;
    // SAFETY: valid handle, valid pointer to value name, and null data
    // pointer to request size.
    let rc = unsafe {
        RegQueryValueExW(
            hkey,
            value_wide.as_ptr(),
            std::ptr::null_mut(),
            &mut ty,
            std::ptr::null_mut(),
            &mut cb,
        )
    };
    if rc != ERROR_SUCCESS || (ty != REG_SZ && ty != REG_EXPAND_SZ) || cb == 0 {
        return None;
    }

    let mut buf = vec![0u8; cb as usize];
    let mut cb_read: u32 = cb;
    // SAFETY: buffer is allocated to hold cb bytes.
    let rc = unsafe {
        RegQueryValueExW(
            hkey,
            value_wide.as_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            buf.as_mut_ptr(),
            &mut cb_read,
        )
    };
    if rc != ERROR_SUCCESS {
        return None;
    }

    // Reinterpret as UTF-16 code units (little-endian on Windows), trim
    // trailing NUL terminator(s).
    let ucs: Vec<u16> = buf
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&u| u != 0)
        .collect();
    let os = OsString::from_wide(&ucs);
    os.into_string().ok()
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn probe_impl() -> FusePreflight {
    FusePreflight::unusable(
        "FUSE-backed AgentHarborFS is not supported on this platform",
        "Use a Linux or macOS host for the FUSE backend.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_is_some_when_unusable() {
        let p = FusePreflight::unusable("nope", "do x");
        assert_eq!(p.summary().as_deref(), Some("nope. Remediation: do x"));
        assert!(!p.usable);
    }

    #[test]
    fn summary_is_none_when_usable() {
        assert!(FusePreflight::ok().summary().is_none());
    }
}
