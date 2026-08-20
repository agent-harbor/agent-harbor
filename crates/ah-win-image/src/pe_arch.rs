// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Machine-architecture detection for Windows PE images.
//!
//! # Why the sandbox needs this
//!
//! Every isolation property the Windows sandbox enforces in user mode —
//! the network policy in `ah-sandbox-interpose-shim/src/hooks_net.rs`, the
//! process-visibility filtering in `hooks_proc.rs`, the path policy in
//! `hooks_fs.rs` — is installed by loading a shim DLL into the sandboxed
//! process with Detours.
//!
//! **A DLL can only be loaded into a process of the same bitness.** When a
//! 64-bit `ah` launches a 32-bit child (very common: `scoop`'s launcher
//! shims are all `PE32` i386 stubs, and so are many vendor-supplied
//! `foo.exe` wrappers), `DetourCreateProcessWithDllsW` cannot load the
//! 64-bit shim into it. The injection fails *quietly* — the child starts
//! normally, just with no hooks — and because the launcher then spawns the
//! real agent, the entire descendant tree runs unhooked.
//!
//! That is an isolation bypass, not a degraded mode: the sandbox would
//! report a `NetworkIsolated` profile while the process tree has the
//! host's full network. Callers use [`executable_arch`] to detect the
//! mismatch up front so they can fail closed instead — or resolve the stub
//! with [`crate::launcher_stub`] and start its real target directly.
//!
//! # Format reference
//!
//! The `Machine` field lives in the COFF file header, which the PE
//! signature at `e_lfanew` points at:
//!
//! - `IMAGE_DOS_HEADER.e_lfanew` is a 4-byte LE offset at 0x3C.
//! - At `e_lfanew` sits `"PE\0\0"`, immediately followed by
//!   `IMAGE_FILE_HEADER`, whose first 2 bytes are `Machine`.
//!
//! See "PE Format" §"COFF File Header (Object and Image)":
//! <https://learn.microsoft.com/en-us/windows/win32/debug/pe-format#coff-file-header-object-and-image>

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// `IMAGE_FILE_MACHINE_*` values the sandbox distinguishes.
///
/// Only the bitness matters for injection, so ARM and x86 variants of the
/// same width collapse into the same variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutableArch {
    /// A 32-bit image (`i386`, `ARM`, `THUMB`, `ARMNT`).
    Bits32,
    /// A 64-bit image (`AMD64`, `IA64`, `ARM64`).
    Bits64,
    /// A recognized PE whose machine value is none of the above.
    Unknown(u16),
}

impl ExecutableArch {
    /// Whether a shim DLL built for `host_is_64bit` can be loaded into a
    /// process started from this image.
    ///
    /// `Unknown` machine types are treated as INCOMPATIBLE: an unrecognized
    /// image is exactly the case where guessing "it'll probably work" would
    /// silently skip enforcement.
    pub fn accepts_dll_for_host(self, host_is_64bit: bool) -> bool {
        match self {
            ExecutableArch::Bits64 => host_is_64bit,
            ExecutableArch::Bits32 => !host_is_64bit,
            ExecutableArch::Unknown(_) => false,
        }
    }
}

// IMAGE_FILE_MACHINE_* constants (winnt.h).
const IMAGE_FILE_MACHINE_I386: u16 = 0x014c;
const IMAGE_FILE_MACHINE_ARM: u16 = 0x01c0;
const IMAGE_FILE_MACHINE_THUMB: u16 = 0x01c2;
const IMAGE_FILE_MACHINE_ARMNT: u16 = 0x01c4;
const IMAGE_FILE_MACHINE_IA64: u16 = 0x0200;
const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
const IMAGE_FILE_MACHINE_ARM64: u16 = 0xaa64;

