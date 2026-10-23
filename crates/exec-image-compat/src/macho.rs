// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What an executable file says about the libraries it can load: its Mach-O
//! slices, a Node.js single-executable-application segment, its `#!`
//! interpreter.

use std::ffi::{CStr, CString};

use crate::probe::{self, Decision};
use crate::{Incompatibility, Verdict};

/// `FAT_MAGIC` / `FAT_MAGIC_64` (stored big-endian).
const FAT_MAGIC: u32 = 0xcafe_babe;
const FAT_MAGIC_64: u32 = 0xcafe_babf;
/// `MH_MAGIC` / `MH_MAGIC_64` (stored little-endian on every Mac).
const MH_MAGIC: u32 = 0xfeed_face;
const MH_MAGIC_64: u32 = 0xfeed_facf;
/// `CPU_TYPE_ARM64` and `CPU_TYPE_X86_64`.
pub(crate) const CPU_TYPE_ARM64: i32 = 0x0100_000c;
pub(crate) const CPU_TYPE_X86_64: i32 = 0x0100_0007;
/// `CPU_SUBTYPE_ARM64E`, compared with the capability bits
/// (`CPU_SUBTYPE_MASK`, e.g. `CPU_SUBTYPE_PTRAUTH_ABI`) cleared.
pub(crate) const CPU_SUBTYPE_ARM64E: i32 = 2;
const CPU_SUBTYPE_MASK: i32 = 0xff00_0000_u32 as i32;
/// `LC_SEGMENT_64`.
const LC_SEGMENT_64: u32 = 0x19;
/// The segment `postject` stores a Node.js SEA blob in on macOS.
const NODE_SEA_SEGMENT: &[u8] = b"NODE_SEA";
/// The segment an image carries to ask dyld to treat it as restricted
/// (dyld's `configureProcessRestrictions`: a `__RESTRICT` segment with a
/// `__restrict` section). Its presence is enough here — a `__RESTRICT`
/// segment without the section is an image asking for the same thing.
const RESTRICT_SEGMENT: &[u8] = b"__RESTRICT";
/// `SF_RESTRICTED` (`<sys/stat.h>`): the "rootless" flag System Integrity
/// Protection marks a protected file with. It is not in the `libc` crate's
/// Apple bindings, and it is the flag `ls -lO` prints as `restricted`.
const SF_RESTRICTED: u32 = 0x0008_0000;
/// What is read to classify a file: the fat header, a `#!` line.
const HEADER_BYTES: usize = 4096;
/// The most load-command bytes read when looking for the SEA segment.
const MAX_LOAD_COMMAND_BYTES: usize = 1024 * 1024;

/// What the file says, before any observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Classification {
    /// Not an image (or unreadable): not judged.
    NotImage,
    /// Has a loadable slice of this architecture.
    Compatible,
    /// No slice of this architecture.
    Foreign,
    /// Only an `arm64e` slice (this process being `arm64`).
    Arm64eOnly,
    /// A Node.js SEA.
    NodeSea,
}

/// This process's CPU type — the architecture of the injected libraries.
fn own_cpu_type() -> Option<i32> {
    if cfg!(target_arch = "aarch64") {
        Some(CPU_TYPE_ARM64)
    } else if cfg!(target_arch = "x86_64") {
        Some(CPU_TYPE_X86_64)
    } else {
        None
    }
}

fn is_arm64e(cputype: i32, cpusubtype: i32) -> bool {
    cputype == CPU_TYPE_ARM64 && (cpusubtype & !CPU_SUBTYPE_MASK) == CPU_SUBTYPE_ARM64E
}

