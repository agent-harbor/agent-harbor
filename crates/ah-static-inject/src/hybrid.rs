// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SBI-H1 — driver-side orchestration of scan + body-patch + trampoline.
//!
//! This ties the pieces together for the Hybrid-mode primary interception
//! layer:
//!
//! 1. **Inject** the H1 shim `.so` (the [`crate::elf_loader`] SBI-M3 loader) —
//!    it carries the vendored nim-stackable-hooks body-patch/trampoline C plus
//!    the small `ah_h1_install` glue ([`csrc/h1_installer.c`]).
//! 2. **Scan** the target's `.text` (read from the tracee) for `0f 05` sites,
//!    classifying by the preceding `mov eax, <nr>` ([`crate::syscall_scan`]).
//! 3. **Request** patching of the classified `(site, nr)` set: write an
//!    `ah_h1_request` into a tracee scratch page and call `ah_h1_install`,
//!    which builds a trampoline + emits a `log + jmp trampoline` hook + writes
//!    the 14-byte absolute-jump patch for each site (in-tracee).
//! 4. The caller then **detaches** — the target runs patched, no tracer.
//!
//! The *scanning* and *orchestration* run driver-side (Rust); the *patching +
//! trampoline building + hooks* run in-tracee via the vendored C. This split is
//! documented in the SBI-H1 report: driver-side scan is simplest and needs no
//! tracee code, while the patch/trampoline MUST be in-tracee so they survive
//! detach.

//! ## Platform
//!
//! The orchestration here is arch-agnostic (it drives the arch-mapped
//! [`TraceeSession`] + the arch-specific `ah_h1_install` in the injected shim),
//! so it compiles on both x86_64 (the reference) and aarch64 (SBI-A5a: the
//! scan → body-patch → exec-route core). The `arm_backstop` path resolves the
//! H3 seccomp symbol only when the caller passes its address, so it stays inert
//! on aarch64 (where the shim carries no `ah_h3_arm_req`).
#![cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]

use crate::Result;
use crate::driver::TraceeSession;
use crate::error::StaticInjectError;
use crate::syscall_scan::SyscallSite;

/// Layout mirror of `struct ah_h1_site_req` in `csrc/h1_installer.c`.
#[repr(C)]
#[derive(Clone, Copy)]
struct AhH1SiteReq {
    site_addr: u64,
    nr: i64,
}

const AH_H1_MAX_SITES: usize = 64;

/// Layout mirror of `struct ah_h1_request` in `csrc/h1_installer.c`.
///
/// `site_count`/`patched_count`/`last_diagnostic` + a fixed `sites[64]` array.
#[repr(C)]
struct AhH1Request {
    site_count: u32,
    patched_count: u32,
    last_diagnostic: i64,
    sites: [AhH1SiteReq; AH_H1_MAX_SITES],
}

/// Outcome of an H1 install request.
#[derive(Debug, Clone)]
pub struct HybridInstallOutcome {
    /// Child address of the resolved `ah_h1_install` entry.
    pub install_fn: u64,
    /// Sites requested (classified `(site, nr)` pairs sent to the installer).
    pub requested: Vec<(u64, i64)>,
    /// Sites the installer reported patched (return value / `patched_count`).
    pub patched: u32,
    /// Last non-OK diagnostic the installer recorded, or 0.
    pub last_diagnostic: i64,
}

