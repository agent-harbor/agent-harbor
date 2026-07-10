// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **SBI-M3 — static ELF loader.**
//!
//! `ld.so` does this work in-process for a normal dynamic executable; a
//! static-pie / Go target has no `PT_INTERP`, so `ld.so` never runs and our
//! shim `.so` is never mapped. This module is a slim ELF64 loader that runs in
//! the PARENT (the `ah` injector) and "loads" the zero-`DT_NEEDED` SBI-M1 shim
//! (`libah_command_trace_shim_static.so`) into a live [`TraceeSession`]
//! (SBI-M2) by parsing the `.so` on disk and writing its post-relocation image
//! into a remote `mmap` region via `/proc/<pid>/mem`.
//!
//! It is a direct Rust port of codetracer MCR's
//! `ct_cli/static_inject/static_loader.nim`, extended with the TLS / variant-2
//! `arch_prctl(ARCH_SET_FS)` step that MCR deferred.
//!
//! The sequence (matching the spec's "Approach" steps 3–5):
//!
//! 1. **Parse** `PT_LOAD` / `PT_TLS` / `PT_DYNAMIC` → `DT_*` (RELA/RELASZ/
//!    RELAENT, JMPREL/PLTRELSZ, INIT_ARRAY/INIT_ARRAYSZ, SYMTAB/STRTAB,
//!    FLAGS/FLAGS_1).
//! 2. **Map + copy** — inject one `mmap(RW)` spanning the max vaddr, stream each
//!    `PT_LOAD`'s filesz bytes from the file into `base + vaddr`, zero-fill the
//!    BSS tail (`memsz > filesz`), then `mprotect` executable segments to RX.
//! 3. **Relocate** at `base`: `R_X86_64_RELATIVE`, `R_X86_64_64`,
//!    `R_X86_64_GLOB_DAT`, `R_X86_64_JUMP_SLOT`, `R_X86_64_TPOFF64`. For a
//!    zero-`DT_NEEDED` shim every symbol is self-contained, so these reduce to
//!    `base + …`. The M1 `.so` in fact emits **only** `R_X86_64_RELATIVE`.
//! 4. **TLS** — allocate a variant-2 (x86_64) TLS block: `[ init image ][ TCB ]`
//!    with the TCB self-pointer at the thread pointer `tp`, apply
//!    `R_X86_64_TPOFF64` GOT slots as negative offsets from `tp`, and set the
//!    child's FS base via injected `arch_prctl(ARCH_SET_FS, tp)`.
//! 5. **Run `DT_INIT_ARRAY`** — read each (relocated) fn pointer from the child
//!    image and invoke it under an INT3 landing trap ([`TraceeSession::
//!    run_blob_with_trap`]).
//!
//! Linux / x86_64 only.

use std::path::Path;

use crate::error::StaticInjectError;
use crate::{Result, TraceeSession};

// --- ELF64 / dynamic-section constants -------------------------------------

const EHDR64_SIZE: usize = 64;
const PHDR64_SIZE: usize = 56;
const SYM64_SIZE: usize = 24;
const RELA64_SIZE: usize = 24;

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_TLS: u32 = 7;

const PF_X: u32 = 0x1;
const PF_W: u32 = 0x2;
const PF_R: u32 = 0x4;

const DT_NULL: i64 = 0;
const DT_NEEDED: i64 = 1;
const DT_PLTRELSZ: i64 = 2;
const DT_STRTAB: i64 = 5;
const DT_SYMTAB: i64 = 6;
const DT_RELA: i64 = 7;
const DT_RELASZ: i64 = 8;
const DT_RELAENT: i64 = 9;
const DT_JMPREL: i64 = 23;
const DT_INIT_ARRAY: i64 = 25;
const DT_INIT_ARRAYSZ: i64 = 27;
const DT_FLAGS: i64 = 30;
const DT_FLAGS_1: i64 = 0x6fff_fffb;