pub(crate) fn verdict(path: &CStr) -> Verdict {
    // A script is judged by its interpreter, the image the kernel runs and
    // dyld loads the libraries into — its set-ID bits included: a set-ID
    // script's own bits do not make its interpreter restricted (unless
    // `kern.sugid_scripts` honours them, and then dyld ignores the insertion
    // anyway).
    let image = match script_interpreter(path) {
        Interpreter::NotAScript => path.to_owned(),
        Interpreter::Image(interpreter) => interpreter,
        Interpreter::Refused => return Verdict::NotJudged,
    };
    match classify_path(&image) {
        Classification::NotImage => Verdict::NotJudged,
        Classification::Compatible => Verdict::Compatible,
        Classification::Foreign => Verdict::Incompatible(Incompatibility::ForeignArchitecture),
        Classification::NodeSea => Verdict::Incompatible(Incompatibility::NodeSingleExecutable),
        Classification::Arm64eOnly => match probe::pointer_authentication(&image) {
            Decision::Disabled => Verdict::Compatible,
            Decision::Enabled => Verdict::Incompatible(Incompatibility::PointerAuthentication),
            Decision::SetId => Verdict::NotJudged,
            Decision::Unobserved => {
                Verdict::Incompatible(Incompatibility::PointerAuthenticationUnobserved)
            }
        },
    }
}

/// What the kernel runs for the file at `path`.
enum Interpreter {
    /// Not a `#!` script (or not readable): the file itself.
    NotAScript,
    /// A script: its interpreter, as the kernel reads the `#!` line.
    Image(CString),
    /// A script the kernel refuses to run (`ENOEXEC`): nothing runs.
    Refused,
}

fn script_interpreter(path: &CStr) -> Interpreter {
    let Some((file, _)) = File::open_regular(path) else {
        return Interpreter::NotAScript;
    };
    let header = file.read_at(0, IMG_SHSIZE);
    if !header.starts_with(b"#!") {
        return Interpreter::NotAScript;
    }
    match parse_shebang(&header).and_then(|line| CString::new(line.interpreter).ok()) {
        Some(interpreter) => Interpreter::Image(interpreter),
        None => Interpreter::Refused,
    }
}

/// An open regular file, closed on drop.
struct File(libc::c_int);

impl File {
    /// Open `path` for reading without blocking (a FIFO named as an exec
    /// target must not hang the hooked exec) and only if it is a regular
    /// file.
    fn open_regular(path: &CStr) -> Option<(Self, libc::stat)> {
        // SAFETY: `path` is a valid C string; the descriptor is owned by
        // the returned value.
        let fd = unsafe {
            libc::open(
                path.as_ptr(),
                libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return None;
        }
        let file = Self(fd);
        // SAFETY: an all-zero `stat` is a valid value to be overwritten.
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `fd` is open and `stat` is writable.
        if unsafe { libc::fstat(fd, &mut stat) } != 0
            || (stat.st_mode & libc::S_IFMT) != libc::S_IFREG
        {
            return None;
        }
        Some((file, stat))
    }

    /// Whether the caller could execute this file (opened from `path`), as
    /// the kernel checks before running it: an execute bit in its mode, the
    /// caller's effective identity allowed to execute it
    /// (`faccessat(…, X_OK, AT_EACCESS)`), and a file system not mounted
    /// `noexec` (`fstatfs`: `MNT_NOEXEC`). A set-user-ID or set-group-ID
    /// file is not taken for one either: run as a script it may gain
    /// privileges (`kern.sugid_scripts`), which running its interpreter
    /// directly would not.
    fn executable_by_caller(&self, path: &CStr, stat: &libc::stat) -> bool {
        if (stat.st_mode & 0o111) == 0 || (stat.st_mode & (libc::S_ISUID | libc::S_ISGID)) != 0 {
            return false;
        }
        // SAFETY: `path` is a valid C string.
        if unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::X_OK, libc::AT_EACCESS) }
            != 0
        {
            return false;
        }
        // SAFETY: an all-zero `statfs` is a valid value to be overwritten;
        // `self.0` is open.
        let mut fs: libc::statfs = unsafe { std::mem::zeroed() };
        // SAFETY: as above.
        if unsafe { libc::fstatfs(self.0, &mut fs) } != 0 {
            return false;
        }
        (fs.f_flags & MNT_NOEXEC) == 0
    }

    /// Up to `len` bytes at `offset`.
    fn read_at(&self, offset: u64, len: usize) -> Vec<u8> {
        let mut buffer = vec![0u8; len];
        let mut filled = 0usize;
        while filled < len {
            let Ok(at) = libc::off_t::try_from(offset + filled as u64) else {
                break;
            };
            // SAFETY: the buffer is valid for the remaining length.
            let read = unsafe {
                libc::pread(
                    self.0,
                    buffer[filled..].as_mut_ptr().cast(),
                    len - filled,
                    at,
                )
            };
            if read <= 0 {
                break;
            }
            filled += read as usize;
        }
        buffer.truncate(filled);
        buffer
    }
}

