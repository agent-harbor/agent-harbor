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
