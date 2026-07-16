// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Minimal, dependency-free ELF sniff used to decide whether a target binary is
//! **LD_PRELOAD-immune** — i.e. statically linked / static-pie / Go — so the
//! caller can route its launch through the SBI-M4a ptrace execve-supervisor
//! instead of the `LD_PRELOAD` command-trace shim.
//!
//! The single load-bearing fact is the presence of a **program interpreter**
//! (`PT_INTERP`). A dynamically-linked ELF carries a `PT_INTERP` segment naming
//! its `ld.so`; the kernel loads that interpreter, which honours `LD_PRELOAD`,
//! so the command-trace shim loads and symbol-hooks `execve`. A static /
//! static-pie / Go binary has **no** `PT_INTERP`: the kernel jumps straight to
//! `_start`, `ld.so` never runs, and the shim `.so` is never loaded — the exact
//! case SBI-M4 must catch with the external ptrace supervisor.
//!
//! This is a pure byte-level parser (no `libc`, no ptrace), so it compiles and
//! runs on every host; the supervisor path it gates is Linux/x86_64-only but the
//! *decision* (should we take that path?) is made portably.

use std::path::{Path, PathBuf};

/// ELF program-header type for the interpreter segment.
const PT_INTERP: u32 = 3;
const EHDR64_SIZE: usize = 64;
const PHDR64_SIZE: usize = 56;

/// Returns `true` iff `path` is an ELF that carries a `PT_INTERP` program header
/// — i.e. it is dynamically linked and therefore honours `LD_PRELOAD`.
///
/// Returns `false` when the file has no `PT_INTERP` (static / static-pie / Go),
/// and — deliberately fail-safe toward the UNCHANGED `LD_PRELOAD` path — also
/// `false` when the file cannot be read or is not a well-formed little-endian
/// ELF64 we understand. A caller decides "route through the supervisor" only
/// when this returns `false` AND the other strict gates (remote routing +
/// allowlist mode) hold, so an unreadable/foreign file never *silently* diverts
/// a normal dynamic agent onto the ptrace path: the whole point is that a
/// misparse errs toward the byte-identical historical behaviour.
///
/// Note: `false` here is the "immune / take the supervisor" signal only in the
/// specific combination the gate enforces; on its own it just means "no
/// interpreter segment or not parseable".
#[must_use]
pub fn has_pt_interp(path: &Path) -> bool {
    match std::fs::read(path) {
        Ok(bytes) => bytes_have_pt_interp(&bytes),
        Err(_) => {
            // Unreadable: treat as "has interp" so the caller keeps the
            // UNCHANGED dynamic `LD_PRELOAD` launch (never divert to ptrace on a
            // file we could not even open).
            true
        }
    }
}

/// The inverse convenience: `true` when the target is LD_PRELOAD-immune (no
/// `PT_INTERP`) and thus a candidate for the ptrace execve-supervisor. A file we
/// cannot parse is reported as NOT immune (keep the historical dynamic path).
#[must_use]
pub fn is_ld_preload_immune(path: &Path) -> bool {
    match std::fs::read(path) {
        Ok(bytes) => match parse_has_pt_interp(&bytes) {
            Some(has) => !has,
            None => false, // unparseable → not immune → keep dynamic path
        },
        Err(_) => false,
    }
}