/// Classify a raw `IMAGE_FILE_HEADER.Machine` value.
pub fn arch_from_machine(machine: u16) -> ExecutableArch {
    match machine {
        IMAGE_FILE_MACHINE_I386
        | IMAGE_FILE_MACHINE_ARM
        | IMAGE_FILE_MACHINE_THUMB
        | IMAGE_FILE_MACHINE_ARMNT => ExecutableArch::Bits32,
        IMAGE_FILE_MACHINE_AMD64 | IMAGE_FILE_MACHINE_IA64 | IMAGE_FILE_MACHINE_ARM64 => {
            ExecutableArch::Bits64
        }
        other => ExecutableArch::Unknown(other),
    }
}

/// Read the machine type of the PE image at `path`.
///
/// Returns `Ok(None)` when the file is readable but is not a PE image at
/// all (no `MZ` magic, no `PE\0\0` signature, truncated headers). Callers
/// get `Err` only for I/O failures.
///
/// A non-PE "executable" reaching here is normal on Windows: the command
/// may be a `.bat`/`.cmd` script, which `CreateProcess` runs through
/// `cmd.exe`. Those cases are reported as `None` so the caller can apply
/// its own policy rather than being told a wrong architecture.
pub fn executable_arch(path: &Path) -> std::io::Result<Option<ExecutableArch>> {
    let mut file = std::fs::File::open(path)?;

    let mut dos_magic = [0u8; 2];
    if file.read_exact(&mut dos_magic).is_err() || &dos_magic != b"MZ" {
        return Ok(None);
    }

    // e_lfanew: 4-byte LE offset of the PE signature, at 0x3C.
    file.seek(SeekFrom::Start(0x3C))?;
    let mut e_lfanew_bytes = [0u8; 4];
    if file.read_exact(&mut e_lfanew_bytes).is_err() {
        return Ok(None);
    }
    let e_lfanew = u32::from_le_bytes(e_lfanew_bytes);

    file.seek(SeekFrom::Start(u64::from(e_lfanew)))?;
    // "PE\0\0" signature (4 bytes) then IMAGE_FILE_HEADER.Machine (2 bytes).
    let mut head = [0u8; 6];
    if file.read_exact(&mut head).is_err() || &head[..4] != b"PE\0\0" {
        return Ok(None);
    }

    let machine = u16::from_le_bytes([head[4], head[5]]);
    Ok(Some(arch_from_machine(machine)))
}

