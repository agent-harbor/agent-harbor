// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SBI-A (aarch64) — FFI to the vendored A64 absolute-jump body-patch +
//! fixed-width instruction decoder + PC-relative branch relocator C primitives.
//!
//! The C lives in `csrc/stackable_linux_bodypatch_aarch64.c`, the aarch64
//! sibling of `csrc/stackable_linux_bodypatch.c` (see `csrc/VENDORED.md` for
//! provenance and the license note). This module is the aarch64 twin of
//! [`crate::bodypatch`]; `lib.rs` maps whichever one matches the target arch to
//! the `bodypatch` module path, so the rest of the crate is arch-agnostic.
//!
//! Substitutions vs the x86_64 module: the absolute jump is `ldr x16,#8; br x16;
//! .quad target` (16 bytes, not 14), so [`PatchResult::original`] is 16 bytes and
//! [`PatchResult::patch_size`] is 16; the decoder is fixed 4-byte width and the
//! trampoline relocates A64 branches (`b`/`bl` imm26, `b.cond`/`cbz`/`cbnz`
//! imm19, `tbz`/`tbnz` imm14) rather than x86 rel32/rel8.

#![cfg(all(target_os = "linux", target_arch = "aarch64"))]

/// Diagnostic/return codes from the vendored patch primitives
/// (`STACKABLE_LINUX_PATCH_*`; identical numeric values to the x86_64 set).
pub mod diag {
    /// Patch/trampoline succeeded.
    pub const OK: i32 = 0;
    /// A NULL / invalid argument was supplied (or a mis-aligned target).
    pub const INVALID_ARGUMENT: i32 = 3;
    /// The target was already patched (`ldr x16,#8; br x16` already present).
    pub const ALREADY_PATCHED: i32 = 5;
    /// An instruction in the prologue window is not relocatable (svc/brk,
    /// ret/br/blr, or a PC-relative adr/adrp/ldr-literal), or a rebased branch
    /// no longer fits its immediate field.
    pub const UNSUPPORTED_INSTRUCTION: i32 = 11;
}

/// Result of a transactional absolute-jump patch
/// (`struct stackable_linux_patch_result`, aarch64 layout: `original[16]`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct PatchResult {
    /// One of [`diag`].
    pub diagnostic: i32,
    /// Stage reached (see `STACKABLE_LINUX_PATCH_STAGE_*`).
    pub stage: i32,
    /// `errno` (positive) if an mprotect failed, else 0.
    pub os_errno: i32,
    /// 1 once the `ldr x16,#8; br x16` jump was written.
    pub patch_live: i32,
    /// 1 once the original 16 bytes were captured into `original`.
    pub restore_captured: i32,
    /// Patched address.
    pub target: u64,
    /// Jump destination.
    pub replacement: u64,
    /// Patch length (always 16 on aarch64).
    pub patch_size: u64,
    /// The 16 original bytes (valid when `restore_captured == 1`).
    pub original: [u8; 16],
}

impl PatchResult {
    /// A zeroed result to pass by `&mut`.
    #[must_use]
    pub fn zeroed() -> Self {
        // SAFETY: all fields are plain integers / byte arrays.
        unsafe { std::mem::zeroed() }
    }
}

/// Result of building an original-instruction trampoline
/// (`struct stackable_linux_trampoline_result`, verbatim layout).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct TrampolineResult {
    /// One of [`diag`].
    pub diagnostic: i32,
    /// `errno` (positive) if mmap/mprotect failed, else 0.
    pub os_errno: i32,
    /// The patched target the trampoline re-issues for.
    pub target: u64,
    /// Address of the built trampoline (the "call original" entry point).
    pub entry: u64,
    /// Number of original prologue bytes copied into the trampoline.
    pub copied_len: u64,
    /// The minimum patch length requested (16 for the A64 absolute jump).
    pub min_patch_len: u64,
    /// Byte offset of the first non-relocatable instruction, or `-1`.
    pub unsupported_offset: i64,
}

impl TrampolineResult {
    /// A zeroed result to pass by `&mut`.
    #[must_use]
    pub fn zeroed() -> Self {
        // SAFETY: all fields are plain integers.
        unsafe { std::mem::zeroed() }
    }
}

