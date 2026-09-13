// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore dylinker dyld macho cputype cpusubtype ncmds sizeofcmds cmdsize
// cspell:ignore superblob feedfacf cffaedfe feedface cefaedfe cafebabe bebafeca
// cspell:ignore linkedit notarize entitlements CIGAM CSMAGIC CSSLOT

//! SBI-macOS (Tier 1) — minimal, dependency-free Mach-O sniff used to decide
//! whether a macOS target binary is **DYLD-injection-immune** — i.e. a
//! `DYLD_INSERT_LIBRARIES` interpose of the command-trace / AgentHarborFS shim will be
//! silently ignored — so the caller can fail loud → ACP instead of leaking the
//! agent's file/command I/O to the host FS.
//!
//! This is the macOS analogue of [`crate::elf_sniff`] (the ELF `PT_INTERP`
//! sniff). A macOS binary is DYLD-injection-immune when either:
//!
//! * it is **statically linked** — no `LC_LOAD_DYLINKER` load command, so the
//!   kernel jumps straight to the entry point, `dyld` never runs, and
//!   `DYLD_INSERT_LIBRARIES` is inert (the exact static-binary case, and how Go
//!   binaries ship); or
//! * it uses the **hardened runtime** (code-signing `CS_RUNTIME` flag) — the
//!   loader ignores `DYLD_*` unless the binary also carries the
//!   `com.apple.security.cs.allow-dyld-environment-variables` entitlement.
//!
//! For the hardened case we treat the binary as immune **without** further
//! parsing the entitlements blob: over-reporting immunity only routes an agent
//! to the (safe) ACP fallback, whereas under-reporting would let its writes
//! silently leak — so we err toward the fail-loud side. See
//! `Static-Binary-Command-Interception.macOS.md` for the full strategy.
//!
//! Pure byte-level parser (no `libc`), so it compiles and runs on every host;
//! the guard it feeds is macOS-only, but the parser is unit-testable anywhere.

/// Mach-O magic numbers (as read little-endian from the file's first 4 bytes).
const MH_MAGIC_64: u32 = 0xFEED_FACF; // 64-bit, host-endian
const MH_CIGAM_64: u32 = 0xCFFA_EDFE; // 64-bit, byte-swapped
const MH_MAGIC_32: u32 = 0xFEED_FACE; // 32-bit, host-endian
const MH_CIGAM_32: u32 = 0xCEFA_EDFE; // 32-bit, byte-swapped
const FAT_MAGIC: u32 = 0xCAFE_BABE; // universal (big-endian header)
const FAT_CIGAM: u32 = 0xBEBA_FECA;
const FAT_MAGIC_64: u32 = 0xCAFE_BABF;
const FAT_CIGAM_64: u32 = 0xBFBA_FECA;

/// Load-command types we care about.
const LC_LOAD_DYLINKER: u32 = 0x0000_000e;
const LC_CODE_SIGNATURE: u32 = 0x0000_001d;

/// Code-signing `CS_RUNTIME` flag (hardened runtime) in the CodeDirectory.
const CS_RUNTIME: u32 = 0x0001_0000;
/// Code-signature SuperBlob / CodeDirectory magics (big-endian on disk).
const CSMAGIC_EMBEDDED_SIGNATURE: u32 = 0xFADE_0CC0;
const CSMAGIC_CODEDIRECTORY: u32 = 0xFADE_0C02;

/// Returns `true` iff `path` is a Mach-O that a `DYLD_INSERT_LIBRARIES` interpose
/// cannot load into (statically linked, or hardened runtime). A file we cannot
/// read or parse is reported **not** immune (fail-safe toward the unchanged
/// `DYLD_INSERT_LIBRARIES` path), exactly as [`crate::elf_sniff`] does for ELFs.
#[must_use]
pub fn is_dyld_immune(path: &std::path::Path) -> bool {
    match std::fs::read(path) {
        Ok(bytes) => parse_is_dyld_immune(&bytes).unwrap_or(false),
        Err(_) => false,
    }
}

/// The classification result for a parsed Mach-O slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MachoInfo {
    /// The Mach-O carries an `LC_LOAD_DYLINKER` (dynamically linked).
    pub has_dylinker: bool,
    /// The Mach-O's code signature sets `CS_RUNTIME` (hardened runtime).
    pub hardened_runtime: bool,
}

