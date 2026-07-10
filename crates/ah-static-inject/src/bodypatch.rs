// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SBI-H1 — FFI to the vendored absolute-jump body-patch + instruction-aware
//! trampoline + x86-64 length-decoder C primitives.
//!
//! The C lives in `csrc/stackable_linux_bodypatch.c`, **vendored verbatim**
//! from Metacraft Labs' `nim-stackable-hooks`
//! (`src/stackable_hooks/platform/linux_raw_syscalls.nim`, the `{.emit.}`
//! block). See `csrc/VENDORED.md` for provenance and the license note.
//!
//! Per the SBI-H1 direction we **reuse** these proven primitives rather than
//! re-deriving the instruction-aware relocation (which the prior Rust attempt
//! got stuck hand-deriving). This module exposes them as `extern "C"` bindings.
//!
//! ## Two execution contexts
//!
//! These functions `mprotect`/write/`mmap` in the **current** address space.
//! The driver uses them in two ways:
//!
//! * **Host-side** (this process) — to validate the decoder + build a
//!   trampoline over a local page, and (in tests) to prove the primitives.
//! * **In-tracee** — the same C, compiled into a PIC installer blob, is
//!   injected into the target and run there so the patch + trampoline are
//!   resident when the bootstrap tracer detaches (see [`crate::hybrid`]).
//!
//! Both use the identical vendored C, so the injected behaviour is exactly what
//! the host-side tests exercise.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

/// Diagnostic/return codes from the vendored patch primitives
/// (`STACKABLE_LINUX_PATCH_*`).
pub mod diag {
    /// Patch/trampoline succeeded.
    pub const OK: i32 = 0;
    /// A NULL / invalid argument was supplied.
    pub const INVALID_ARGUMENT: i32 = 3;
    /// The target was already patched (`ff 25 …` already present).
    pub const ALREADY_PATCHED: i32 = 5;
    /// An instruction in the prologue window is not relocatable
    /// (RIP-relative, control-flow, or unknown-length).
    pub const UNSUPPORTED_INSTRUCTION: i32 = 11;
}

/// Result of a transactional absolute-jump patch
/// (`struct stackable_linux_patch_result`, verbatim layout).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct PatchResult {
    /// One of [`diag`].
    pub diagnostic: i32,
    /// Stage reached (see `STACKABLE_LINUX_PATCH_STAGE_*`).
    pub stage: i32,
    /// `errno` (positive) if an mprotect failed, else 0.
    pub os_errno: i32,
    /// 1 once the `ff 25` jump was written.
    pub patch_live: i32,
    /// 1 once the original 14 bytes were captured into `original`.
    pub restore_captured: i32,
    /// Patched address.
    pub target: u64,
    /// Jump destination.
    pub replacement: u64,
    /// Patch length (always 14).
    pub patch_size: u64,
    /// The 14 original bytes (valid when `restore_captured == 1`).
    pub original: [u8; 14],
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
    /// The minimum patch length requested (14 for the absolute jump).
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
    /// Transactionally patch `target` with a 14-byte `ff 25 00000000 <abs64>`
    /// absolute jump to `replacement`. `capture_restore != 0` snapshots the
    /// original bytes into `out.original`.
    pub fn stackable_linux_patch_absolute_jump_tx(
        target: *mut core::ffi::c_void,
        replacement: *mut core::ffi::c_void,
        capture_restore: i32,
        out: *mut PatchResult,
    ) -> i32;

    /// Measure (without allocating) how many bytes of `target`'s prologue must
    /// be relocated so a 14-byte patch does not split an instruction. Uses the
    /// vendored x86-64 length decoder.
    pub fn stackable_linux_measure_original_trampoline(
        target: *mut core::ffi::c_void,
        min_patch_len: u64,
        max_scan: u64,
        out: *mut TrampolineResult,
    ) -> i32;

    /// Build an executable trampoline that re-issues `target`'s original
    /// prologue (relocated) then jumps back past the patch. Returns the entry
    /// point in `out.entry` — call it to run the un-hooked original.
    pub fn stackable_linux_build_original_trampoline(
        target: *mut core::ffi::c_void,
        min_patch_len: u64,
        max_scan: u64,
        out: *mut TrampolineResult,
    ) -> i32;
}