/// Like [`is_ld_preload_immune`], but first **resolves shell-wrapper launch
/// chains** so a static agent hidden behind Nix `#!`-script wrappers is still
/// detected.
///
/// Real static agents are frequently shipped behind a chain of trivial launcher
/// scripts. grok is the concrete case (verified 2026-07-10):
///
/// ```text
/// bin/grok             (#!bash)  → exec bwrap … -- libexec/grok/grok-launcher "$@"
/// grok-launcher        (#!bash)  → exec -a "grok" libexec/grok/grok --no-auto-update "$@"
/// libexec/grok/grok    (ELF, static-pie linked, NO PT_INTERP)   ← the real agent
/// ```
///
/// Sniffing only `bin/grok` sees a `#!bash` script (dynamic) and would wrongly
/// skip the supervisor. This walks such single-`exec` wrapper scripts (bounded
/// depth) to the terminal ELF and sniffs THAT. The ptrace supervisor itself
/// follows the exec chain at runtime (proven: it catches the static grok's
/// execve even through bubblewrap's namespace), so entering it for grok is
/// correct; this resolver just makes the *launch-time decision* see the real
/// binary.
///
/// A file that is already an ELF is sniffed directly. A script we cannot resolve
/// to a terminal ELF returns `false` (keep the dynamic path — fail-safe).
#[must_use]
pub fn is_ld_preload_immune_resolving_wrappers(path: &Path) -> bool {
    let terminal = resolve_wrapper_chain(path, 8);
    let target = terminal.as_deref().unwrap_or(path);
    // On macOS the injection vector is `DYLD_INSERT_LIBRARIES`, not `LD_PRELOAD`,
    // and a static / hardened-runtime Mach-O silently ignores it (the exact leak
    // the guard exists to prevent). Consult the Mach-O sniff there; the ELF sniff
    // returns `false` for a Mach-O, so without this the guard would no-op on
    // every macOS agent. SBI-macOS Tier 1.
    #[cfg(target_os = "macos")]
    {
        if crate::macho_sniff::is_dyld_immune(target) {
            return true;
        }
    }
    is_ld_preload_immune(target)
}

/// Public wrapper-chain resolver: given a launch path (possibly a chain of
/// `#!` wrapper scripts, e.g. grok's `bin/grok` → `grok-launcher` →
/// `libexec/grok/grok`), return the terminal program path (the real ELF).
///
/// Returns the input path unchanged if it is already an ELF (or unresolvable).
/// This is the same resolution the launch-time LD_PRELOAD-immunity decision
/// uses; SBI-H1 read-only scan coverage on the real grok binary uses it to
/// locate `libexec/grok/grok`.
#[must_use]
pub fn resolve_terminal_elf(path: &Path) -> std::path::PathBuf {
    resolve_wrapper_chain(path, 8).unwrap_or_else(|| path.to_path_buf())
}

/// Follow a chain of trivial `#!`-interpreter wrapper scripts whose body is a
/// single `exec …` line, returning the terminal program path (the first
/// non-script, i.e. an ELF or an unreadable/unknown file). Bounded by `depth`.
///
/// Recognizes two shapes the Nix agent wrappers use:
///   * `exec <prog> <args…>` — the program is the first token after `exec`
///     (ignoring an `-a "<name>"` argv[0] override);
///   * `exec … bwrap … -- <prog> <args…>` — the sandbox launcher passes the real
///     program after a `--` separator; take the FIRST token after `--`.
///
/// Returns `None` if `path` is not a `#!` script (caller sniffs it directly).
fn resolve_wrapper_chain(path: &Path, depth: usize) -> Option<PathBuf> {
    let mut current = path.to_path_buf();
    for _ in 0..depth {
        let bytes = std::fs::read(&current).ok()?;
        // An ELF (or anything not starting with `#!`) is terminal.
        if !bytes.starts_with(b"#!") {
            return Some(current);
        }
        let text = String::from_utf8_lossy(&bytes);
        let exec_line = text
            .lines()
            .map(str::trim)
            .find(|l| l.starts_with("exec ") || l.starts_with("exec\t"))?;
        let next = parse_exec_target(exec_line)?;
        current = PathBuf::from(next);
    }
    Some(current)
}

/// Extract the real program path from a single wrapper `exec …` line.
fn parse_exec_target(exec_line: &str) -> Option<String> {
    let toks = shell_split(exec_line);
    // Drop the leading `exec`.
    let mut it = toks.iter().skip(1).peekable();

    // Prefer the token immediately after a `--` separator (bwrap-style), which is
    // the real program the sandbox launches.
    if let Some(pos) = toks.iter().position(|t| t == "--") {
        if let Some(after) = toks.get(pos + 1) {
            if !after.is_empty() {
                return Some(after.clone());
            }
        }
    }

    // Otherwise the first non-flag token is the program, skipping an `-a NAME`
    // argv[0] override (`exec -a "grok" /path/to/grok …`).
    while let Some(&tok) = it.peek() {
        if tok == "-a" {
            it.next(); // consume -a
            it.next(); // consume the NAME
            continue;
        }
        return Some(tok.clone());
    }
    None
}