impl Drop for File {
    fn drop(&mut self) {
        // SAFETY: the descriptor was opened by `open_regular`.
        unsafe {
            libc::close(self.0);
        }
    }
}

fn be_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        bytes.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn le_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn be_u64(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(
        bytes.get(at..at.checked_add(8)?)?.try_into().ok()?,
    ))
}

/// `MNT_NOEXEC` (`<sys/mount.h>`): nothing on the file system may be
/// executed.
const MNT_NOEXEC: u32 = 0x0000_0004;

/// The longest `#!` line the kernel reads (`IMG_SHSIZE`, XNU
/// `bsd/sys/imgact.h`): a line whose end is not within its first 512 bytes
/// is refused (`ENOEXEC`).
const IMG_SHSIZE: usize = 512;

/// A `#!` line as the kernel reads it (XNU `exec_shell_imgact`): the
/// interpreter and its arguments, split on spaces and tabs, the line ending
/// at the first `\n` **or `#`** within [`IMG_SHSIZE`] bytes. Other bytes —
/// a `\r` included — are part of a word, as the kernel passes them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Shebang<'a> {
    pub(crate) interpreter: &'a [u8],
    pub(crate) arguments: Vec<&'a [u8]>,
}

/// The `#!` line of `header` (the file's first bytes), or `None` when it is
/// not a script the kernel would run: no `#!`, no interpreter before the
/// line ends, or no end of line within [`IMG_SHSIZE`] bytes (a file whose
/// only line has no newline is refused too: the kernel zero-fills what it
/// reads past the end of the file, and finds no end).
pub(crate) fn parse_shebang(header: &[u8]) -> Option<Shebang<'_>> {
    let is_eol = |byte: u8| byte == b'#' || byte == b'\n';
    let is_blank = |byte: u8| byte == b' ' || byte == b'\t';
    let data = header.get(..header.len().min(IMG_SHSIZE))?;
    if !data.starts_with(b"#!") {
        return None;
    }
    let start = 2 + data[2..].iter().position(|byte| !is_blank(*byte))?;
    if is_eol(data[start]) {
        return None;
    }
    let end = start + data[start..].iter().position(|byte| is_eol(*byte))?;
    let mut words = data[start..end].split(|byte| is_blank(*byte)).filter(|word| !word.is_empty());
    let interpreter = words.next()?;
    Some(Shebang {
        interpreter,
        arguments: words.collect(),
    })
}

/// The interpreter `NAME` of a script whose `#!` line — as the kernel reads
/// it ([`parse_shebang`]) — is exactly `/usr/bin/env NAME`: one argument that
/// is neither an `env` option (`-S`, `-i`, …) nor a variable assignment, and
/// a line without a `\r` (the kernel would hand `env` `NAME\r`, which it does
/// not find). And only for a script the caller could execute itself: `NAME`
/// is run in its place only when the kernel would run the script.
pub(crate) fn env_script_name(script: &CStr) -> Option<Vec<u8>> {
    let (file, stat) = File::open_regular(script)?;
    if !file.executable_by_caller(script, &stat) {
        return None;
    }
    let header = file.read_at(0, IMG_SHSIZE);
    let shebang = parse_shebang(&header)?;
    let line_end = header.iter().position(|byte| *byte == b'\n').unwrap_or(header.len());
    if header[..line_end].contains(&b'\r') || shebang.interpreter != b"/usr/bin/env" {
        return None;
    }
    let [name] = shebang.arguments.as_slice() else {
        return None;
    };
    if name.starts_with(b"-") || name.contains(&b'=') {
        return None;
    }
    Some(name.to_vec())
}

