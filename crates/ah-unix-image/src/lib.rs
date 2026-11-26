// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which executable images the AgentHarborFS interpose shim can load into.
//!
//! A process bound to an interpose branch sees the branch only because the
//! shim is loaded into it (`LD_PRELOAD` on Linux, `DYLD_INSERT_LIBRARIES` on
//! macOS). An image the dynamic loader never loads the shim into would run
//! **unbound** and write into the source, so a bound process must not start
//! one (`specs/CLI/snapshot.md` § `ah branch exec`, "Branches isolated by
//! process interposition"; `specs/AgentHarborFS/AgentHarborFS.md`
//! § Interpose). Two places decide it and must agree:
//!
//! - `ah branch exec`, before it starts `CMD` (exit `126` when `CMD` is such
//!   an image), and
//! - the shim's `execve`/`posix_spawn` hooks, for every image a bound process
//!   starts (`EPERM`).
//!
//! The rules:
//!
//! - **Linux**: an ELF image without a `PT_INTERP` program header is
//!   statically linked (a static or static-PIE executable). The kernel maps
//!   it without `ld.so`, so `LD_PRELOAD` is never read.
//! - **macOS**: a file carrying `SF_RESTRICTED` is SIP-protected. `dyld`
//!   strips `DYLD_INSERT_LIBRARIES` for it.
//! - A `#!` script is decided by its interpreter, followed as the kernel
//!   follows it (at most [`MAX_INTERPRETER_DEPTH`] levels).
//!
//! Anything else (a dynamically linked ELF, a Mach-O without the flag, a file
//! that is not an image at all) is not refused here: the kernel decides
//! whether it runs, and the shim is loaded into whatever it does run.
//!
//! The crate is dependency-free, like `ah-win-image`: it runs inside the
//! shim's `execve` hook in arbitrary processes.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// How many `#!` interpreters are followed, as Linux's `BINPRM_MAX_RECURSION`
/// (4) does; a deeper chain is left for the kernel to refuse.
pub const MAX_INTERPRETER_DEPTH: usize = 4;

/// Why the shim cannot load into an image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unloadable {
    /// A statically linked ELF image (no `PT_INTERP`): the kernel starts it
    /// without the dynamic loader.
    StaticallyLinked {
        /// The image (for a script, its interpreter).
        image: PathBuf,
    },
    /// A SIP-protected macOS image (`SF_RESTRICTED`): `dyld` ignores
    /// `DYLD_INSERT_LIBRARIES` for it.
    SipProtected {
        /// The image (for a script, its interpreter).
        image: PathBuf,
    },
}

impl Unloadable {
    /// The image that cannot be loaded into.
    pub fn image(&self) -> &Path {
        match self {
            Unloadable::StaticallyLinked { image } | Unloadable::SipProtected { image } => image,
        }
    }

    /// Why, in a few words, for a diagnostic.
    pub fn reason(&self) -> &'static str {
        match self {
            Unloadable::StaticallyLinked { .. } => "it is statically linked",
            Unloadable::SipProtected { .. } => "it is SIP-protected",
        }
    }
}

impl std::fmt::Display for Unloadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} cannot be started bound to an interpose branch: {}, so the AgentHarborFS \
             interpose shim cannot be loaded into it and it would run unbound",
            self.image().display(),
            self.reason()
        )
    }
}

/// Whether the shim cannot load into the image at `path` (or, for a `#!`
/// script, into its interpreter).
///
/// `Ok(None)`: nothing here refuses it. `Err`: the file could not be read;
/// callers that must fail closed treat that as their own refusal, the
/// others let the kernel report it.
pub fn shim_cannot_load(path: &Path) -> io::Result<Option<Unloadable>> {
    let mut current = path.to_path_buf();
    for _ in 0..=MAX_INTERPRETER_DEPTH {
        let mut file = File::open(&current)?;
        let mut head = [0u8; 256];
        let len = read_up_to(&mut file, &mut head)?;
        let head = &head[..len];
        if let Some(interpreter) = shebang_interpreter(head) {
            current = interpreter;
            continue;
        }
        if sip_protected(&file)? {
            return Ok(Some(Unloadable::SipProtected { image: current }));
        }
        if head.starts_with(ELF_MAGIC) {
            return Ok(match elf_has_interpreter(&mut file)? {
                Some(false) => Some(Unloadable::StaticallyLinked { image: current }),
                // Dynamically linked, or an ELF this parser does not
                // understand: the kernel decides.
                Some(true) | None => None,
            });
        }
        return Ok(None);
    }
    Ok(None)
}

const ELF_MAGIC: &[u8] = b"\x7fELF";
const PT_INTERP: u32 = 3;

/// Fill `buf` from `file` until it is full or the file ends.
fn read_up_to(file: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// The interpreter a `#!` line names (its first word), if `head` starts with
/// one. A relative interpreter is not followed: the kernel resolves it
/// against the caller's directory, which this check does not know.
fn shebang_interpreter(head: &[u8]) -> Option<PathBuf> {
    let rest = head.strip_prefix(b"#!")?;
    let line = rest.split(|&b| b == b'\n').next()?;
    let word = line.split(|&b| b == b' ' || b == b'\t').find(|word| !word.is_empty())?;
    if word.first() != Some(&b'/') {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(word)))
    }
    #[cfg(not(unix))]
    {
        Some(PathBuf::from(String::from_utf8_lossy(word).into_owned()))
    }
}