/// `DT_FLAGS` bit: resolve all relocations at load time (we always do).
const DF_BIND_NOW: u64 = 0x8;
/// `DT_FLAGS_1` bit: same, the `_1` spelling.
const DF_1_NOW: u64 = 0x1;

// x86_64 relocation types.
const R_X86_64_64: u32 = 1;
const R_X86_64_GLOB_DAT: u32 = 6;
const R_X86_64_JUMP_SLOT: u32 = 7;
const R_X86_64_RELATIVE: u32 = 8;
const R_X86_64_TPOFF64: u32 = 18;

const PAGE_SIZE: u64 = 0x1000;

/// `arch_prctl(2)` syscall number on x86_64-linux.
const SYS_ARCH_PRCTL: u64 = 158;
/// `arch_prctl` op: set the FS base (thread pointer) for TLS.
const ARCH_SET_FS: u64 = 0x1002;

/// One parsed `PT_LOAD` segment (offsets are `.so`-internal, load base 0).
#[derive(Debug, Clone, Copy)]
struct PtLoadSeg {
    file_off: u64,
    vaddr: u64,
    filesz: u64,
    memsz: u64,
    flags: u32,
}

/// The parsed static `.so` image: everything needed to remote-load it.
#[derive(Debug, Default)]
struct StaticSoImage {
    elf_bytes: Vec<u8>,
    loads: Vec<PtLoadSeg>,
    /// Page-aligned highest end-of-`PT_LOAD` (total mapping span).
    span_size: u64,
    rela_vaddr: u64,
    rela_sz: u64,
    pltrel_vaddr: u64,
    pltrel_sz: u64,
    symtab_vaddr: u64,
    strtab_vaddr: u64,
    init_array_vaddr: u64,
    init_array_sz: u64,
    /// `true` if either `DT_FLAGS`/`DT_FLAGS_1` requested BIND_NOW.
    bind_now: bool,
    // PT_TLS (initial-exec image). All-zero when the .so has no PT_TLS.
    has_tls: bool,
    tls_file_off: u64,
    tls_filesz: u64,
    tls_memsz: u64,
    tls_align: u64,
}

/// A per-relocation-type tally, surfaced in [`LoadedImage`] for the test/log.
#[derive(Debug, Default, Clone, Copy)]
pub struct RelocStats {
    /// Total relocations written.
    pub applied: usize,
    /// `R_X86_64_RELATIVE` count.
    pub relative: usize,
    /// `R_X86_64_64` count.
    pub abs64: usize,
    /// `R_X86_64_GLOB_DAT` count.
    pub glob_dat: usize,
    /// `R_X86_64_JUMP_SLOT` count.
    pub jump_slot: usize,
    /// `R_X86_64_TPOFF64` count.
    pub tpoff64: usize,
}

/// The result of [`inject_runtime`]: the child-side placement of the loaded
/// shim, so callers (and tests) can assert what happened.
#[derive(Debug, Clone)]
pub struct LoadedImage {
    /// The load bias chosen in the tracee (`mmap` base). All vaddrs are
    /// relative to this.
    pub base: u64,
    /// Total bytes mapped for the image (page-aligned span).
    pub span: u64,
    /// Absolute child-side addresses of every `DT_INIT_ARRAY` fn we invoked.
    pub init_fns: Vec<u64>,
    /// Per-type relocation tally actually applied.
    pub relocs: RelocStats,
    /// The thread pointer (`tp`) installed via `arch_prctl(ARCH_SET_FS)`, or
    /// `None` if the TLS step was skipped (never, on success — we always set a
    /// minimal variant-2 TCB even for a `.so` with no `PT_TLS`).
    pub tls_tp: Option<u64>,
    /// `true` if the `.so` requested BIND_NOW via `DT_FLAGS`/`DT_FLAGS_1`.
    pub bind_now: bool,
}

// --- little-endian readers over the on-disk ELF bytes ----------------------

fn read_u16(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes(buf[off..off + 2].try_into().unwrap())
}
fn read_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}
fn read_u64(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
}
fn read_i64(buf: &[u8], off: usize) -> i64 {
    read_u64(buf, off) as i64
}