/// Resolve an exported symbol's vaddr from a `.so`'s dynamic symbol table by
/// name (used to find `ah_h1_install` in the injected H1 shim).
///
/// Minimal ELF64 dynsym walk over the on-disk bytes: locates `DT_SYMTAB` /
/// `DT_STRTAB` / `DT_HASH` (for the symbol count) and returns the first
/// defined symbol whose name matches. Returns the **file vaddr** (add the load
/// base to get the child address).
pub fn resolve_dynsym_vaddr(so_bytes: &[u8], name: &str) -> Option<u64> {
    // --- ELF header ---
    if so_bytes.len() < 64 || &so_bytes[0..4] != b"\x7fELF" || so_bytes[4] != 2 {
        return None;
    }
    let rd_u64 = |o: usize| -> Option<u64> {
        Some(u64::from_le_bytes(so_bytes.get(o..o + 8)?.try_into().ok()?))
    };
    let rd_u16 = |o: usize| -> Option<u16> {
        Some(u16::from_le_bytes(so_bytes.get(o..o + 2)?.try_into().ok()?))
    };

    let e_phoff = rd_u64(0x20)? as usize;
    let e_phentsize = rd_u16(0x36)? as usize;
    let e_phnum = rd_u16(0x38)? as usize;

    // --- find PT_DYNAMIC (p_type == 2) ---
    const PT_DYNAMIC: u32 = 2;
    let rd_u32 = |o: usize| -> Option<u32> {
        Some(u32::from_le_bytes(so_bytes.get(o..o + 4)?.try_into().ok()?))
    };
    let mut dyn_vaddr = None;
    let mut dyn_filesz = 0u64;
    for i in 0..e_phnum {
        let ph = e_phoff + i * e_phentsize;
        if rd_u32(ph)? == PT_DYNAMIC {
            dyn_vaddr = Some(rd_u64(ph + 0x10)?); // p_vaddr
            dyn_filesz = rd_u64(ph + 0x20)?; // p_filesz
            break;
        }
    }
    let dyn_vaddr = dyn_vaddr?;

    // Build a vaddr->file-offset mapping from PT_LOAD segments.
    const PT_LOAD: u32 = 1;
    let vaddr_to_off = |vaddr: u64| -> Option<usize> {
        for i in 0..e_phnum {
            let ph = e_phoff + i * e_phentsize;
            if rd_u32(ph)? != PT_LOAD {
                continue;
            }
            let p_off = rd_u64(ph + 0x08)?;
            let p_vaddr = rd_u64(ph + 0x10)?;
            let p_filesz = rd_u64(ph + 0x20)?;
            if vaddr >= p_vaddr && vaddr < p_vaddr + p_filesz {
                return Some((p_off + (vaddr - p_vaddr)) as usize);
            }
        }
        None
    };

    // --- walk the .dynamic array ---
    const DT_HASH: i64 = 4;
    const DT_STRTAB: i64 = 5;
    const DT_SYMTAB: i64 = 6;
    const DT_GNU_HASH: i64 = 0x6fff_fef5;
    let dyn_off = vaddr_to_off(dyn_vaddr)?;
    let mut symtab_v = 0u64;
    let mut strtab_v = 0u64;
    let mut hash_v = 0u64;
    let mut gnu_hash_v = 0u64;
    let ndyn = (dyn_filesz / 16) as usize;
    for i in 0..ndyn {
        let e = dyn_off + i * 16;
        let tag = i64::from_le_bytes(so_bytes.get(e..e + 8)?.try_into().ok()?);
        let val = rd_u64(e + 8)?;
        match tag {
            0 => break, // DT_NULL
            DT_SYMTAB => symtab_v = val,
            DT_STRTAB => strtab_v = val,
            DT_HASH => hash_v = val,
            DT_GNU_HASH => gnu_hash_v = val,
            _ => {}
        }
    }
    if symtab_v == 0 || strtab_v == 0 {
        return None;
    }
    let symtab_off = vaddr_to_off(symtab_v)?;
    let strtab_off = vaddr_to_off(strtab_v)?;

    // Determine the symbol count. Prefer DT_HASH (nchain == symbol count).
    const SYM64_SIZE: usize = 24;
    let nsyms = if hash_v != 0 {
        let h = vaddr_to_off(hash_v)?;
        // hash: [nbucket u32][nchain u32]...; nchain == number of dynsyms.
        rd_u32(h + 4)? as usize
    } else if gnu_hash_v != 0 {
        // Fall back: scan symbols until the string offset runs past strtab or a
        // large cap. GNU-hash symbol count is not directly stored; cap-scan.
        4096
    } else {
        return None;
    };

    for idx in 0..nsyms {
        let s = symtab_off + idx * SYM64_SIZE;
        let st_name = rd_u32(s)? as usize;
        let st_value = rd_u64(s + 8)?;
        let st_shndx = rd_u16(s + 6)?;
        if st_name == 0 || st_shndx == 0 {
            continue; // undefined / no-name
        }
        // Read the NUL-terminated name from strtab.
        let name_off = strtab_off + st_name;
        let mut end = name_off;
        while end < so_bytes.len() && so_bytes[end] != 0 {
            end += 1;
        }
        if let Ok(sym_name) = std::str::from_utf8(&so_bytes[name_off..end]) {
            if sym_name == name {
                return Some(st_value);
            }
        }
    }
    None
}