/// Whether the ELF image in `file` has a `PT_INTERP` program header.
/// `None` when the header cannot be parsed (truncated, unknown class).
///
/// Layout: the ELF header's `e_ident[EI_CLASS]` (offset 4: 1 = 32-bit,
/// 2 = 64-bit) and `e_ident[EI_DATA]` (offset 5: 1 = little, 2 = big
/// endian), then `e_phoff`, `e_phentsize` and `e_phnum`; each program header
/// starts with its `p_type` (u32). <https://refspecs.linuxfoundation.org/elf/gabi4+/ch4.eheader.html>,
/// <https://refspecs.linuxfoundation.org/elf/gabi4+/ch5.pheader.html>.
fn elf_has_interpreter(file: &mut File) -> io::Result<Option<bool>> {
    let mut header = [0u8; 64];
    file.seek(SeekFrom::Start(0))?;
    let len = read_up_to(file, &mut header)?;
    if len < 52 {
        return Ok(None);
    }
    let big = match header[5] {
        1 => false,
        2 => true,
        _ => return Ok(None),
    };
    let u16_at = |bytes: &[u8], at: usize| {
        let pair = [bytes[at], bytes[at + 1]];
        if big {
            u16::from_be_bytes(pair)
        } else {
            u16::from_le_bytes(pair)
        }
    };
    let u32_at = |bytes: &[u8], at: usize| {
        let quad = [bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]];
        if big {
            u32::from_be_bytes(quad)
        } else {
            u32::from_le_bytes(quad)
        }
    };
    let (phoff, phentsize, phnum) = match header[4] {
        1 => (
            u64::from(u32_at(&header, 28)),
            u16_at(&header, 42),
            u16_at(&header, 44),
        ),
        2 => {
            if len < 64 {
                return Ok(None);
            }
            let mut eight = [0u8; 8];
            eight.copy_from_slice(&header[32..40]);
            let phoff = if big {
                u64::from_be_bytes(eight)
            } else {
                u64::from_le_bytes(eight)
            };
            (phoff, u16_at(&header, 54), u16_at(&header, 56))
        }
        _ => return Ok(None),
    };
    if phentsize < 4 || phnum == 0 {
        // No program headers: nothing the kernel could map as an executable
        // with an interpreter.
        return Ok(Some(false));
    }
    let mut entry = vec![0u8; usize::from(phentsize)];
    for index in 0..u64::from(phnum) {
        file.seek(SeekFrom::Start(phoff + index * u64::from(phentsize)))?;
        if read_up_to(file, &mut entry)? < 4 {
            return Ok(None);
        }
        if u32_at(&entry, 0) == PT_INTERP {
            return Ok(Some(true));
        }
    }
    Ok(Some(false))
}

/// Whether `file` carries macOS's `SF_RESTRICTED` flag (SIP-protected).
/// `SF_RESTRICTED` is `0x00080000` in `<sys/stat.h>`.
#[cfg(target_os = "macos")]
fn sip_protected(file: &File) -> io::Result<bool> {
    use std::os::macos::fs::MetadataExt;
    const SF_RESTRICTED: u32 = 0x0008_0000;
    Ok(file.metadata()?.st_flags() & SF_RESTRICTED != 0)
}

#[cfg(not(target_os = "macos"))]
fn sip_protected(_file: &File) -> io::Result<bool> {
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.join(name);
        File::create(&path).unwrap().write_all(bytes).unwrap();
        path
    }

    /// A minimal little-endian ELF64 header with `phnum` program headers of
    /// the given types, laid out right after it.
    fn elf64(types: &[u32]) -> Vec<u8> {
        let mut bytes = vec![0u8; 64];
        bytes[..4].copy_from_slice(ELF_MAGIC);
        bytes[4] = 2; // ELFCLASS64
        bytes[5] = 1; // ELFDATA2LSB
        bytes[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
        bytes[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
        bytes[56..58].copy_from_slice(&(types.len() as u16).to_le_bytes()); // e_phnum
        for kind in types {
            let mut entry = vec![0u8; 56];
            entry[..4].copy_from_slice(&kind.to_le_bytes());
            bytes.extend(entry);
        }
        bytes
    }

    #[test]
    fn an_elf_without_an_interpreter_is_refused_and_one_with_it_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let static_image = write(dir.path(), "static", &elf64(&[1, 1]));
        let dynamic_image = write(dir.path(), "dynamic", &elf64(&[6, PT_INTERP, 1]));
        assert_eq!(
            shim_cannot_load(&static_image).unwrap(),
            Some(Unloadable::StaticallyLinked {
                image: static_image.clone()
            })
        );
        assert_eq!(shim_cannot_load(&dynamic_image).unwrap(), None);
    }

    #[test]
    fn a_script_is_decided_by_its_interpreter() {
        let dir = tempfile::tempdir().unwrap();
        let static_image = write(dir.path(), "static", &elf64(&[1]));
        let script = write(
            dir.path(),
            "script",
            format!("#!{} -e\necho hi\n", static_image.display()).as_bytes(),
        );
        let refused = shim_cannot_load(&script).unwrap().expect("refused");
        assert_eq!(refused.image(), static_image.as_path());
        let plain = write(dir.path(), "plain", b"#!relative/sh\n");
        assert_eq!(shim_cannot_load(&plain).unwrap(), None);
    }

    #[test]
    fn a_non_image_is_left_to_the_kernel() {
        let dir = tempfile::tempdir().unwrap();
        let text = write(dir.path(), "text", b"hello\n");
        assert_eq!(shim_cannot_load(&text).unwrap(), None);
        assert!(shim_cannot_load(&dir.path().join("missing")).is_err());
    }

    /// The real images of this host: the test binary itself is dynamically
    /// linked on Linux, so it is not refused.
    #[test]
    #[cfg(target_os = "linux")]
    fn this_test_binary_is_loadable() {
        let exe = std::env::current_exe().unwrap();
        assert_eq!(shim_cannot_load(&exe).unwrap(), None, "{}", exe.display());
    }
}