fn page_align_up(v: u64) -> u64 {
    (v + PAGE_SIZE - 1) & !(PAGE_SIZE - 1)
}
fn align_up(v: u64, a: u64) -> u64 {
    let a = if a == 0 { 1 } else { a };
    (v + a - 1) & !(a - 1)
}

impl StaticSoImage {
    /// Parse the on-disk `.so`. Accepts `ET_DYN` only (static-pie / cdylib).
    fn parse(path: &Path) -> Result<Self> {
        let data = std::fs::read(path).map_err(|e| {
            StaticInjectError::ElfParse(format!("cannot read {}: {e}", path.display()))
        })?;

        if data.len() < EHDR64_SIZE {
            return Err(StaticInjectError::ElfParse("ELF too short".into()));
        }
        if &data[0..4] != b"\x7fELF" {
            return Err(StaticInjectError::ElfParse("bad ELF magic".into()));
        }
        if data[4] != 2 {
            return Err(StaticInjectError::ElfParse("not ELF64".into()));
        }
        if data[5] != 1 {
            return Err(StaticInjectError::ElfParse("not little-endian".into()));
        }

        let e_type = read_u16(&data, 16);
        if e_type != 3 {
            return Err(StaticInjectError::ElfParse(format!(
                "not ET_DYN (e_type={e_type})"
            )));
        }
        let ph_off = read_u64(&data, 32) as usize;
        let ph_entsz = read_u16(&data, 54) as usize;
        let ph_num = read_u16(&data, 56) as usize;
        if ph_entsz != PHDR64_SIZE {
            return Err(StaticInjectError::ElfParse(format!(
                "unexpected phentsize {ph_entsz}"
            )));
        }

        let mut img = StaticSoImage {
            elf_bytes: data,
            ..Default::default()
        };
        let mut dynamic_off: u64 = 0;
        let mut dynamic_sz: u64 = 0;
        let mut high_end: u64 = 0;

        for i in 0..ph_num {
            let base = ph_off + i * PHDR64_SIZE;
            if base + PHDR64_SIZE > img.elf_bytes.len() {
                return Err(StaticInjectError::ElfParse(
                    "phdr table out of bounds".into(),
                ));
            }
            let p_type = read_u32(&img.elf_bytes, base);
            let p_flags = read_u32(&img.elf_bytes, base + 4);
            let p_off = read_u64(&img.elf_bytes, base + 8);
            let p_vaddr = read_u64(&img.elf_bytes, base + 16);
            let p_filesz = read_u64(&img.elf_bytes, base + 32);
            let p_memsz = read_u64(&img.elf_bytes, base + 40);
            let p_align = read_u64(&img.elf_bytes, base + 48);
            match p_type {
                PT_LOAD => {
                    img.loads.push(PtLoadSeg {
                        file_off: p_off,
                        vaddr: p_vaddr,
                        filesz: p_filesz,
                        memsz: p_memsz,
                        flags: p_flags,
                    });
                    let end = page_align_up(p_vaddr + p_memsz);
                    if end > high_end {
                        high_end = end;
                    }
                }
                PT_DYNAMIC => {
                    dynamic_off = p_off;
                    dynamic_sz = p_filesz;
                }
                PT_TLS => {
                    img.has_tls = true;
                    img.tls_file_off = p_off;
                    img.tls_filesz = p_filesz;
                    img.tls_memsz = p_memsz;
                    img.tls_align = if p_align == 0 { 1 } else { p_align };
                }
                _ => {}
            }
        }

        if img.loads.is_empty() {
            return Err(StaticInjectError::ElfParse("no PT_LOAD segments".into()));
        }
        if dynamic_off == 0 {
            return Err(StaticInjectError::ElfParse("no PT_DYNAMIC segment".into()));
        }
        img.span_size = high_end;

        // Walk .dynamic: pairs of (i64 tag, u64 val). Addresses are vaddrs
        // (load-base 0). The dynamic segment's file content is mapped 1:1, so
        // we read it from `dynamic_off` in the file.
        let mut pos = dynamic_off as usize;
        let end_pos = (dynamic_off + dynamic_sz) as usize;
        let mut relaent: u64 = RELA64_SIZE as u64;
        while pos + 16 <= end_pos && pos + 16 <= img.elf_bytes.len() {
            let tag = read_i64(&img.elf_bytes, pos);
            let val = read_u64(&img.elf_bytes, pos + 8);
            match tag {
                DT_NULL => break,
                DT_NEEDED => {
                    return Err(StaticInjectError::ElfParse(
                        "DT_NEEDED found — .so is not self-contained (SBI-M1 invariant broken)"
                            .into(),
                    ));
                }
                DT_RELA => img.rela_vaddr = val,
                DT_RELASZ => img.rela_sz = val,
                DT_RELAENT => relaent = val,
                DT_JMPREL => img.pltrel_vaddr = val,
                DT_PLTRELSZ => img.pltrel_sz = val,
                DT_SYMTAB => img.symtab_vaddr = val,
                DT_STRTAB => img.strtab_vaddr = val,
                DT_INIT_ARRAY => img.init_array_vaddr = val,
                DT_INIT_ARRAYSZ => img.init_array_sz = val,
                DT_FLAGS => {
                    if val & DF_BIND_NOW != 0 {
                        img.bind_now = true;
                    }
                }
                DT_FLAGS_1 => {
                    if val & DF_1_NOW != 0 {
                        img.bind_now = true;
                    }
                }
                _ => {}
            }
            pos += 16;
        }

        if relaent != RELA64_SIZE as u64 {
            return Err(StaticInjectError::ElfParse(format!(
                "unexpected DT_RELAENT {relaent} (want {RELA64_SIZE})"
            )));
        }

        Ok(img)
    }