unsafe extern "C" {
    /// Transactionally patch `target` with a 16-byte `ldr x16,#8; br x16;
    /// <abs64>` absolute jump to `replacement`. `capture_restore != 0` snapshots
    /// the original bytes into `out.original`.
    pub fn stackable_linux_aarch64_patch_absolute_jump_tx(
        target: *mut core::ffi::c_void,
        replacement: *mut core::ffi::c_void,
        capture_restore: i32,
        out: *mut PatchResult,
    ) -> i32;

    /// Measure (without allocating) how many bytes of `target`'s prologue must
    /// be relocated so a 16-byte patch does not split an instruction. Uses the
    /// fixed-width A64 decoder.
    pub fn stackable_linux_aarch64_measure_original_trampoline(
        target: *mut core::ffi::c_void,
        min_patch_len: u64,
        max_scan: u64,
        out: *mut TrampolineResult,
    ) -> i32;

    /// Build an executable trampoline that re-issues `target`'s original
    /// prologue (with A64 branches rebased) then jumps back past the patch.
    /// Returns the entry point in `out.entry`.
    pub fn stackable_linux_aarch64_build_original_trampoline(
        target: *mut core::ffi::c_void,
        min_patch_len: u64,
        max_scan: u64,
        out: *mut TrampolineResult,
    ) -> i32;

    /// Rebase every relocatable A64 branch in the `copied` bytes at `tramp`
    /// (originally at `orig_addr`, now at `tramp_addr`) so it reaches the same
    /// absolute target. Exposed for unit testing the relocation arithmetic.
    pub fn stackable_linux_aarch64_relocate_window(
        tramp: *mut u8,
        orig_addr: usize,
        tramp_addr: usize,
        copied: usize,
    ) -> i32;
}