impl MachoInfo {
    /// DYLD-injection-immune iff static (no dylinker) or hardened runtime.
    #[must_use]
    pub fn is_dyld_immune(self) -> bool {
        !self.has_dylinker || self.hardened_runtime
    }
}

/// Parse `bytes` (a Mach-O or fat binary) and report DYLD-immunity. Returns
/// `None` if the bytes are not a Mach-O we understand (caller treats as
/// not-immune).
#[must_use]
pub fn parse_is_dyld_immune(bytes: &[u8]) -> Option<bool> {
    parse_macho_info(bytes).map(MachoInfo::is_dyld_immune)
}

/// Parse `bytes` into a [`MachoInfo`], walking a fat/universal wrapper to its
/// first slice. `None` if not a recognizable Mach-O.
#[must_use]
pub fn parse_macho_info(bytes: &[u8]) -> Option<MachoInfo> {
    let magic = read_u32_le(bytes, 0)?;
    match magic {
        FAT_MAGIC | FAT_CIGAM | FAT_MAGIC_64 | FAT_CIGAM_64 => {
            // Fat header + arch entries are big-endian. Use the FIRST slice's
            // offset (any slice suffices for the dylinker/hardened decision — a
            // universal binary is built from the same link recipe per arch).
            let is64 = magic == FAT_MAGIC_64 || magic == FAT_CIGAM_64;
            let nfat = read_u32_be(bytes, 4)?;
            if nfat == 0 {
                return None;
            }
            // fat_arch: cputype(4) cpusubtype(4) offset(4) size(4) align(4)  [32-bit]
            // fat_arch_64: cputype(4) cpusubtype(4) offset(8) size(8) align(4) reserved(4)
            let off = if is64 {
                read_u64_be(bytes, 8 + 8)? as usize // offset field of first entry
            } else {
                read_u32_be(bytes, 8 + 8)? as usize
            };
            let slice = bytes.get(off..)?;
            parse_thin_macho(slice)
        }
        MH_MAGIC_64 | MH_CIGAM_64 | MH_MAGIC_32 | MH_CIGAM_32 => parse_thin_macho(bytes),
        _ => None,
    }
}

/// Parse a single (thin) Mach-O image.
fn parse_thin_macho(bytes: &[u8]) -> Option<MachoInfo> {
    let magic = read_u32_le(bytes, 0)?;
    let (is64, swapped) = match magic {
        MH_MAGIC_64 => (true, false),
        MH_CIGAM_64 => (true, true),
        MH_MAGIC_32 => (false, false),
        MH_CIGAM_32 => (false, true),
        _ => return None,
    };
    // mach_header[_64]: magic(4) cputype(4) cpusubtype(4) filetype(4) ncmds(4)
    //                   sizeofcmds(4) flags(4) [reserved(4) only on 64-bit]
    let ncmds = read_u32_endian(bytes, 16, swapped)?;
    let header_size = if is64 { 32 } else { 28 };

    let mut has_dylinker = false;
    let mut hardened_runtime = false;

    let mut off = header_size;
    for _ in 0..ncmds {
        let cmd = read_u32_endian(bytes, off, swapped)?;
        let cmdsize = read_u32_endian(bytes, off + 4, swapped)? as usize;
        if cmdsize < 8 || off + cmdsize > bytes.len() {
            return None; // malformed load-command table
        }
        match cmd {
            LC_LOAD_DYLINKER => has_dylinker = true,
            LC_CODE_SIGNATURE => {
                // linkedit_data_command: cmd(4) cmdsize(4) dataoff(4) datasize(4)
                if let Some(dataoff) = read_u32_endian(bytes, off + 8, swapped) {
                    if code_signature_is_hardened(bytes, dataoff as usize) {
                        hardened_runtime = true;
                    }
                }
            }
            _ => {}
        }
        off += cmdsize;
    }
    Some(MachoInfo {
        has_dylinker,
        hardened_runtime,
    })
}