    /// Translate a `.so` vaddr (load-base 0) to a file offset by finding the
    /// `PT_LOAD` whose file range contains it.
    fn vaddr_to_file_off(&self, vaddr: u64) -> Option<u64> {
        for s in &self.loads {
            if vaddr >= s.vaddr && vaddr < s.vaddr + s.filesz {
                return Some(s.file_off + (vaddr - s.vaddr));
            }
        }
        None
    }

    /// Read `st_value` for dynsym[`idx`]; `None` if undefined (SHN_UNDEF with
    /// value 0). For a zero-`DT_NEEDED` shim all symbols are local.
    fn sym_value(&self, idx: u32) -> Option<u64> {
        if self.symtab_vaddr == 0 {
            return None;
        }
        let symtab_off = self.vaddr_to_file_off(self.symtab_vaddr)? as usize;
        let off = symtab_off + idx as usize * SYM64_SIZE;
        if off + SYM64_SIZE > self.elf_bytes.len() {
            return None;
        }
        // st_name u32, st_info u8, st_other u8, st_shndx u16, st_value u64, ...
        let st_shndx = read_u16(&self.elf_bytes, off + 6);
        let st_value = read_u64(&self.elf_bytes, off + 8);
        if st_shndx == 0 && st_value == 0 {
            return None;
        }
        Some(st_value)
    }

    /// Size of the PT_TLS image rounded up to its alignment — the variant-2
    /// (x86_64) offset from the thread pointer `tp` back to the TLS image
    /// start. Zero when there is no PT_TLS.
    fn tls_aligned_size(&self) -> u64 {
        if !self.has_tls {
            return 0;
        }
        align_up(self.tls_memsz, self.tls_align)
    }
}