/// Safe wrapper: measure the relocatable prologue length at `addr` (host-side).
///
/// # Safety
/// `addr` must point at readable A64 code of at least `max_scan` bytes.
#[must_use]
pub unsafe fn measure_trampoline(
    addr: usize,
    min_patch_len: u64,
    max_scan: u64,
) -> TrampolineResult {
    let mut out = TrampolineResult::zeroed();
    // SAFETY: caller guarantees `addr` is readable code; `out` is valid.
    unsafe {
        stackable_linux_aarch64_measure_original_trampoline(
            addr as *mut core::ffi::c_void,
            min_patch_len,
            max_scan,
            &raw mut out,
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A64 `movz w0, #imm16` (MOVZ Wd,#imm) encoding.
    fn movz_w0(imm: u32) -> u32 {
        0x5280_0000 | (imm << 5)
    }
    const RET: u32 = 0xD65F_03C0;

    /// Map an RWX page and write A64 instruction words into it.
    fn rwx_page() -> *mut u8 {
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                4096,
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(p, libc::MAP_FAILED, "mmap rwx failed");
        p.cast()
    }
    unsafe fn wi(base: *mut u8, off: usize, insn: u32) {
        unsafe { std::ptr::copy_nonoverlapping(insn.to_le_bytes().as_ptr(), base.add(off), 4) };
    }
    unsafe fn clear_cache(base: *mut u8, len: usize) {
        // A64 is not I/D coherent: flush after writing code.
        unsafe extern "C" {
            fn __clear_cache(start: *mut core::ffi::c_void, end: *mut core::ffi::c_void);
        }
        unsafe { __clear_cache(base.cast(), base.add(len).cast()) };
    }

    /// The absolute-jump body-patch, executed on real aarch64: patching a
    /// function's entry routes it to a hook; re-patching reports ALREADY.
    #[test]
    fn abs_jump_patch_executes() {
        let code = rwx_page();
        unsafe {
            wi(code, 0, movz_w0(7)); // target: mov w0,#7; ret
            wi(code, 4, RET);
            wi(code, 64, movz_w0(42)); // hook: mov w0,#42; ret
            wi(code, 68, RET);
            clear_cache(code, 128);
        }
        let target: extern "C" fn() -> i32 = unsafe { std::mem::transmute(code) };
        let hook: extern "C" fn() -> i32 = unsafe { std::mem::transmute(code.add(64)) };
        assert_eq!(target(), 7);
        assert_eq!(hook(), 42);

        let mut pr = PatchResult::zeroed();
        let rc = unsafe {
            stackable_linux_aarch64_patch_absolute_jump_tx(
                code.cast(),
                code.add(64).cast(),
                1,
                &raw mut pr,
            )
        };
        assert_eq!(rc, diag::OK, "patch failed: {pr:?}");
        assert_eq!(pr.patch_size, 16);
        assert_eq!(pr.restore_captured, 1);
        assert_eq!(target(), 42, "patched target must route to the hook");

        let mut pr2 = PatchResult::zeroed();
        let rc2 = unsafe {
            stackable_linux_aarch64_patch_absolute_jump_tx(
                code.cast(),
                code.add(64).cast(),
                0,
                &raw mut pr2,
            )
        };
        assert_eq!(rc2, diag::ALREADY_PATCHED);
    }

    /// The trampoline's relocated `b` reaches the same absolute target on real
    /// hardware. The crafted `orig` branches past the copied window to a distinct
    /// `mov w0,#42` that is only reachable if the branch was correctly rebased.
    #[test]
    fn trampoline_relocates_branch_and_executes() {
        let code = rwx_page();
        unsafe {
            wi(code, 0, 0x1400_0000 | 6); // b +24 (imm26 = 6 words)
            wi(code, 4, movz_w0(99));
            wi(code, 8, movz_w0(98));
            wi(code, 12, movz_w0(97));
            wi(code, 16, movz_w0(11)); // wrong landing (abs-jump target)
            wi(code, 20, RET);
            wi(code, 24, movz_w0(42)); // correct branch target
            wi(code, 28, RET);
            clear_cache(code, 64);
        }
        let orig: extern "C" fn() -> i32 = unsafe { std::mem::transmute(code) };
        assert_eq!(orig(), 42, "crafted orig sanity");

        let mut tr = TrampolineResult::zeroed();
        let mrc = unsafe {
            stackable_linux_aarch64_measure_original_trampoline(code.cast(), 16, 64, &raw mut tr)
        };
        assert_eq!(mrc, diag::OK);
        assert_eq!(tr.copied_len, 16);

        let brc = unsafe {
            stackable_linux_aarch64_build_original_trampoline(code.cast(), 16, 64, &raw mut tr)
        };
        assert_eq!(brc, diag::OK, "build trampoline: {tr:?}");
        let tramp: extern "C" fn() -> i32 = unsafe { std::mem::transmute(tr.entry as usize) };
        assert_eq!(
            tramp(),
            42,
            "trampoline's relocated `b` must reach the absolute target"
        );
    }

    /// The decoder refuses the non-relocatable `svc #0`, forcing the H1 hook to
    /// re-issue the syscall rather than copy it — the aarch64 analogue of the
    /// x86_64 `0f 05` refusal.
    #[test]
    fn measure_rejects_svc_site() {
        let code = rwx_page();
        unsafe {
            wi(code, 0, 0xD280_1BA8); // mov x8, #221 (execve nr)
            wi(code, 4, 0xD400_0001); // svc #0
            wi(code, 8, RET);
            clear_cache(code, 16);
        }
        let res = unsafe { measure_trampoline(code as usize, 16, 64) };
        assert_eq!(
            res.diagnostic,
            diag::UNSUPPORTED_INSTRUCTION,
            "decoder must reject the non-relocatable svc site"
        );
    }

    /// Relocation arithmetic preserves the absolute branch target across each
    /// A64 branch form (imm26 / imm19 / imm14).
    #[test]
    fn relocation_preserves_absolute_target() {
        // (base opcode, imm mask, field shift, field bits)
        let cases: [(u32, u32, u32, u32); 5] = [
            (0x1400_0000, 0x03FF_FFFF, 0, 26), // b
            (0x9400_0000, 0x03FF_FFFF, 0, 26), // bl
            (0x5400_0000, 0x0007_FFFF, 5, 19), // b.eq
            (0x3400_0000, 0x0007_FFFF, 5, 19), // cbz
            (0x3600_0000, 0x0000_3FFF, 5, 14), // tbz
        ];
        let orig: usize = 0x40_0000;
        let tramp: usize = 0x40_0000 - 0x1000;
        for (op, mask, shift, bits) in cases {
            let imm: i32 = 5;
            let insn = op | (((imm as u32) & mask) << shift);
            let abs_target = orig.wrapping_add((imm as usize).wrapping_mul(4));
            let mut buf = insn.to_le_bytes();
            let rc = unsafe {
                stackable_linux_aarch64_relocate_window(buf.as_mut_ptr(), orig, tramp, 4)
            };
            assert_eq!(rc, diag::OK);
            let out = u32::from_le_bytes(buf);
            let raw = ((out >> shift) & mask) as i32;
            let sh = 32 - bits;
            let nimm = (raw << sh) >> sh; // sign-extend
            let new_target = tramp.wrapping_add((nimm as usize).wrapping_mul(4));
            assert_eq!(new_target, abs_target, "op {op:#x} lost its target");
        }
    }
}