/// The status of `path` if it is a regular file (opened without blocking).
pub(crate) fn regular_file_stat(path: &CStr) -> Option<libc::stat> {
    File::open_regular(path).map(|(_, stat)| stat)
}

/// Classify the file at `path` as an image (a script — the kernel does not
/// run an interpreter that is itself a script — is not one: callers resolve
/// a script to its interpreter first, [`verdict`]).
pub(crate) fn classify_path(path: &CStr) -> Classification {
    let Some((file, _)) = File::open_regular(path) else {
        return Classification::NotImage;
    };
    let header = file.read_at(0, HEADER_BYTES);
    if header.starts_with(b"#!") {
        return Classification::NotImage;
    }
    classify_image(&header, |offset, len| file.read_at(offset, len))
}

/// The architecture slices of a universal or thin image, as
/// `(cputype, cpusubtype, offset of the slice's Mach-O header)`.
///
/// `None` when `header` is not a 64-bit Mach-O or universal file at all;
/// `Some(empty)` when it is one but names no usable slice. A 32-bit thin
/// image — which runs on no current Mac — is reported as the slice it is, so
/// callers can tell it apart from "not an image".
fn image_slices(header: &[u8]) -> Option<Vec<(i32, i32, u64)>> {
    match be_u32(header, 0) {
        Some(magic @ (FAT_MAGIC | FAT_MAGIC_64)) => {
            let wide = magic == FAT_MAGIC_64;
            let entry_size = if wide { 32 } else { 20 };
            let count = be_u32(header, 4)?;
            let mut slices = Vec::new();
            for index in 0..count.min(64) as usize {
                let at = 8 + index * entry_size;
                let (Some(cputype), Some(cpusubtype)) =
                    (be_u32(header, at), be_u32(header, at + 4))
                else {
                    break;
                };
                let offset = if wide {
                    be_u64(header, at + 8)
                } else {
                    be_u32(header, at + 8).map(u64::from)
                };
                let Some(offset) = offset else {
                    break;
                };
                slices.push((cputype as i32, cpusubtype as i32, offset));
            }
            Some(slices)
        }
        _ => match le_u32(header, 0) {
            Some(MH_MAGIC_64) => match (le_u32(header, 4), le_u32(header, 8)) {
                (Some(cputype), Some(cpusubtype)) => {
                    Some(vec![(cputype as i32, cpusubtype as i32, 0)])
                }
                _ => None,
            },
            // A 32-bit image runs on no current Mac. It is still an image:
            // `classify_image` calls it foreign rather than not-an-image.
            Some(MH_MAGIC) => Some(Vec::new()),
            _ => None,
        },
    }
}

/// Classify an image from its first bytes; `read_at` reads more of it
/// (the load commands of the slice that would run).
pub(crate) fn classify_image(
    header: &[u8],
    read_at: impl Fn(u64, usize) -> Vec<u8>,
) -> Classification {
    let Some(own) = own_cpu_type() else {
        return Classification::NotImage;
    };
    let Some(slices) = image_slices(header) else {
        return Classification::NotImage;
    };
    if slices.is_empty() {
        // A thin 32-bit image: an image, but not one this process's
        // libraries have a slice for.
        return if le_u32(header, 0) == Some(MH_MAGIC) {
            Classification::Foreign
        } else {
            Classification::NotImage
        };
    }
    if let Some(&(_, _, offset)) = slices
        .iter()
        .find(|(cputype, cpusubtype, _)| *cputype == own && !is_arm64e(*cputype, *cpusubtype))
    {
        return if has_segment(offset, NODE_SEA_SEGMENT, &read_at) {
            Classification::NodeSea
        } else {
            Classification::Compatible
        };
    }
    if own == CPU_TYPE_ARM64 && slices.iter().any(|(t, s, _)| is_arm64e(*t, *s)) {
        return Classification::Arm64eOnly;
    }
    Classification::Foreign
}

