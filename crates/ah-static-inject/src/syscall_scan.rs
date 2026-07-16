// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SBI-H1 — syscall-site scanner (the "scan" half of scan + body-patch +
//! trampoline).
//!
//! Walks a `.text` byte image looking for raw `syscall` (`0f 05`) instructions
//! and classifies each by the immediately-preceding `mov eax, <nr>`
//! (`b8 <imm32>`) so a site can be routed by syscall number. This is the
//! `0f 05` scanner the SBI-H1 spec calls for; the *patching* of each classified
//! site is done by the vendored C ([`crate::bodypatch`]).
//!
//! The classifier is deliberately conservative — it only reports sites whose
//! `nr` it can decode with confidence (`mov eax, imm32` directly before the
//! `syscall`), which is exactly the musl static-stub shape (`b8 <nr> 0f 05`)
//! and grok's stripped musl `execve` stub.

/// A raw `syscall` (`0f 05`) site found in a scanned image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyscallSite {
    /// Virtual address of the `0f 05` (or of the decodable `mov eax,nr`
    /// prologue start when [`Self::nr`] is `Some`).
    pub addr: u64,
    /// Virtual address of the `0f 05` opcode itself.
    pub syscall_addr: u64,
    /// The syscall number, if a `mov eax, imm32` (`b8`) immediately precedes
    /// the `syscall`. `None` when the nr could not be statically decoded.
    pub nr: Option<u32>,
    /// Number of bytes from [`Self::addr`] up to and including the `0f 05`
    /// (i.e. the prologue+syscall length available as a patch window). For a
    /// `b8 <imm32>; 0f 05` stub this is 7.
    pub window_len: usize,
}

/// Skip the dominant Go false-positive: `0f 05` embedded in a `movl`
/// immediate is followed by a `0x00` byte (real syscalls essentially never
/// are). Mirrors `_ct_ps_looks_like_real_syscall` in the MCR scanner.
fn looks_like_real_syscall(bytes: &[u8], i: usize) -> bool {
    // `bytes[i] == 0x0f`, `bytes[i+1] == 0x05`; need `bytes[i+2]`.
    match bytes.get(i + 2) {
        Some(0x00) => false,
        Some(_) => true,
        None => true, // at end of region: keep it (can't disprove)
    }
}