/// **Step 2 — copy PT_LOAD segments into the tracee at `base`**, then set final
/// page protections (RX for executable segments).
fn write_segments(session: &TraceeSession, base: u64, img: &StaticSoImage) -> Result<()> {
    for seg in &img.loads {
        let dest = base + seg.vaddr;
        // Copy filesz bytes from the .so.
        if seg.filesz > 0 {
            let f_start = seg.file_off as usize;
            let f_end = (seg.file_off + seg.filesz) as usize;
            if f_end > img.elf_bytes.len() {
                return Err(StaticInjectError::ElfParse(format!(
                    "PT_LOAD file range out of bounds (vaddr=0x{:x})",
                    seg.vaddr
                )));
            }
            session.write_mem_all(dest, &img.elf_bytes[f_start..f_end])?;
        }
        // Zero-fill the BSS tail (memsz > filesz). The mmap is anonymous so it
        // is already zero, but we zero explicitly to be robust against reuse.
        if seg.memsz > seg.filesz {
            let zero_start = dest + seg.filesz;
            let zero_count = (seg.memsz - seg.filesz) as usize;
            let zeros = vec![0u8; zero_count.min(64 * 1024)];
            let mut written = 0;
            while written < zero_count {
                let chunk = (zero_count - written).min(zeros.len());
                session.write_mem_all(zero_start + written as u64, &zeros[..chunk])?;
                written += chunk;
            }
        }
    }
    Ok(())
}

/// Set final per-segment page protections via injected `mprotect`. Executable
/// segments become RX; the RW data/relro segments stay RW (we do not tighten
/// RELRO to RO — the shim's ctor writes no GOT after init and the parent
/// already applied every reloc, so RO would be safe but is not required for M3).
fn protect_segments(session: &TraceeSession, base: u64, img: &StaticSoImage) -> Result<()> {
    for seg in &img.loads {
        let mut prot = 0u64;
        if seg.flags & PF_R != 0 {
            prot |= crate::PROT_READ;
        }
        if seg.flags & PF_W != 0 {
            prot |= crate::PROT_WRITE;
        }
        if seg.flags & PF_X != 0 {
            prot |= crate::PROT_EXEC;
        }
        // Page-align the range [vaddr, vaddr+memsz).
        let start = base + (seg.vaddr & !(PAGE_SIZE - 1));
        let end = base + page_align_up(seg.vaddr + seg.memsz);
        let len = end - start;
        session.inject_syscall_checked(crate::SYS_MPROTECT, [start, len, prot, 0, 0, 0])?;
    }
    Ok(())
}

/// **Step 3 — apply relocations** from `.rela.dyn` and `.rela.plt` at `base`.
///
/// `tls_tp` is the installed thread pointer used to compute `R_X86_64_TPOFF64`
/// slots (negative offsets from `tp`, variant-2). When there is no PT_TLS there
/// are no TPOFF64 relocs, but the arg is threaded through regardless.
fn apply_relocs(
    session: &TraceeSession,
    base: u64,
    img: &StaticSoImage,
    tls_aligned: u64,
) -> Result<RelocStats> {
    let mut stats = RelocStats::default();
    apply_reloc_table(
        session,
        base,
        img,
        img.rela_vaddr,
        img.rela_sz,
        tls_aligned,
        &mut stats,
    )?;
    apply_reloc_table(
        session,
        base,
        img,
        img.pltrel_vaddr,
        img.pltrel_sz,
        tls_aligned,
        &mut stats,
    )?;
    Ok(stats)
}