/// A tiny shell tokenizer: splits on unquoted whitespace, honoring `'…'` and
/// `"…"` quoting (no expansion — sufficient for the fixed Nix wrapper lines).
fn shell_split(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = s.chars().peekable();
    let mut in_single = false;
    let mut in_double = false;
    let mut have_tok = false;
    while let Some(c) = chars.next() {
        match c {
            '\'' if !in_double => {
                in_single = !in_single;
                have_tok = true;
            }
            '"' if !in_single => {
                in_double = !in_double;
                have_tok = true;
            }
            '\\' if in_double => {
                if let Some(&n) = chars.peek() {
                    cur.push(n);
                    chars.next();
                }
            }
            c if c.is_whitespace() && !in_single && !in_double => {
                if have_tok {
                    out.push(std::mem::take(&mut cur));
                    have_tok = false;
                }
            }
            c => {
                cur.push(c);
                have_tok = true;
            }
        }
    }
    if have_tok {
        out.push(cur);
    }
    out
}

/// `true` when the ELF image bytes carry a `PT_INTERP` segment. A non-ELF or
/// malformed image is reported as `true` (fail-safe toward the dynamic path).
#[must_use]
pub fn bytes_have_pt_interp(bytes: &[u8]) -> bool {
    parse_has_pt_interp(bytes).unwrap_or(true)
}

/// Core parse: `Some(true)`/`Some(false)` when the image is a well-formed
/// little-endian ELF64 whose program headers we could walk; `None` when the
/// bytes are not a shape we understand (caller decides the fail-safe direction).
fn parse_has_pt_interp(data: &[u8]) -> Option<bool> {
    if data.len() < EHDR64_SIZE {
        return None;
    }
    if &data[0..4] != b"\x7fELF" {
        return None;
    }
    if data[4] != 2 {
        return None; // not ELF64
    }
    if data[5] != 1 {
        return None; // not little-endian
    }

    let ph_off = read_u64(data, 32) as usize;
    let ph_entsz = read_u16(data, 54) as usize;
    let ph_num = read_u16(data, 56) as usize;
    if ph_entsz != PHDR64_SIZE || ph_num == 0 {
        return None;
    }

    for i in 0..ph_num {
        let base = ph_off.checked_add(i.checked_mul(PHDR64_SIZE)?)?;
        if base.checked_add(4)? > data.len() {
            return None;
        }
        if read_u32(data, base) == PT_INTERP {
            return Some(true);
        }
    }
    Some(false)
}