/// Inspect the code-signature SuperBlob at `off` and report whether the embedded
/// CodeDirectory sets `CS_RUNTIME`. The signature blobs are **big-endian**.
fn code_signature_is_hardened(bytes: &[u8], off: usize) -> bool {
    let blob = match bytes.get(off..) {
        Some(b) => b,
        None => return false,
    };
    if read_u32_be(blob, 0) != Some(CSMAGIC_EMBEDDED_SIGNATURE) {
        return false;
    }
    let count = match read_u32_be(blob, 8) {
        Some(c) => c as usize,
        None => return false,
    };
    // SuperBlob index: after magic(4) length(4) count(4), `count` entries of
    // { type(4), offset(4) } where offset is relative to the SuperBlob start.
    for i in 0..count {
        let idx = 12 + i * 8;
        let blob_off = match read_u32_be(blob, idx + 4) {
            Some(o) => o as usize,
            None => return false,
        };
        if read_u32_be(blob, blob_off) == Some(CSMAGIC_CODEDIRECTORY) {
            // CodeDirectory: magic(4) length(4) version(4) flags(4) ...
            if let Some(flags) = read_u32_be(blob, blob_off + 12) {
                return flags & CS_RUNTIME != 0;
            }
        }
    }
    false
}

// ---- little-endian / big-endian / endian-selected u32/u64 readers ----