/// Whether the 64-bit Mach-O at `offset` has a segment named `segment`.
fn has_segment(offset: u64, segment: &[u8], read_at: &impl Fn(u64, usize) -> Vec<u8>) -> bool {
    let header = read_at(offset, 32);
    if le_u32(&header, 0) != Some(MH_MAGIC_64) {
        return false;
    }
    let (Some(ncmds), Some(sizeofcmds)) = (le_u32(&header, 16), le_u32(&header, 20)) else {
        return false;
    };
    let commands = read_at(
        offset + 32,
        (sizeofcmds as usize).min(MAX_LOAD_COMMAND_BYTES),
    );
    let mut at = 0usize;
    for _ in 0..ncmds {
        let (Some(cmd), Some(cmdsize)) = (le_u32(&commands, at), le_u32(&commands, at + 4)) else {
            return false;
        };
        if cmd == LC_SEGMENT_64 {
            if let Some(name) = commands.get(at + 8..at + 24) {
                let name = name.split(|byte| *byte == 0).next().unwrap_or_default();
                if name == segment {
                    return true;
                }
            }
        }
        if cmdsize < 8 {
            return false;
        }
        at += cmdsize as usize;
    }
    false
}

/// Whether any slice of the image `header` describes carries the legacy
/// `__RESTRICT` segment, which makes dyld treat the process as restricted.
///
/// Every slice is examined rather than only the one that would run: which
/// slice the kernel picks depends on the hardware, and an image that asks to
/// be restricted on *some* Mac is not one to inject into on any.
fn has_restrict_segment(header: &[u8], read_at: &impl Fn(u64, usize) -> Vec<u8>) -> bool {
    image_slices(header)
        .unwrap_or_default()
        .iter()
        .any(|(_, _, offset)| has_segment(*offset, RESTRICT_SEGMENT, read_at))
}

/// Why dyld would drop `DYLD_*` for the file at `path`, or `None` when it
/// would honour them.
///
/// A script is judged by its `#!` interpreter, exactly as [`verdict`] judges
/// it: the interpreter is the main executable dyld decides about, and the
/// script's own bits do not reach that decision.
pub(crate) fn insertion_restriction(path: &CStr) -> Restriction {
    let image = match script_interpreter(path) {
        Interpreter::NotAScript => path.to_owned(),
        Interpreter::Image(interpreter) => interpreter,
        // Nothing runs, so nothing loads anything: not judged.
        Interpreter::Refused => return Restriction::NotJudged,
    };
    let Some((file, stat)) = File::open_regular(&image) else {
        return Restriction::NotJudged;
    };
    if (stat.st_mode & (libc::S_ISUID | libc::S_ISGID)) != 0 {
        return Restriction::Restricted(crate::InsertionIgnored::SetIdImage);
    }
    if (stat.st_flags & SF_RESTRICTED) != 0 {
        return Restriction::Restricted(crate::InsertionIgnored::SystemIntegrityProtected);
    }
    let header = file.read_at(0, HEADER_BYTES);
    if header.starts_with(b"#!") {
        // The interpreter of a script is itself a script: the kernel refuses
        // to run it, so nothing is judged.
        return Restriction::NotJudged;
    }
    if image_slices(&header).is_none() {
        return Restriction::NotJudged;
    }
    if has_restrict_segment(&header, &|offset, len| file.read_at(offset, len)) {
        return Restriction::Restricted(crate::InsertionIgnored::RestrictedSegment);
    }
    Restriction::Honoured
}

/// What [`insertion_restriction`] found.
pub(crate) enum Restriction {
    /// dyld honours an insertion into this image.
    Honoured,
    /// dyld drops `DYLD_*` for it.
    Restricted(crate::InsertionIgnored),
    /// Not an image this crate judges (unreadable, not a regular file, not a
    /// Mach-O, a script the kernel would not run).
    NotJudged,
}