fn apply_reloc_table(
    session: &TraceeSession,
    base: u64,
    img: &StaticSoImage,
    table_vaddr: u64,
    table_sz: u64,
    tls_aligned: u64,
    stats: &mut RelocStats,
) -> Result<()> {
    if table_sz == 0 {
        return Ok(());
    }
    let table_off = img.vaddr_to_file_off(table_vaddr).ok_or_else(|| {
        StaticInjectError::ElfParse(format!(
            "rela table vaddr 0x{table_vaddr:x} not inside any PT_LOAD"
        ))
    })? as usize;
    let entries = (table_sz / RELA64_SIZE as u64) as usize;
    for i in 0..entries {
        let r_off = table_off + i * RELA64_SIZE;
        if r_off + RELA64_SIZE > img.elf_bytes.len() {
            return Err(StaticInjectError::ElfParse(format!(
                "rela table out of bounds at entry {i}"
            )));
        }
        let r_offset = read_u64(&img.elf_bytes, r_off);
        let r_info = read_u64(&img.elf_bytes, r_off + 8);
        let r_addend = read_i64(&img.elf_bytes, r_off + 16);
        let r_type = (r_info & 0xFFFF_FFFF) as u32;
        let r_sym = (r_info >> 32) as u32;

        let target = base + r_offset;
        let value: u64 = match r_type {
            R_X86_64_RELATIVE => {
                stats.relative += 1;
                base.wrapping_add(r_addend as u64)
            }
            R_X86_64_64 => {
                let sv = img.sym_value(r_sym).ok_or_else(|| {
                    StaticInjectError::UnresolvedSymbol(format!(
                        "R_X86_64_64 references undefined dynsym idx {r_sym}"
                    ))
                })?;
                stats.abs64 += 1;
                base.wrapping_add(sv).wrapping_add(r_addend as u64)
            }
            R_X86_64_GLOB_DAT => {
                let sv = img.sym_value(r_sym).ok_or_else(|| {
                    StaticInjectError::UnresolvedSymbol(format!(
                        "R_X86_64_GLOB_DAT references undefined dynsym idx {r_sym}"
                    ))
                })?;
                stats.glob_dat += 1;
                base.wrapping_add(sv)
            }
            R_X86_64_JUMP_SLOT => {
                let sv = img.sym_value(r_sym).ok_or_else(|| {
                    StaticInjectError::UnresolvedSymbol(format!(
                        "R_X86_64_JUMP_SLOT references undefined dynsym idx {r_sym}"
                    ))
                })?;
                stats.jump_slot += 1;
                base.wrapping_add(sv)
            }
            R_X86_64_TPOFF64 => {
                // Initial-exec TLS: the GOT slot holds a NEGATIVE offset from
                // the thread pointer `tp` to the variable's storage. Variant-2
                // (x86_64) lays the TLS image just below `tp`, so:
                //   tpoff = st_value + addend - tls_aligned_size
                // For an addend-only reloc (sym idx 0) st_value is 0 and the
                // addend already carries the in-image offset.
                let st_off = if r_sym != 0 {
                    img.sym_value(r_sym).unwrap_or(0)
                } else {
                    0
                };
                stats.tpoff64 += 1;
                (st_off as i64 + r_addend - tls_aligned as i64) as u64
            }
            other => {
                return Err(StaticInjectError::UnsupportedReloc(format!(
                    "unsupported reloc type {other} at entry {i} (offset 0x{r_offset:x})"
                )));
            }
        };

        session.write_mem_all(target, &value.to_le_bytes())?;
        stats.applied += 1;
    }
    Ok(())
}