fn read_u32_le(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}
fn read_u32_be(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off + 4)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}
fn read_u64_be(b: &[u8], off: usize) -> Option<u64> {
    let s = b.get(off..off + 8)?;
    Some(u64::from_be_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}
/// Read a u32 that is little-endian unless `swapped` (a `MH_CIGAM*` image).
fn read_u32_endian(b: &[u8], off: usize, swapped: bool) -> Option<u32> {
    if swapped {
        read_u32_be(b, off)
    } else {
        read_u32_le(b, off)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a minimal little-endian 64-bit Mach-O with the given load commands.
    /// Each command is `(cmd, extra_bytes_after_the_8-byte-header)`.
    fn macho64(cmds: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let mut lc = Vec::new();
        for (cmd, extra) in cmds {
            let cmdsize = (8 + extra.len()) as u32;
            lc.extend_from_slice(&cmd.to_le_bytes());
            lc.extend_from_slice(&cmdsize.to_le_bytes());
            lc.extend_from_slice(extra);
        }
        let mut out = Vec::new();
        out.extend_from_slice(&MH_MAGIC_64.to_le_bytes()); // magic
        out.extend_from_slice(&0x0100_000cu32.to_le_bytes()); // cputype ARM64
        out.extend_from_slice(&0u32.to_le_bytes()); // cpusubtype
        out.extend_from_slice(&2u32.to_le_bytes()); // filetype MH_EXECUTE
        out.extend_from_slice(&(cmds.len() as u32).to_le_bytes()); // ncmds
        out.extend_from_slice(&(lc.len() as u32).to_le_bytes()); // sizeofcmds
        out.extend_from_slice(&0x0020_0000u32.to_le_bytes()); // flags (MH_PIE)
        out.extend_from_slice(&0u32.to_le_bytes()); // reserved
        out.extend_from_slice(&lc);
        out
    }

    /// A `LC_LOAD_DYLINKER` command: 8-byte header already added; extra is a
    /// name-offset (12) + the path string, padded.
    fn dylinker_cmd() -> (u32, Vec<u8>) {
        let mut extra = Vec::new();
        extra.extend_from_slice(&12u32.to_le_bytes()); // lc_str offset
        extra.extend_from_slice(b"/usr/lib/dyld\0\0\0"); // padded to 4
        (LC_LOAD_DYLINKER, extra)
    }

    #[test]
    fn dynamic_macho_is_not_immune() {
        let bytes = macho64(&[dylinker_cmd()]);
        let info = parse_macho_info(&bytes).expect("parse");
        assert!(info.has_dylinker);
        assert!(!info.hardened_runtime);
        assert!(
            !info.is_dyld_immune(),
            "a plain dynamic binary is injectable"
        );
        assert_eq!(parse_is_dyld_immune(&bytes), Some(false));
    }

    #[test]
    fn static_macho_no_dylinker_is_immune() {
        // A binary with a load command but NO LC_LOAD_DYLINKER (e.g. an
        // LC_SEGMENT_64 = 0x19) is statically linked → DYLD-immune.
        let bytes = macho64(&[(0x0000_0019, vec![0u8; 64])]);
        let info = parse_macho_info(&bytes).expect("parse");
        assert!(!info.has_dylinker);
        assert!(info.is_dyld_immune(), "no dylinker ⇒ static ⇒ DYLD-immune");
        assert_eq!(parse_is_dyld_immune(&bytes), Some(true));
    }

    #[test]
    fn hardened_runtime_dynamic_is_immune() {
        // A dynamic binary whose code signature sets CS_RUNTIME. Build a minimal
        // SuperBlob (big-endian) with one CodeDirectory whose flags = CS_RUNTIME,
        // append it, and point an LC_CODE_SIGNATURE at its file offset.
        let mut cd = Vec::new();
        cd.extend_from_slice(&CSMAGIC_CODEDIRECTORY.to_be_bytes()); // magic
        cd.extend_from_slice(&64u32.to_be_bytes()); // length
        cd.extend_from_slice(&0x0002_0400u32.to_be_bytes()); // version
        cd.extend_from_slice(&CS_RUNTIME.to_be_bytes()); // flags = CS_RUNTIME
        cd.resize(64, 0);

        let super_hdr_len = 12 + 8; // magic+length+count + one index entry
        let cd_off = super_hdr_len;
        let mut sb = Vec::new();
        sb.extend_from_slice(&CSMAGIC_EMBEDDED_SIGNATURE.to_be_bytes()); // magic
        sb.extend_from_slice(&((super_hdr_len + cd.len()) as u32).to_be_bytes()); // length
        sb.extend_from_slice(&1u32.to_be_bytes()); // count
        sb.extend_from_slice(&0u32.to_be_bytes()); // index[0].type = CSSLOT_CODEDIRECTORY
        sb.extend_from_slice(&(cd_off as u32).to_be_bytes()); // index[0].offset
        sb.extend_from_slice(&cd);

        // Header + dylinker + LC_CODE_SIGNATURE(dataoff = start of sb). We must
        // know the file offset of `sb`, which is header + sizeofcmds. Build the
        // command portion first to compute it.
        let dl = dylinker_cmd();
        let sig_cmd_size = 16u32; // cmd(4) cmdsize(4) dataoff(4) datasize(4)
        let dl_size = 8 + dl.1.len();
        let sizeofcmds = dl_size + sig_cmd_size as usize;
        let sb_off = 32 + sizeofcmds; // 64-bit header is 32 bytes

        let mut sig_extra = Vec::new();
        sig_extra.extend_from_slice(&(sb_off as u32).to_le_bytes()); // dataoff
        sig_extra.extend_from_slice(&(sb.len() as u32).to_le_bytes()); // datasize

        let mut bytes = macho64(&[dl, (LC_CODE_SIGNATURE, sig_extra)]);
        assert_eq!(bytes.len(), sb_off, "signature must start right after cmds");
        bytes.extend_from_slice(&sb);

        let info = parse_macho_info(&bytes).expect("parse");
        assert!(info.has_dylinker, "it IS dynamic");
        assert!(info.hardened_runtime, "CS_RUNTIME must be detected");
        assert!(
            info.is_dyld_immune(),
            "hardened-runtime dynamic binary is DYLD-immune (DYLD_* ignored)"
        );
    }

    #[test]
    fn non_macho_is_failsafe_not_immune() {
        assert_eq!(parse_is_dyld_immune(b"#!/bin/sh\n"), None);
        assert_eq!(parse_is_dyld_immune(&[0x7f, b'E', b'L', b'F']), None);
        assert_eq!(parse_is_dyld_immune(&[]), None);
    }

    #[test]
    fn fat_binary_walks_to_first_slice() {
        let thin = macho64(&[(0x0000_0019, vec![0u8; 32])]); // static slice
        let slice_off = 4 + 4 + 20; // fat_header(8) + one fat_arch(20)
        let mut fat = Vec::new();
        fat.extend_from_slice(&FAT_MAGIC.to_be_bytes()); // magic (BE)
        fat.extend_from_slice(&1u32.to_be_bytes()); // nfat_arch
        fat.extend_from_slice(&0x0100_000cu32.to_be_bytes()); // cputype
        fat.extend_from_slice(&0u32.to_be_bytes()); // cpusubtype
        fat.extend_from_slice(&(slice_off as u32).to_be_bytes()); // offset
        fat.extend_from_slice(&(thin.len() as u32).to_be_bytes()); // size
        fat.extend_from_slice(&12u32.to_be_bytes()); // align
        assert_eq!(fat.len(), slice_off);
        fat.extend_from_slice(&thin);
        assert_eq!(
            parse_is_dyld_immune(&fat),
            Some(true),
            "fat wrapper's static slice is immune"
        );
    }
}