/// Safe wrapper: measure the relocatable prologue length at `addr` (host-side).
///
/// # Safety
/// `addr` must point at readable x86-64 code of at least `max_scan` bytes.
#[must_use]
pub unsafe fn measure_trampoline(
    addr: usize,
    min_patch_len: u64,
    max_scan: u64,
) -> TrampolineResult {
    let mut out = TrampolineResult::zeroed();
    // SAFETY: caller guarantees `addr` is readable code; `out` is valid.
    unsafe {
        stackable_linux_measure_original_trampoline(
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

    /// The vendored x86-64 length decoder (via `measure_original_trampoline`)
    /// measures a relocatable prologue of `mov`/`nop` instructions and returns
    /// an instruction-aligned length >= the requested minimum. This exercises
    /// the FFI + the proven decoder directly (host-side, no ptrace).
    #[test]
    fn measure_relocatable_prefix_over_movs_and_nops() {
        // A run of decoder-friendly, position-independent instructions:
        //   48 89 e5          mov %rsp,%rbp   (3)
        //   90                nop             (1)
        //   b8 01 00 00 00    mov $1,%eax     (5)
        //   90 90 90 90 90    nop x5          (5)  -> 14 bytes total, aligned
        let code: [u8; 16] = [
            0x48, 0x89, 0xe5, 0x90, 0xb8, 0x01, 0x00, 0x00, 0x00, 0x90, 0x90, 0x90, 0x90, 0x90,
            0x90, 0x90,
        ];
        // SAFETY: `code` is a readable byte buffer >= max_scan; the decoder only
        // reads, never executes it.
        let res = unsafe { measure_trampoline(code.as_ptr() as usize, 14, 64) };
        assert_eq!(
            res.diagnostic,
            diag::OK,
            "decoder rejected a relocatable prefix"
        );
        assert!(res.copied_len >= 14, "copied_len {} < 14", res.copied_len);
        assert_eq!(res.unsupported_offset, -1);
    }

    /// SBI-H4c: the decoder now ACCEPTS a window whose tail spans a
    /// `mov rdi,rax; call rel32` (`48 89 c7; e8 <rel32>`) — real grok's musl
    /// execve stub `mov eax,59; syscall; mov rdi,rax; call __syscall_ret`. The
    /// measured tail (from just past the `0f 05`) must be instruction-aligned
    /// and cover the 3+5 = 8 tail bytes (>= the 7 needed for a 14-byte patch).
    #[test]
    fn measure_accepts_grok_call_rel32_tail() {
        // 48 89 c7        mov rdi,rax        (3)
        // e8 b0 08 ff ff  call rel32         (5)  -> 8 bytes total
        // 5a              pop rdx            (1)
        // c3              ret                (1)  (not needed for the window)
        let tail: [u8; 16] = [
            0x48, 0x89, 0xc7, 0xe8, 0xb0, 0x08, 0xff, 0xff, 0x5a, 0xc3, 0x90, 0x90, 0x90, 0x90,
            0x90, 0x90,
        ];
        // Measure with min_len = 14 - 7 = 7 (the tail the H1 installer requests).
        // SAFETY: read-only decode over a readable buffer.
        let res = unsafe { measure_trampoline(tail.as_ptr() as usize, 7, 64) };
        assert_eq!(
            res.diagnostic,
            diag::OK,
            "decoder must accept the grok call-rel32 tail (SBI-H4c)"
        );
        // 3-byte mov then 5-byte call reaches 8 >= 7, instruction-aligned.
        assert_eq!(res.copied_len, 8, "expected an 8-byte aligned tail window");
        assert_eq!(res.unsupported_offset, -1);
    }

    /// The decoder correctly REFUSES to relocate a raw `syscall` (`0f 05`) — the
    /// property that forces the H1 hook to re-issue the syscall rather than copy
    /// it into the trampoline.
    #[test]
    fn measure_rejects_syscall_opcode() {
        // b8 3b 00 00 00  mov $59,%eax ; 0f 05 syscall ...
        let code: [u8; 16] = [
            0xb8, 0x3b, 0x00, 0x00, 0x00, 0x0f, 0x05, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90,
            0x90, 0x90,
        ];
        // SAFETY: read-only decode over a readable buffer.
        let res = unsafe { measure_trampoline(code.as_ptr() as usize, 14, 64) };
        assert_eq!(
            res.diagnostic,
            diag::UNSUPPORTED_INSTRUCTION,
            "decoder should reject the non-relocatable `0f 05` syscall"
        );
    }
}