/// Whether the currently running process is 64-bit.
///
/// Used as the bitness of any shim DLL this build produces: `ah` and its
/// shims are built from one workspace for one target triple.
pub const fn host_is_64bit() -> bool {
    cfg!(target_pointer_width = "64")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_known_machine_values() {
        assert_eq!(
            arch_from_machine(IMAGE_FILE_MACHINE_I386),
            ExecutableArch::Bits32
        );
        assert_eq!(
            arch_from_machine(IMAGE_FILE_MACHINE_ARMNT),
            ExecutableArch::Bits32
        );
        assert_eq!(
            arch_from_machine(IMAGE_FILE_MACHINE_AMD64),
            ExecutableArch::Bits64
        );
        assert_eq!(
            arch_from_machine(IMAGE_FILE_MACHINE_ARM64),
            ExecutableArch::Bits64
        );
        assert_eq!(arch_from_machine(0x1234), ExecutableArch::Unknown(0x1234));
    }

    /// The whole point of this module: a 32-bit child must NOT be reported
    /// as able to load a 64-bit shim, and an unrecognized image must fail
    /// closed rather than optimistically pass.
    #[test]
    fn dll_compatibility_is_bitness_exact_and_fails_closed() {
        assert!(ExecutableArch::Bits64.accepts_dll_for_host(true));
        assert!(!ExecutableArch::Bits32.accepts_dll_for_host(true));
        assert!(ExecutableArch::Bits32.accepts_dll_for_host(false));
        assert!(!ExecutableArch::Bits64.accepts_dll_for_host(false));
        assert!(!ExecutableArch::Unknown(0x1234).accepts_dll_for_host(true));
        assert!(!ExecutableArch::Unknown(0x1234).accepts_dll_for_host(false));
    }

    #[test]
    fn non_pe_file_reports_none() {
        let dir = tempfile::tempdir().expect("temp dir");

        let script = dir.path().join("run.cmd");
        std::fs::write(&script, b"@echo off\r\necho hi\r\n").expect("write script");
        assert_eq!(executable_arch(&script).expect("read script"), None);

        // `MZ` present but no PE signature — a DOS-only stub.
        let dos_only = dir.path().join("dos.exe");
        let mut bytes = vec![0u8; 0x80];
        bytes[0] = b'M';
        bytes[1] = b'Z';
        bytes[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        std::fs::write(&dos_only, &bytes).expect("write dos stub");
        assert_eq!(executable_arch(&dos_only).expect("read dos stub"), None);
    }

    #[test]
    fn missing_file_is_an_io_error() {
        let dir = tempfile::tempdir().expect("temp dir");
        assert!(executable_arch(&dir.path().join("nope.exe")).is_err());
    }

    /// Check the parser against the host's actual test binary. Windows test
    /// artifacts must be PE images of the host's bitness; executables built
    /// for other hosts must be rejected as non-PE.
    #[test]
    fn current_executable_has_expected_host_format() {
        use std::io::Write as _;
        use std::time::{SystemTime, UNIX_EPOCH};

        struct FailureLog(std::path::PathBuf);

        impl Drop for FailureLog {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    let size =
                        std::fs::metadata(&self.0).map(|metadata| metadata.len()).unwrap_or(0);
                    let _ = writeln!(
                        std::io::stderr().lock(),
                        "test log: {} ({size} bytes)",
                        self.0.display()
                    );
                }
            }
        }

        let log_directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-win-image-pe-arch");
        std::fs::create_dir_all(&log_directory).expect("create PE architecture test log directory");
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before Unix epoch")
            .as_nanos();
        let failure_log = FailureLog(log_directory.join(format!(
            "current-executable-host-format-{}-{timestamp}.log",
            std::process::id()
        )));
        let mut log = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&failure_log.0)
            .expect("create unique PE architecture test log");

        let exe = std::env::current_exe().expect("current exe");
        writeln!(
            log,
            "executable={} host_os={} pointer_width={}",
            exe.display(),
            std::env::consts::OS,
            usize::BITS
        )
        .expect("write PE architecture test log");
        log.flush().expect("flush PE architecture test log");

        let observed = executable_arch(&exe).expect("read current exe");
        writeln!(log, "observed={observed:?}").expect("write PE architecture test result");
        log.flush().expect("flush PE architecture test result");

        #[cfg(windows)]
        assert_eq!(
            observed,
            Some(if host_is_64bit() {
                ExecutableArch::Bits64
            } else {
                ExecutableArch::Bits32
            }),
            "the running Windows test binary must be a PE image matching the host bitness"
        );

        #[cfg(not(windows))]
        assert_eq!(
            observed, None,
            "the running non-Windows test binary must be rejected as non-PE"
        );
    }

    /// Synthesize a minimal 32-bit PE header and prove it is detected as
    /// incompatible with a 64-bit shim. This is the exact condition that
    /// silently disabled sandbox enforcement for launcher stubs.
    #[test]
    fn synthetic_32bit_pe_is_rejected_for_64bit_shim() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("stub32.exe");

        let pe_offset: u32 = 0x80;
        let mut bytes = vec![0u8; pe_offset as usize + 8];
        bytes[0] = b'M';
        bytes[1] = b'Z';
        bytes[0x3C..0x40].copy_from_slice(&pe_offset.to_le_bytes());
        let off = pe_offset as usize;
        bytes[off..off + 4].copy_from_slice(b"PE\0\0");
        bytes[off + 4..off + 6].copy_from_slice(&IMAGE_FILE_MACHINE_I386.to_le_bytes());
        std::fs::write(&path, &bytes).expect("write stub");

        let arch = executable_arch(&path).expect("read stub").expect("stub is a PE");
        assert_eq!(arch, ExecutableArch::Bits32);
        assert!(
            !arch.accepts_dll_for_host(true),
            "a 32-bit image must never be reported as able to load a 64-bit shim"
        );
    }
}