/// **Step 4 — set up variant-2 (x86_64) TLS and install the FS base.**
///
/// Layout in a single child mapping (low → high address):
///
/// ```text
///   [ TLS init image (tls_memsz, aligned) ][ TCB ]
///                                          ^ tp = FS base
/// ```
///
/// `tp` points at the TCB, whose first word (`*tp`) is a self-pointer (glibc's
/// `tcbhead_t.tcb`) — required so that a `%fs:0` load yields `tp` itself.
/// Initial-exec variables live at negative offsets from `tp`
/// (`R_X86_64_TPOFF64` slots computed in [`apply_relocs`]).
///
/// Even when the `.so` has no `PT_TLS` (the current M1 shim) we still allocate
/// a minimal TCB and run `arch_prctl(ARCH_SET_FS)` so the shim CAN use
/// initial-exec TLS going forward, and so the FS-base path is exercised.
///
/// Returns the installed `tp`.
fn setup_tls(session: &mut TraceeSession, img: &StaticSoImage) -> Result<u64> {
    // TCB size: a couple of pointer-sized words is plenty for a self-pointer
    // plus glibc's dtv/self slots; we reserve 64 bytes (8 words).
    const TCB_SIZE: u64 = 64;
    let tls_aligned = img.tls_aligned_size();
    // Total block = aligned TLS image below tp + TCB above it.
    let block_len = tls_aligned + TCB_SIZE;
    let block_len_pg = page_align_up(block_len.max(1));

    let block = session.mmap_scratch(block_len_pg, crate::PROT_READ | crate::PROT_WRITE)?;

    // tp sits just after the (aligned) TLS image.
    let tp = block + tls_aligned;

    // Copy the PT_TLS init image (tls_filesz bytes) so it ends exactly at tp;
    // i.e. it starts at tp - tls_memsz-image-region. We place the raw image at
    // the start of the aligned region: [block .. block+tls_filesz). The BSS
    // tail (tls_memsz > tls_filesz) is already zero (anonymous mmap).
    if img.has_tls && img.tls_filesz > 0 {
        let f_start = img.tls_file_off as usize;
        let f_end = (img.tls_file_off + img.tls_filesz) as usize;
        if f_end > img.elf_bytes.len() {
            return Err(StaticInjectError::ElfParse(
                "PT_TLS file range out of bounds".into(),
            ));
        }
        // Place image so its END aligns to tp: start = tp - tls_memsz (rounded
        // like the aligned region). Simplest correct placement for variant-2:
        // image occupies [tp - tls_aligned .. tp - tls_aligned + tls_filesz).
        let img_start = tp - tls_aligned;
        session.write_mem_all(img_start, &img.elf_bytes[f_start..f_end])?;
    }

    // TCB self-pointer: *(tp) = tp (tcbhead_t.tcb / %fs:0 self-reference).
    session.write_mem_all(tp, &tp.to_le_bytes())?;

    // Install FS base = tp. We drive arch_prctl(ARCH_SET_FS, tp) via syscall
    // injection to exercise that exact path (matching how the resident shim
    // would set its own FS), then also fold `tp` into the saved entry regs so
    // it persists across the register restores that inject_syscall /
    // run_blob_with_trap / detach perform (a bare arch_prctl would otherwise be
    // clobbered by the next SETREGS, which rewrites fs_base).
    session.inject_syscall_checked(SYS_ARCH_PRCTL, [ARCH_SET_FS, tp, 0, 0, 0, 0])?;
    session.set_persistent_fs_base(tp)?;

    Ok(tp)
}

/// **Step 5 — read the (relocated) DT_INIT_ARRAY fn pointers from the child.**
///
/// Unlike MCR (whose `.so` stores the vaddr in the init_array file bytes), the
/// SBI-M1 Rust cdylib leaves `.init_array` **zero on disk** — the ctor pointer
/// is materialised only by the `R_X86_64_RELATIVE` reloc at the init_array
/// slot. So we read the fn pointers back from the child image *after*
/// relocations have been applied; each is already an absolute child address.
fn read_init_array(session: &TraceeSession, base: u64, img: &StaticSoImage) -> Result<Vec<u64>> {
    if img.init_array_sz == 0 {
        return Ok(Vec::new());
    }
    let count = (img.init_array_sz / 8) as usize;
    let child_addr = base + img.init_array_vaddr;
    let mut buf = vec![0u8; count * 8];
    let n = session.read_mem(child_addr, &mut buf)?;
    if n != buf.len() {
        return Err(StaticInjectError::ElfParse(format!(
            "short read of init_array: {n} of {}",
            buf.len()
        )));
    }
    let mut fns = Vec::with_capacity(count);
    for i in 0..count {
        let ptr = read_u64(&buf, i * 8);
        if ptr == 0 {
            return Err(StaticInjectError::ElfParse(format!(
                "init_array[{i}] is null after relocation (reloc not applied?)"
            )));
        }
        fns.push(ptr);
    }
    Ok(fns)
}