/// Scan `image` (a `.text` byte slice loaded at virtual address `base`) for
/// raw `syscall` sites, classifying each by a directly-preceding
/// `mov eax, imm32`.
///
/// Returns every plausible `0f 05` site (post the Go false-positive filter);
/// [`SyscallSite::nr`] is populated only when the `b8 <imm32>` prologue is
/// present.
#[must_use]
pub fn scan_syscall_sites(image: &[u8], base: u64) -> Vec<SyscallSite> {
    let mut sites = Vec::new();
    if image.len() < 2 {
        return sites;
    }
    let mut i = 0usize;
    while i + 1 < image.len() {
        if image[i] == 0x0f && image[i + 1] == 0x05 {
            if looks_like_real_syscall(image, i) {
                let syscall_addr = base + i as u64;
                // Classify: is the preceding instruction `b8 <imm32>`
                // (`mov eax, nr`)? That is 5 bytes ending right before `0f 05`.
                let (nr, addr, window_len) = if i >= 5 && image[i - 5] == 0xb8 {
                    let imm = u32::from_le_bytes([
                        image[i - 4],
                        image[i - 3],
                        image[i - 2],
                        image[i - 1],
                    ]);
                    (Some(imm), base + (i - 5) as u64, 7)
                } else {
                    (None, syscall_addr, 2)
                };
                sites.push(SyscallSite {
                    addr,
                    syscall_addr,
                    nr,
                    window_len,
                });
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    sites
}

/// Count of `0f 05` sites (after the false-positive filter) and how many have a
/// decodable preceding `mov eax, nr`. Convenience for the read-only grok scan.
#[must_use]
pub fn scan_stats(image: &[u8], base: u64) -> ScanStats {
    let sites = scan_syscall_sites(image, base);
    let with_nr = sites.iter().filter(|s| s.nr.is_some()).count();
    let execve = sites.iter().filter(|s| s.nr == Some(59)).count();
    let openat = sites.iter().filter(|s| s.nr == Some(257)).count();
    ScanStats {
        total: sites.len(),
        with_decodable_nr: with_nr,
        execve_sites: execve,
        openat_sites: openat,
    }
}

/// Aggregate scan statistics (for reporting / read-only coverage checks).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanStats {
    /// Total `0f 05` sites after the Go false-positive filter.
    pub total: usize,
    /// How many of those have a decodable `mov eax, nr` prologue.
    pub with_decodable_nr: usize,
    /// How many classify as `execve` (nr 59).
    pub execve_sites: usize,
    /// How many classify as `openat` (nr 257).
    pub openat_sites: usize,
}

// ===========================================================================
// SBI-A — aarch64 (A64) syscall-site scanner.
//
// The x86_64 scanner above finds `0f 05` classified by a preceding
// `mov eax, imm32` (`b8`). The A64 equivalent finds the fixed-width `svc #0`
// (`d4 00 00 01`, little-endian bytes `01 00 00 d4`) classified by a preceding
// `movz x8/w8, #nr` — musl's static stub shape `mov x8, #<nr>; svc #0`. A64 is
// fixed 4-byte width and 4-byte aligned, so the scan strides by 4 rather than
// sliding byte-by-byte.
// ===========================================================================

/// The A64 `svc #0` instruction word.
const A64_SVC0: u32 = 0xD400_0001;

/// Read a little-endian A64 instruction word at byte offset `i` in `image`.
fn a64_word(image: &[u8], i: usize) -> Option<u32> {
    let b = image.get(i..i + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// If `word` is `movz x8, #imm16` or `movz w8, #imm16` (LSL #0), return the
/// immediate — the syscall number an A64 stub loads before `svc #0`.
fn movz_x8_imm(word: u32) -> Option<u32> {
    // MOVZ Xd,#imm16 (hw=0): base 0xD2800000; MOVZ Wd (32-bit): 0x52800000.
    // Mask clears imm16 (bits 20:5); keep opcode/hw/Rd. Rd must be x8 (== 8).
    const KEEP: u32 = 0xFFE0_001F;
    let masked = word & KEEP;
    if masked == 0xD280_0008 || masked == 0x5280_0008 {
        Some((word >> 5) & 0xFFFF)
    } else {
        None
    }
}

/// True if `word`'s destination/first-operand register field (bits [4:0]) is
/// `x8`. Used as a conservative "this instruction touches x8" test when walking
/// backward from an `svc`: the search stops at the NEAREST x8-toucher — if it is
/// a `movz x8,#nr` that is the syscall number; anything else means x8 was set by
/// something we cannot statically decode (a load, a register move, an add, or a
/// `str x8` table write), so the site is left unclassified (→ the kernel-boundary
/// backstop handles it). Biasing toward "unclassified" is safe; a wrong static
/// `execve` classification would install the exec-route hook on a non-exec site.
fn a64_touches_x8(word: u32) -> bool {
    word & 0x1F == 8
}

/// True if `word` is a control-flow / basic-block boundary (`b`/`bl`,
/// `br`/`blr`/`ret`, `svc`/`brk`/`hlt`, `b.cond`, `cbz`/`cbnz`, `tbz`/`tbnz`) —
/// the backward nr search must not cross one (an `x8` set in another block does
/// not control this `svc`).
fn a64_is_boundary(word: u32) -> bool {
    word & 0xFC00_0000 == 0x1400_0000       // b   imm26
        || word & 0xFC00_0000 == 0x9400_0000 // bl  imm26
        || word & 0xFE00_0000 == 0xD600_0000 // br/blr/ret
        || word & 0xFF00_0000 == 0xD400_0000 // svc/brk/hlt (exception gen)
        || word & 0xFF00_0010 == 0x5400_0000 // b.cond
        || word & 0x7E00_0000 == 0x3400_0000 // cbz/cbnz
        || word & 0x7E00_0000 == 0x3600_0000 // tbz/tbnz
}

/// How many instructions to scan backward from an `svc` for the controlling
/// `movz x8,#nr`. Real static binaries interleave frame setup / argument loads
/// between the nr load and the `svc` (e.g. grok's `mov x8,#221; mov x29,sp;
/// svc`), so the immediately-preceding instruction is often not the nr.
const A64_NR_LOOKBACK: usize = 8;

/// Scan `image` (a `.text` byte slice loaded at virtual address `base`) for A64
/// `svc #0` sites, classifying each by the controlling `movz x8/w8, #nr` found by
/// walking backward (bounded by [`A64_NR_LOOKBACK`] and basic-block boundaries)
/// to the nearest instruction that touches `x8`.
///
/// [`SyscallSite::nr`] is populated only when that nearest x8-toucher is a
/// `movz x8,#nr`; `addr` is then the `movz` address and `window_len` spans from
/// it up to and including the `svc`. Otherwise `nr` is `None`, `addr` is the
/// `svc` address, and `window_len` is 4.
#[must_use]
pub fn scan_syscall_sites_aarch64(image: &[u8], base: u64) -> Vec<SyscallSite> {
    let mut sites = Vec::new();
    let mut i = 0usize;
    while i + 4 <= image.len() {
        if a64_word(image, i) == Some(A64_SVC0) {
            let syscall_addr = base + i as u64;
            let mut nr = None;
            let mut addr = syscall_addr;
            let mut window_len = 4usize;
            // Walk backward to the nearest instruction that touches x8.
            let mut j = i;
            for _ in 0..A64_NR_LOOKBACK {
                if j < 4 {
                    break;
                }
                j -= 4;
                let Some(w) = a64_word(image, j) else { break };
                if a64_is_boundary(w) {
                    break; // do not cross a basic-block boundary
                }
                if a64_touches_x8(w) {
                    if let Some(imm) = movz_x8_imm(w) {
                        nr = Some(imm);
                        addr = base + j as u64;
                        window_len = i - j + 4;
                    }
                    break; // nearest x8-toucher decides (movz → nr; else → None)
                }
            }
            sites.push(SyscallSite {
                addr,
                syscall_addr,
                nr,
                window_len,
            });
        }
        i += 4;
    }
    sites
}

/// A64 aggregate scan statistics. `execve`/`openat` counts use the aarch64
/// syscall numbers (execve = 221, openat = 56).
#[must_use]
pub fn scan_stats_aarch64(image: &[u8], base: u64) -> ScanStats {
    let sites = scan_syscall_sites_aarch64(image, base);
    let with_nr = sites.iter().filter(|s| s.nr.is_some()).count();
    let execve = sites.iter().filter(|s| s.nr == Some(221)).count();
    let openat = sites.iter().filter(|s| s.nr == Some(56)).count();
    ScanStats {
        total: sites.len(),
        with_decodable_nr: with_nr,
        execve_sites: execve,
        openat_sites: openat,
    }
}

#[cfg(test)]
mod tests_aarch64 {
    use super::*;

    /// `mov x8, #221 ; svc #0 ; ret` — the musl A64 execve stub shape.
    #[test]
    fn classifies_musl_style_execve_stub_a64() {
        // movz x8,#221 = 0xD2800000 | (221<<5) | 8 = 0xD2801BA8
        // svc #0       = 0xD4000001
        // ret          = 0xD65F03C0
        let mut image = Vec::new();
        image.extend_from_slice(&0xD280_1BA8u32.to_le_bytes());
        image.extend_from_slice(&0xD400_0001u32.to_le_bytes());
        image.extend_from_slice(&0xD65F_03C0u32.to_le_bytes());
        let sites = scan_syscall_sites_aarch64(&image, 0x1000);
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].nr, Some(221));
        assert_eq!(sites[0].addr, 0x1000);
        assert_eq!(sites[0].syscall_addr, 0x1004);
        assert_eq!(sites[0].window_len, 8);
    }

    /// `movz w8, #56 ; svc #0` — 32-bit MOVZ classifies as openat.
    #[test]
    fn classifies_openat_stub_a64() {
        // movz w8,#56 = 0x52800000 | (56<<5) | 8 = 0x52800708
        let mut image = Vec::new();
        image.extend_from_slice(&0x5280_0708u32.to_le_bytes());
        image.extend_from_slice(&0xD400_0001u32.to_le_bytes());
        let sites = scan_syscall_sites_aarch64(&image, 0x2000);
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].nr, Some(56));
        let stats = scan_stats_aarch64(&image, 0x2000);
        assert_eq!(stats.openat_sites, 1);
    }

    /// An `svc #0` with no MOVZ x8 prologue is reported unclassified.
    #[test]
    fn unclassified_bare_svc_a64() {
        let mut image = Vec::new();
        image.extend_from_slice(&0xD503_201Fu32.to_le_bytes()); // nop
        image.extend_from_slice(&0xD503_201Fu32.to_le_bytes()); // nop
        image.extend_from_slice(&0xD400_0001u32.to_le_bytes()); // svc #0
        let sites = scan_syscall_sites_aarch64(&image, 0);
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].nr, None);
        assert_eq!(sites[0].window_len, 4);
    }

    /// A MOVZ into a register other than x8 does not classify (only x8 carries
    /// the A64 syscall number).
    #[test]
    fn movz_into_non_x8_is_not_classified() {
        // movz x0,#221 = 0xD2800000 | (221<<5) | 0 = 0xD2801BA0
        let mut image = Vec::new();
        image.extend_from_slice(&0xD280_1BA0u32.to_le_bytes());
        image.extend_from_slice(&0xD400_0001u32.to_le_bytes());
        let sites = scan_syscall_sites_aarch64(&image, 0);
        assert_eq!(sites.len(), 1);
        assert_eq!(
            sites[0].nr, None,
            "movz x0 must not be read as a syscall nr"
        );
    }

    /// REAL grok's stub shape: `movz x8,#221; mov x29,sp; svc` — the nr is loaded
    /// with a frame-setup instruction BETWEEN it and the `svc`. The bounded
    /// backward search must still classify it (this is the layout the
    /// immediately-preceding-only heuristic missed on the real aarch64 grok
    /// binary).
    #[test]
    fn classifies_execve_stub_with_frame_setup_between_nr_and_svc() {
        let mut image = Vec::new();
        image.extend_from_slice(&0xD280_1BA8u32.to_le_bytes()); // movz x8,#221
        image.extend_from_slice(&0x9100_03FDu32.to_le_bytes()); // mov x29,sp
        image.extend_from_slice(&0xD400_0001u32.to_le_bytes()); // svc #0
        let sites = scan_syscall_sites_aarch64(&image, 0x400000);
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].nr, Some(221), "must see nr across the frame setup");
        assert_eq!(sites[0].addr, 0x400000, "addr is the movz, not the svc");
        assert_eq!(sites[0].syscall_addr, 0x400008);
        assert_eq!(sites[0].window_len, 12, "movz..svc inclusive = 12 bytes");
    }

    /// The backward nr search must NOT cross a basic-block boundary: a `ret`
    /// between a `movz x8` and the `svc` means that `movz` does not control the
    /// `svc`, so the site is unclassified.
    #[test]
    fn backward_search_stops_at_basic_block_boundary() {
        let mut image = Vec::new();
        image.extend_from_slice(&0xD280_1BA8u32.to_le_bytes()); // movz x8,#221
        image.extend_from_slice(&0xD65F_03C0u32.to_le_bytes()); // ret (boundary)
        image.extend_from_slice(&0xD503_201Fu32.to_le_bytes()); // nop
        image.extend_from_slice(&0xD400_0001u32.to_le_bytes()); // svc #0
        let sites = scan_syscall_sites_aarch64(&image, 0);
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].nr, None, "must not cross the ret boundary");
    }

    /// If the nearest instruction touching x8 before the `svc` is NOT a `movz`
    /// (here `ldr x8,[x0]`), the nr is not statically decodable → unclassified.
    #[test]
    fn nearest_x8_toucher_non_movz_is_unclassified() {
        let mut image = Vec::new();
        image.extend_from_slice(&0xD280_1BA8u32.to_le_bytes()); // movz x8,#221
        image.extend_from_slice(&0xF940_0008u32.to_le_bytes()); // ldr x8,[x0] (clobbers x8)
        image.extend_from_slice(&0xD400_0001u32.to_le_bytes()); // svc #0
        let sites = scan_syscall_sites_aarch64(&image, 0);
        assert_eq!(sites.len(), 1);
        assert_eq!(
            sites[0].nr, None,
            "x8 last set by a non-movz must be unclassified (→ backstop)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_musl_style_execve_stub() {
        // b8 3b 00 00 00   mov eax, 59
        // 0f 05            syscall
        // c3               ret
        let image = [0xb8, 0x3b, 0x00, 0x00, 0x00, 0x0f, 0x05, 0xc3];
        let sites = scan_syscall_sites(&image, 0x1000);
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].nr, Some(59));
        assert_eq!(sites[0].addr, 0x1000);
        assert_eq!(sites[0].syscall_addr, 0x1005);
        assert_eq!(sites[0].window_len, 7);
    }

    #[test]
    fn classifies_openat_stub() {
        // b8 01 01 00 00  mov eax, 257 ; 0f 05 syscall
        let image = [0xb8, 0x01, 0x01, 0x00, 0x00, 0x0f, 0x05, 0x89];
        let sites = scan_syscall_sites(&image, 0x2000);
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].nr, Some(257));
    }

    #[test]
    fn skips_go_false_positive_embedded_immediate() {
        // movl $0x50f00, (%rsp): c7 04 24 00 0f 05 00 — 0f 05 followed by 0x00.
        let image = [0xc7, 0x04, 0x24, 0x00, 0x0f, 0x05, 0x00, 0x90];
        let sites = scan_syscall_sites(&image, 0);
        assert!(
            sites.is_empty(),
            "embedded-immediate 0f 05 must be filtered"
        );
    }

    #[test]
    fn unclassified_bare_syscall() {
        // A syscall with no b8 prologue: 90 90 0f 05 90.
        let image = [0x90, 0x90, 0x0f, 0x05, 0x90];
        let sites = scan_syscall_sites(&image, 0);
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].nr, None);
        assert_eq!(sites[0].window_len, 2);
    }
}