fn read_u16(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

fn read_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn read_u64(buf: &[u8], off: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&buf[off..off + 8]);
    u64::from_le_bytes(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal ELF64 header + one program header of the given type, enough for
    /// the sniff to walk the phdr table.
    fn synth_elf(pt_types: &[u32]) -> Vec<u8> {
        let ph_off = EHDR64_SIZE;
        let mut v = vec![0u8; ph_off + pt_types.len() * PHDR64_SIZE];
        v[0..4].copy_from_slice(b"\x7fELF");
        v[4] = 2; // ELF64
        v[5] = 1; // little-endian
        // e_type = ET_DYN (3) — value is irrelevant to the interp sniff.
        v[16..18].copy_from_slice(&3u16.to_le_bytes());
        v[32..40].copy_from_slice(&(ph_off as u64).to_le_bytes()); // e_phoff
        v[54..56].copy_from_slice(&(PHDR64_SIZE as u16).to_le_bytes()); // e_phentsize
        v[56..58].copy_from_slice(&(pt_types.len() as u16).to_le_bytes()); // e_phnum
        for (i, &t) in pt_types.iter().enumerate() {
            let base = ph_off + i * PHDR64_SIZE;
            v[base..base + 4].copy_from_slice(&t.to_le_bytes());
        }
        v
    }

    #[test]
    fn detects_pt_interp() {
        // PT_LOAD (1), PT_INTERP (3), PT_DYNAMIC (2).
        let dynamic = synth_elf(&[1, 3, 2]);
        assert!(bytes_have_pt_interp(&dynamic));
        assert!(parse_has_pt_interp(&dynamic) == Some(true));
    }

    #[test]
    fn detects_static_no_interp() {
        // static-pie shape: PT_LOAD + PT_DYNAMIC but NO PT_INTERP.
        let static_pie = synth_elf(&[1, 2, 7]);
        assert!(!parse_has_pt_interp(&static_pie).unwrap());
    }

    #[test]
    fn non_elf_is_failsafe_dynamic() {
        // A shell script / unreadable shape must NOT be reported as immune.
        assert!(bytes_have_pt_interp(b"#!/bin/sh\necho hi\n"));
        assert_eq!(parse_has_pt_interp(b"#!/bin/sh\n"), None);
    }

    #[test]
    fn parses_bwrap_exec_target() {
        // grok's `bin/grok` wrapper line: the real program is the first token
        // after `--` (the bwrap `-- <launcher>`), NOT bwrap itself.
        let line = "exec /nix/store/x/bin/bwrap --dev-bind / / --symlink /a /bin/sh -- \
                    /nix/store/g/libexec/grok/grok-launcher \"$@\"";
        assert_eq!(
            parse_exec_target(line).as_deref(),
            Some("/nix/store/g/libexec/grok/grok-launcher")
        );
    }

    #[test]
    fn parses_exec_dash_a_target() {
        // grok-launcher line: `exec -a "grok" /path/grok --no-auto-update "$@"`.
        // The `-a NAME` argv[0] override is skipped; the program is the path.
        let line = "exec -a \"grok\" \"/nix/store/g/libexec/grok/grok\"  --no-auto-update \"$@\"";
        assert_eq!(
            parse_exec_target(line).as_deref(),
            Some("/nix/store/g/libexec/grok/grok")
        );
    }

    #[test]
    fn resolves_wrapper_chain_to_terminal_elf() {
        // bin/grok (#!bash → bwrap … -- launcher) → grok-launcher (#!bash → exec
        // -a grok STATIC) → static ELF. Synthesize the chain in a tempdir.
        //
        // Embed paths using forward-slash separators — on Windows the tempdir
        // display form uses `\`, which the shim's `shell_split` treats as a
        // backslash-escape inside double-quotes (matching bash semantics),
        // mangling `C:\Users\…` into `C:Users…` and breaking the parse.
        // Forward slashes work identically on both hosts for filesystem I/O.
        let dir = tempfile::tempdir().unwrap();
        let bash_path = |p: &Path| p.to_string_lossy().replace('\\', "/");
        let static_bin = dir.path().join("grok-static");
        std::fs::write(&static_bin, synth_elf(&[1, 2, 7])).unwrap(); // no PT_INTERP
        let launcher = dir.path().join("grok-launcher");
        std::fs::write(
            &launcher,
            format!(
                "#!/bin/bash -e\nexec -a \"grok\" \"{}\" --no-auto-update \"$@\"\n",
                bash_path(&static_bin)
            ),
        )
        .unwrap();
        let top = dir.path().join("grok");
        std::fs::write(
            &top,
            format!(
                "#!/bin/bash\nexec /usr/bin/bwrap --dev-bind / / -- {} \"$@\"\n",
                bash_path(&launcher)
            ),
        )
        .unwrap();

        let terminal = resolve_wrapper_chain(&top, 8).unwrap();
        assert_eq!(terminal, PathBuf::from(bash_path(&static_bin)));
        assert!(is_ld_preload_immune_resolving_wrappers(&top));
        // Sniffing the top script WITHOUT wrapper resolution sees a #!bash script
        // (non-ELF) → not immune → keep dynamic path.
        assert!(!is_ld_preload_immune(&top));
    }

    #[test]
    fn this_test_binary_is_dynamic_or_static_consistently() {
        // The compiled test binary itself is a real ELF; the two entry points
        // must agree.
        let exe = std::env::current_exe().unwrap();
        assert_eq!(has_pt_interp(&exe), !is_ld_preload_immune(&exe));
    }
}