/// Invoke a single init function in the child via an INT3 landing trap.
///
/// We reuse [`TraceeSession::run_blob_with_trap`] by planting a tiny trampoline
/// in a scratch page: the trampoline is just a `call <init_fn>` is *not*
/// PIC-friendly for an arbitrary far target, so instead we set RIP directly to
/// the init fn (which lives in the loaded image's RX pages) and use a scratch
/// page solely to hold the INT3 return trap. `run_blob_with_trap` writes the
/// (empty) blob at `blob_addr` and RIPs there — but we want RIP=init_fn, so we
/// drive the primitives directly here.
fn call_init_fn(session: &TraceeSession, init_fn: u64, trap_page: u64) -> Result<()> {
    // Empty blob: we don't run our own code, we run the loaded init fn. Put the
    // INT3 trap at trap_page and set RIP=init_fn with trap_page as return addr.
    // run_blob_with_trap(blob_addr=init_fn, blob=&[], trap_addr=trap_page)
    // writes a zero-length blob (no-op), plants INT3 at trap_page, pushes
    // trap_page as the return address, sets RIP=init_fn, CONT, waits for the
    // INT3 SIGTRAP when the ctor `ret`s, and restores regs.
    session.run_blob_with_trap(init_fn, &[], trap_page)?;
    Ok(())
}

/// **High-level entry — load + relocate + TLS + run DT_INIT_ARRAY.**
///
/// Given a live [`TraceeSession`] stopped at the target's entry point and a
/// path to the SBI-M1 `.so`, performs the full static-loader sequence and runs
/// the shim's constructor(s) inside the tracee. Does NOT detach — the caller
/// detaches (via [`TraceeSession::detach`]) to resume the target.
pub fn inject_runtime(session: &mut TraceeSession, so_path: &Path) -> Result<LoadedImage> {
    // 1. Parse.
    let img = StaticSoImage::parse(so_path)?;

    // 2. Map one RW region for the whole vaddr span, copy segments.
    let base = session.mmap_scratch(img.span_size, crate::PROT_READ | crate::PROT_WRITE)?;
    write_segments(session, base, &img)?;

    // 3. TLS block + FS base (before relocs so TPOFF64 uses the layout). The
    //    variant-2 offset only depends on the TLS image size, not the block
    //    address, so it is safe to compute relocs from tls_aligned alone.
    let tls_aligned = img.tls_aligned_size();

    // 4. Relocations.
    let relocs = apply_relocs(session, base, &img, tls_aligned)?;

    // 5. Install TLS / FS base.
    let tls_tp = setup_tls(session, &img)?;

    // 6. Protect segments (RX for text) now that relocs are written.
    protect_segments(session, base, &img)?;

    // 7. Read the relocated init_array and run each ctor under an INT3 trap.
    let init_fns = read_init_array(session, base, &img)?;
    // A dedicated executable scratch page for the return-trap byte.
    let trap_page = session.mmap_scratch(
        PAGE_SIZE,
        crate::PROT_READ | crate::PROT_WRITE | crate::PROT_EXEC,
    )?;
    for &fn_addr in &init_fns {
        call_init_fn(session, fn_addr, trap_page)?;
    }

    Ok(LoadedImage {
        base,
        span: img.span_size,
        init_fns,
        relocs,
        tls_tp: Some(tls_tp),
        bind_now: img.bind_now,
    })
}

/// Convenience: spawn `target` suspended (SBI-M2), inject+run the SBI-M1 `.so`,
/// and return the session (still attached, stopped at entry with regs restored)
/// plus the load result. The caller detaches to resume the target.
///
/// `stderr_fd`, when `Some`, is `dup2`'d over the child's fd 2 before `execve`
/// so the caller can capture both the target's and the injected ctor's output.
pub fn spawn_and_inject(
    target: &Path,
    argv: &[std::ffi::CString],
    envp: &[std::ffi::CString],
    so_path: &Path,
    stderr_fd: Option<std::os::fd::RawFd>,
) -> Result<(TraceeSession, LoadedImage)> {
    let mut session = TraceeSession::spawn_suspended(target, argv, envp, stderr_fd)?;
    let loaded = inject_runtime(&mut session, so_path)?;
    Ok((session, loaded))
}