/// Read a `.text`-covering executable image out of the tracee.
///
/// Reads `[start, end)` from the target's executable mapping via
/// [`TraceeSession::read_mem`]. `start`/`end` are absolute child addresses.
pub fn read_tracee_range(session: &TraceeSession, start: u64, end: u64) -> Result<Vec<u8>> {
    if end <= start {
        return Ok(Vec::new());
    }
    let len = (end - start) as usize;
    let mut buf = vec![0u8; len];
    let n = session.read_mem(start, &mut buf)?;
    buf.truncate(n);
    Ok(buf)
}

/// Drive the in-tracee H1 install for the given classified sites.
///
/// * `install_fn_child` — child address of `ah_h1_install` (resolve via
///   [`resolve_dynsym_vaddr`] + load base).
/// * `sites` — classified `(site_addr, nr)` pairs to patch. Only those with a
///   decodable `nr` and a ≥14-byte window make sense to patch; the caller
///   filters.
///
/// Writes the request into a fresh tracee scratch page, calls the installer via
/// an INT3 trap, and reads back the result.
pub fn install_patches(
    session: &TraceeSession,
    install_fn_child: u64,
    sites: &[(u64, i64)],
) -> Result<HybridInstallOutcome> {
    if sites.len() > AH_H1_MAX_SITES {
        return Err(StaticInjectError::ElfParse(format!(
            "too many H1 sites ({}) — max {AH_H1_MAX_SITES}",
            sites.len()
        )));
    }

    // Build the request struct in Rust and serialise it to the exact C layout.
    let mut req_bytes = Vec::with_capacity(std::mem::size_of::<AhH1Request>());
    let site_count = sites.len() as u32;
    req_bytes.extend_from_slice(&site_count.to_le_bytes()); // site_count
    req_bytes.extend_from_slice(&0u32.to_le_bytes()); // patched_count
    req_bytes.extend_from_slice(&0i64.to_le_bytes()); // last_diagnostic
    for i in 0..AH_H1_MAX_SITES {
        if let Some(&(addr, nr)) = sites.get(i) {
            req_bytes.extend_from_slice(&addr.to_le_bytes());
            req_bytes.extend_from_slice(&nr.to_le_bytes());
        } else {
            req_bytes.extend_from_slice(&0u64.to_le_bytes());
            req_bytes.extend_from_slice(&0i64.to_le_bytes());
        }
    }
    debug_assert_eq!(req_bytes.len(), std::mem::size_of::<AhH1Request>());

    // A scratch page for the request + a separate trap page.
    let req_page = session.mmap_scratch(
        req_bytes.len().max(4096) as u64,
        crate::PROT_READ | crate::PROT_WRITE,
    )?;
    session.write_mem_all(req_page, &req_bytes)?;

    let trap_page = session.mmap_scratch(
        4096,
        crate::PROT_READ | crate::PROT_WRITE | crate::PROT_EXEC,
    )?;

    let rc = session.call_fn_with_trap(install_fn_child, req_page, trap_page)?;

    // Read back patched_count + last_diagnostic from the request page.
    let mut hdr = [0u8; 16];
    session.read_mem(req_page, &mut hdr)?;
    let patched = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
    let last_diagnostic = i64::from_le_bytes(hdr[8..16].try_into().unwrap());

    Ok(HybridInstallOutcome {
        install_fn: install_fn_child,
        requested: sites.to_vec(),
        patched: patched.max(rc as u32),
        last_diagnostic,
    })
}

/// Layout mirror of `struct ah_h3_arm_request` in `csrc/h3_backstop.c`.
///
/// The driver writes this into a tracee scratch page and calls `ah_h3_arm_req`
/// (via [`TraceeSession::call_fn_with_trap`]) to arm the SBI-H3 seccomp
/// PC-range backstop after scan+patch, before detach.
#[repr(C)]
struct AhH3ArmRequest {
    want_notif: i32,
    auto_hook: i32,
    hook_start: u64,
    hook_end: u64,
    notify_sock: u64,
    rc: i64,
    listener_fd: i64,
    send_rc: i64,
    last_stage: i32,
    last_errno: i32,
    text_start: u64,
    text_end: u64,
}

/// Outcome of arming the SBI-H3 seccomp backstop in the tracee.
#[derive(Debug, Clone)]
pub struct BackstopArmOutcome {
    /// Child address of the resolved `ah_h3_arm_req` entry.
    pub arm_fn: u64,
    /// Whether `execve`/`execveat` were routed to `SECCOMP_RET_USER_NOTIF`.
    pub want_notif: bool,
    /// `ah_h3_arm` return code (0 = armed).
    pub rc: i64,
    /// The listener fd (child-side) when `want_notif`, else `-1`. This is the
    /// fd inside the TRACEE; a real notifier would receive it over `SCM_RIGHTS`.
    pub listener_fd: i64,
    /// Result of exporting the listener fd via `SCM_RIGHTS` to a notifier
    /// socket (0 = sent OK; non-zero / negative = not requested or failed).
    pub send_rc: i64,
    /// Install stage on failure (see `ah_h3_last_stage`), or 0.
    pub last_stage: i32,
    /// `errno` on failure, or 0.
    pub last_errno: i32,
    /// Discovered shim `.text` allowlist bounds `[start, end)` (diagnostics).
    pub text_start: u64,
    pub text_end: u64,
}

/// Drive the in-tracee SBI-H3 backstop arming.
///
/// * `arm_fn_child` — child address of `ah_h3_arm_req` (resolve via
///   [`resolve_dynsym_vaddr`] + load base).
/// * `want_notif` — when `true`, `execve`/`execveat` are routed to
///   `SECCOMP_RET_USER_NOTIF` and the filter is installed with
///   `SECCOMP_FILTER_FLAG_NEW_LISTENER`; the returned listener fd (child-side)
///   is reported in [`BackstopArmOutcome::listener_fd`]. When `false`, ALL
///   non-allowlisted syscalls (including exec) route to `SECCOMP_RET_TRAP` →
///   the in-process SIGSYS handler (the pure in-process mode used by the
///   non-exec proof).
///
/// The H1 hook-pool PC range is auto-discovered in-tracee (so a body-patched
/// site's re-issued syscall is allowlisted and does not double-trap). Must be
/// called AFTER `install_patches` (so the pool exists) and BEFORE detach.
///
/// When `want_notif` is set and `notify_sock` is `Some(path)`, the captured
/// USER_NOTIF listener fd is exported (in-tracee, via `SCM_RIGHTS`) to a
/// notifier listening on that AF_UNIX path — so an external process can service
/// `SECCOMP_IOCTL_NOTIF_RECV` on missed execs after detach.
pub fn arm_backstop(
    session: &TraceeSession,
    arm_fn_child: u64,
    want_notif: bool,
    notify_sock: Option<&str>,
) -> Result<BackstopArmOutcome> {
    // If a notifier socket path is given, stage it in a tracee scratch page and
    // pass its child address to the shim.
    let notify_sock_child = if let Some(path) = notify_sock {
        let mut bytes = path.as_bytes().to_vec();
        bytes.push(0); // NUL-terminate for the C side.
        let page = session.mmap_scratch(
            bytes.len().max(4096) as u64,
            crate::PROT_READ | crate::PROT_WRITE,
        )?;
        session.write_mem_all(page, &bytes)?;
        page
    } else {
        0
    };

    // Serialise to the exact C layout.
    let mut req_bytes = Vec::with_capacity(std::mem::size_of::<AhH3ArmRequest>());
    req_bytes.extend_from_slice(&i32::from(want_notif).to_le_bytes()); // want_notif
    req_bytes.extend_from_slice(&1i32.to_le_bytes()); // auto_hook
    req_bytes.extend_from_slice(&0u64.to_le_bytes()); // hook_start
    req_bytes.extend_from_slice(&0u64.to_le_bytes()); // hook_end
    req_bytes.extend_from_slice(&notify_sock_child.to_le_bytes()); // notify_sock
    req_bytes.extend_from_slice(&0i64.to_le_bytes()); // rc
    req_bytes.extend_from_slice(&(-1i64).to_le_bytes()); // listener_fd
    req_bytes.extend_from_slice(&0i64.to_le_bytes()); // send_rc
    req_bytes.extend_from_slice(&0i32.to_le_bytes()); // last_stage
    req_bytes.extend_from_slice(&0i32.to_le_bytes()); // last_errno
    req_bytes.extend_from_slice(&0u64.to_le_bytes()); // text_start
    req_bytes.extend_from_slice(&0u64.to_le_bytes()); // text_end
    debug_assert_eq!(req_bytes.len(), std::mem::size_of::<AhH3ArmRequest>());

    let req_page = session.mmap_scratch(
        req_bytes.len().max(4096) as u64,
        crate::PROT_READ | crate::PROT_WRITE,
    )?;
    session.write_mem_all(req_page, &req_bytes)?;

    let trap_page = session.mmap_scratch(
        4096,
        crate::PROT_READ | crate::PROT_WRITE | crate::PROT_EXEC,
    )?;

    let _rc = session.call_fn_with_trap(arm_fn_child, req_page, trap_page)?;

    // Read the full request back to recover all out-fields.
    let mut out = vec![0u8; req_bytes.len()];
    session.read_mem(req_page, &mut out)?;
    let rd_i64 = |o: usize| i64::from_le_bytes(out[o..o + 8].try_into().unwrap());
    let rd_u64 = |o: usize| u64::from_le_bytes(out[o..o + 8].try_into().unwrap());
    let rd_i32 = |o: usize| i32::from_le_bytes(out[o..o + 4].try_into().unwrap());

    // Offsets per the #[repr(C)] layout (8-byte aligned for the u64/i64s):
    //   want_notif @0, auto_hook @4, hook_start @8, hook_end @16,
    //   notify_sock @24, rc @32, listener_fd @40, send_rc @48,
    //   last_stage @56, last_errno @60, text_start @64, text_end @72.
    Ok(BackstopArmOutcome {
        arm_fn: arm_fn_child,
        want_notif,
        rc: rd_i64(32),
        listener_fd: rd_i64(40),
        send_rc: rd_i64(48),
        last_stage: rd_i32(56),
        last_errno: rd_i32(60),
        text_start: rd_u64(64),
        text_end: rd_u64(72),
    })
}

/// Filter classified [`SyscallSite`]s to those patchable via the 14-byte
/// absolute jump: a decodable `nr` and the `b8 <imm32>; 0f 05` window
/// (`window_len >= 7`, which affords the 14-byte patch when combined with
/// following bytes — the trampoline decoder verifies relocatability in-tracee).
#[must_use]
pub fn patchable_sites(sites: &[SyscallSite]) -> Vec<(u64, i64)> {
    sites.iter().filter_map(|s| s.nr.map(|nr| (s.addr, i64::from(nr)))).collect()
}
