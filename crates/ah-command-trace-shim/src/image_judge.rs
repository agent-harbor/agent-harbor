// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a veto-armed exec hook needs to know about the image it is about to
//! start (Linux).
//!
//! Spec: `specs/Command-Execution-Tracing.md` § 8 and the wrapper list of
//! `specs/Agent-Safety-Prompts.md`. First the file the exec will really run
//! is named ([`resolve`]): the target of a `/proc/self/fd/N` path (which is
//! how `fexecve` reaches `execve`), the descriptor and path `execveat` is
//! given, or the `PATH` entry a bare name finds. Then two questions, both
//! read from that file (<https://refspecs.linuxfoundation.org/elf/gabi4+/contents.html>):
//!
//! - **Is it the dynamic linker?** A linker run as a program maps its payload
//!   into its own process, so the classifier must know a linker by what it
//!   is, not by its name: the same file (device and inode) as the linker this
//!   process was loaded by, or an image with no `PT_INTERP` whose
//!   `DT_SONAME` names a linker. Such an exec is classified under
//!   [`DYNAMIC_LINKER_MARKER`].
//! - **Can a shell this exec starts load this library?** A statically linked
//!   shell, one built against another C library (musl), or one of another
//!   ELF class or machine starts commands that meet no veto, so the exec is
//!   refused in a veto-armed process ([`unhookable`]). The shell may be the
//!   image itself, the interpreter a `#!` line names (the kernel starts it
//!   with no hook in between, so it is judged here, through up to
//!   [`MAX_INTERPRETER_DEPTH`] levels), or `/bin/sh`, which the `exec*p`
//!   functions run a file through when the kernel will not run it itself.

use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use ah_command_trace_proto::exec_veto::{DYNAMIC_LINKER_MARKER, dynamic_linker_named};
use once_cell::sync::OnceCell;

/// The facts read from one ELF image.
#[derive(Debug, Default, PartialEq, Eq)]
struct ElfFacts {
    /// `EI_CLASS`: 1 = 32-bit, 2 = 64-bit.
    class: u8,
    /// `e_machine`.
    machine: u16,
    /// `PT_INTERP`, when the image has one.
    interpreter: Option<Vec<u8>>,
    /// `DT_SONAME`, when the image has a dynamic section that names one.
    soname: Option<Vec<u8>>,
}

/// What this process itself is: its class and machine, and the identity of
/// the linker it was loaded by. Read once, at load.
struct OwnImage {
    class: u8,
    machine: u16,
    interpreter: Option<(u64, u64)>,
}

static OWN: OnceCell<Option<OwnImage>> = OnceCell::new();

fn own() -> Option<&'static OwnImage> {
    OWN.get_or_init(|| {
        let facts = read_elf(Path::new("/proc/self/exe"))?;
        let interpreter = facts
            .interpreter
            .as_deref()
            .and_then(|path| identity(Path::new(std::ffi::OsStr::from_bytes(path))));
        Some(OwnImage {
            class: facts.class,
            machine: facts.machine,
            interpreter,
        })
    })
    .as_ref()
}

/// Read this process's own image now, from the shim's constructor, so no
/// exec hook ever pays for it.
pub fn latch() {
    let _ = own();
}

/// Device and inode of `path`, following symbolic links.
fn identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    let metadata = std::fs::metadata(path).ok()?;
    metadata.is_file().then(|| (metadata.dev(), metadata.ino()))
}

/// How the C library finds the file an exec call names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lookup {
    /// The path as given: `execve`, `execv`, `posix_spawn`, `pidfd_spawn`
    /// (a name without `/` is relative to the working directory).
    AsGiven,
    /// A name without `/` is searched in the caller's `PATH`: `execvp`,
    /// `execvpe`, `posix_spawnp`, `pidfd_spawnp`. `shell_fallback`: a found
    /// file the kernel will not run (`ENOEXEC`) is run through `/bin/sh`
    /// instead, which the `exec*p` functions do and the spawns do not
    /// (exec(3), <https://man7.org/linux/man-pages/man3/exec.3.html>).
    Search {
        /// Whether the `/bin/sh` retry applies.
        shell_fallback: bool,
    },
    /// `execveat(dirfd, path, …, flags)` (<https://man7.org/linux/man-pages/man2/execveat.2.html>).
    At {
        /// The directory descriptor.
        dirfd: libc::c_int,
        /// The call's flags (`AT_EMPTY_PATH`).
        flags: libc::c_int,
    },
}

/// The file an exec will run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    /// A path that opens the file now (it may be a `/proc/self/fd/N` link).
    pub open: PathBuf,
    /// The name the file is known by: the link's target for a descriptor
    /// path, the path otherwise.
    pub name: Vec<u8>,
}

/// The `/bin/sh` the `exec*p` functions retry with.
const FALLBACK_SHELL: &str = "/bin/sh";

/// glibc's default search path when `PATH` is unset (`confstr(_CS_PATH)`).
const DEFAULT_SEARCH_PATH: &[u8] = b"/bin:/usr/bin";

/// The file `program` names under `lookup`, from `directory` when a spawn's
/// file actions change into one. `None` when it cannot be found (the exec
/// will fail) or named.
pub fn resolve(program: &[u8], lookup: Lookup, directory: Option<&Path>) -> Option<Image> {
    let path = |bytes: &[u8]| Path::new(std::ffi::OsStr::from_bytes(bytes)).to_path_buf();
    let located = match lookup {
        Lookup::At { dirfd, flags } => {
            if program.is_empty() && flags & libc::AT_EMPTY_PATH != 0 {
                descriptor_path(dirfd)
            } else if program.starts_with(b"/") || dirfd == libc::AT_FDCWD {
                relative_to(directory, &path(program))
            } else {
                // The descriptor's directory, by its /proc link: the file is
                // opened through the link, so a renamed directory still works.
                descriptor_path(dirfd).join(path(program))
            }
        }
        Lookup::Search { .. } if !program.contains(&b'/') && !program.is_empty() => {
            search_path(program)?
        }
        Lookup::AsGiven | Lookup::Search { .. } => relative_to(directory, &path(program)),
    };
    Some(name_of(located))
}

/// `path`, from `directory` when it is relative and one is given.
fn relative_to(directory: Option<&Path>, path: &Path) -> PathBuf {
    match directory {
        Some(dir) if path.is_relative() => dir.join(path),
        _ => path.to_path_buf(),
    }
}

/// `/proc/self/fd/N`.
fn descriptor_path(fd: libc::c_int) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{fd}"))
}

/// The `Image` for `open`: a descriptor link (`/proc/self/fd/N`,
/// `/proc/<pid>/fd/N`, `/dev/fd/N`) is named by its target.
fn name_of(open: PathBuf) -> Image {
    let bytes = open.as_os_str().as_bytes();
    let is_descriptor_link = bytes.starts_with(b"/dev/fd/")
        || (bytes.starts_with(b"/proc/") && bytes.windows(4).any(|window| window == b"/fd/"));
    let name = is_descriptor_link
        .then(|| std::fs::read_link(&open).ok())
        .flatten()
        .map(|target| target.into_os_string().into_vec_bytes())
        .unwrap_or_else(|| bytes.to_vec());
    Image { open, name }
}

/// `OsString` → bytes.
trait IntoVecBytes {
    fn into_vec_bytes(self) -> Vec<u8>;
}

impl IntoVecBytes for std::ffi::OsString {
    fn into_vec_bytes(self) -> Vec<u8> {
        use std::os::unix::ffi::OsStringExt as _;
        self.into_vec()
    }
}

/// The first `PATH` entry holding an executable regular file `name`, as the
/// C library searches it: the caller's `PATH` (not the child's), an empty
/// entry meaning the working directory.
fn search_path(name: &[u8]) -> Option<PathBuf> {
    let search = c_getenv_bytes(c"PATH").unwrap_or_else(|| DEFAULT_SEARCH_PATH.to_vec());
    search.split(|byte| *byte == b':').find_map(|dir| {
        let dir = if dir.is_empty() { b".".as_slice() } else { dir };
        let candidate =
            Path::new(std::ffi::OsStr::from_bytes(dir)).join(std::ffi::OsStr::from_bytes(name));
        let executable = std::ffi::CString::new(candidate.as_os_str().as_bytes())
            .ok()
            // SAFETY: a NUL-terminated path.
            .is_some_and(|c| unsafe { libc::access(c.as_ptr(), libc::X_OK) } == 0);
        (executable && candidate.is_file()).then_some(candidate)
    })
}

/// A variable read with the C library's `getenv`, copied.
fn c_getenv_bytes(name: &std::ffi::CStr) -> Option<Vec<u8>> {
    // SAFETY: a NUL-terminated name; the value is copied at once.
    let value = unsafe { libc::getenv(name.as_ptr()) };
    (!value.is_null()).then(|| unsafe { std::ffi::CStr::from_ptr(value) }.to_bytes().to_vec())
}

/// The name the classifier should know an exec by: the linker marker when the
/// file it runs is a dynamic linker under another name, `name` otherwise.
/// `open` is the file, when it could be found.
pub fn classification_name(name: &[u8], open: Option<&Path>) -> Vec<u8> {
    if dynamic_linker_named(basename(name)) {
        return name.to_vec();
    }
    let Some(path) = open else {
        return name.to_vec();
    };
    let same_as_own = own()
        .and_then(|own| own.interpreter)
        .is_some_and(|own| identity(path) == Some(own));
    let soname_says_linker = || {
        read_elf(path).is_some_and(|facts| {
            facts.interpreter.is_none()
                && facts
                    .soname
                    .as_deref()
                    .is_some_and(|soname| dynamic_linker_named(basename(soname)))
        })
    };
    if same_as_own || soname_says_linker() {
        DYNAMIC_LINKER_MARKER.to_vec()
    } else {
        name.to_vec()
    }
}

/// The shells whose images are judged before a veto-armed exec, by the base
/// of their name: `bash`, `bash-static`, `zsh-5.9`, `-bash` (a login shell's
/// `argv[0]`) all count.
const SHELL_NAMES: &[&[u8]] = &[
    b"sh", b"bash", b"rbash", b"zsh", b"dash", b"ksh", b"mksh", b"lksh", b"pdksh", b"oksh",
    b"loksh", b"ash", b"yash", b"posh", b"sash", b"csh", b"tcsh", b"fish", b"busybox", b"toybox",
];

/// Does `name` (a basename or an `argv[0]`) name a shell?
pub fn is_shell_name(name: &[u8]) -> bool {
    let name = basename(name);
    let name = name.strip_prefix(b"-").unwrap_or(name);
    SHELL_NAMES.iter().any(|shell| {
        name.strip_prefix(*shell)
            .is_some_and(|rest| rest.is_empty() || matches!(rest[0], b'-' | b'.' | b'0'..=b'9'))
    })
}

/// How many `#!` interpreters deep the judgment follows; the kernel itself
/// gives up after a few (`ELOOP`).
pub const MAX_INTERPRETER_DEPTH: usize = 5;

/// When the exec of `image` would start a shell this library cannot load
/// into, why — for the refusal line. `argv0` is the exec's `argv[0]` (a
/// multi-call binary picks its applet by it). `None` when no shell is
/// started, or every shell started can load the library.
pub fn unhookable(image: &Image, argv0: Option<&[u8]>, lookup: Lookup) -> Option<&'static str> {
    judge(image, argv0, lookup, 0)
}

fn judge(
    image: &Image,
    argv0: Option<&[u8]>,
    lookup: Lookup,
    depth: usize,
) -> Option<&'static str> {
    if depth > MAX_INTERPRETER_DEPTH {
        return None;
    }
    match head(&image.open)? {
        Head::Script(interpreter) => {
            let open = Path::new(std::ffi::OsStr::from_bytes(&interpreter)).to_path_buf();
            judge(&name_of(open), None, Lookup::AsGiven, depth + 1)
        }
        Head::Elf => {
            let shell = is_shell_name(&image.name) || argv0.is_some_and(is_shell_name);
            if shell {
                elf_verdict(&image.open)
            } else {
                None
            }
        }
        Head::Other => match lookup {
            Lookup::Search {
                shell_fallback: true,
            } => judge(
                &name_of(PathBuf::from(FALLBACK_SHELL)),
                None,
                Lookup::AsGiven,
                depth + 1,
            ),
            _ => None,
        },
    }
}

/// What the first bytes of a file say it is.
enum Head {
    Elf,
    /// A `#!` line, with the interpreter it names.
    Script(Vec<u8>),
    Other,
}

/// Read the start of `path`; `None` when it cannot be read.
fn head(path: &Path) -> Option<Head> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut start = [0u8; 256];
    let mut read = 0;
    while read < start.len() {
        match file.read(&mut start[read..]) {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(_) => return None,
        }
    }
    let start = &start[..read];
    if start.starts_with(b"\x7fELF") {
        return Some(Head::Elf);
    }
    let Some(line) = start.strip_prefix(b"#!") else {
        return Some(Head::Other);
    };
    // binfmt_script: blanks, then the interpreter up to a blank or newline.
    let line = line.split(|byte| *byte == b'\n').next().unwrap_or(line);
    let interpreter = line
        .split(|byte| *byte == b' ' || *byte == b'\t')
        .find(|word| !word.is_empty())?;
    Some(Head::Script(interpreter.to_vec()))
}

/// Why an ELF shell image cannot load this library, if it cannot.
fn elf_verdict(path: &Path) -> Option<&'static str> {
    let own = own()?;
    let facts = read_elf(path)?;
    if facts.class != own.class || facts.machine != own.machine {
        return Some(
            "the shell is built for another architecture, so the exec-time veto cannot be \
             loaded into it and its commands would meet no veto",
        );
    }
    match facts.interpreter.as_deref() {
        None => Some(
            "the shell is statically linked, so the exec-time veto cannot be loaded into it and \
             its commands would meet no veto",
        ),
        Some(interpreter) if basename(interpreter).starts_with(b"ld-musl-") => Some(
            "the shell is built against another C library (musl), so the exec-time veto cannot \
             be loaded into it and its commands would meet no veto",
        ),
        Some(_) => None,
    }
}

fn basename(path: &[u8]) -> &[u8] {
    path.rsplit(|byte| *byte == b'/').next().unwrap_or(path)
}

/// The largest program-header table and dynamic segment this reads. Real
/// images are far smaller. A larger table is read as no program headers at
/// all, so a shell that has one is judged statically linked and refused:
/// what cannot be read fails closed.
const MAX_READ: usize = 1 << 20;

/// Read the facts of an ELF image, or `None` when `path` is not a regular,
/// readable ELF file this understands.
fn read_elf(path: &Path) -> Option<ElfFacts> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut ident = [0u8; 64];
    file.read_exact(&mut ident).ok()?;
    if &ident[..4] != b"\x7fELF" || ident[5] != 1 {
        // Not ELF, or not little-endian (this reads the native order of the
        // hosts the veto runs on).
        return None;
    }
    let class = ident[4];
    let u16_at = |bytes: &[u8], at: usize| -> Option<u64> {
        Some(u64::from(u16::from_le_bytes(
            bytes.get(at..at + 2)?.try_into().ok()?,
        )))
    };
    let u32_at = |bytes: &[u8], at: usize| {
        Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as u64)
    };
    let u64_at =
        |bytes: &[u8], at: usize| Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?));
    let word = |bytes: &[u8], at: usize| {
        if class == 2 {
            u64_at(bytes, at)
        } else {
            u32_at(bytes, at)
        }
    };
    let half = |bytes: &[u8], at: usize| -> Option<u64> { u16_at(bytes, at) };

    let machine = half(&ident, 18)? as u16;
    let (phoff, phentsize, phnum) = if class == 2 {
        (
            u64_at(&ident, 0x20)?,
            half(&ident, 0x36)?,
            half(&ident, 0x38)?,
        )
    } else {
        (
            u32_at(&ident, 0x1c)?,
            half(&ident, 0x2a)?,
            half(&ident, 0x2c)?,
        )
    };
    let table_len = (phentsize * phnum) as usize;
    if table_len == 0 || table_len > MAX_READ {
        return Some(ElfFacts {
            class,
            machine,
            ..ElfFacts::default()
        });
    }
    let mut table = vec![0u8; table_len];
    file.seek(SeekFrom::Start(phoff)).ok()?;
    file.read_exact(&mut table).ok()?;

    const PT_LOAD: u64 = 1;
    const PT_DYNAMIC: u64 = 2;
    const PT_INTERP: u64 = 3;
    let mut interpreter = None;
    let mut dynamic = None;
    let mut loads = Vec::new();
    for entry in table.chunks_exact(phentsize as usize) {
        let kind = u32_at(entry, 0)?;
        let (offset, vaddr, filesz) = if class == 2 {
            (u64_at(entry, 8)?, u64_at(entry, 16)?, u64_at(entry, 32)?)
        } else {
            (u32_at(entry, 4)?, u32_at(entry, 8)?, u32_at(entry, 16)?)
        };
        match kind {
            PT_INTERP if filesz > 0 && (filesz as usize) < 4096 => {
                let mut raw = vec![0u8; filesz as usize];
                file.seek(SeekFrom::Start(offset)).ok()?;
                file.read_exact(&mut raw).ok()?;
                if let Some(end) = raw.iter().position(|byte| *byte == 0) {
                    raw.truncate(end);
                }
                interpreter = Some(raw);
            }
            PT_DYNAMIC => dynamic = Some((offset, filesz)),
            PT_LOAD => loads.push((offset, vaddr, filesz)),
            _ => {}
        }
    }

    // DT_SONAME: an offset into the string table DT_STRTAB names by address.
    let soname = dynamic.and_then(|(offset, size)| {
        if size == 0 || size as usize > MAX_READ {
            return None;
        }
        let mut section = vec![0u8; size as usize];
        file.seek(SeekFrom::Start(offset)).ok()?;
        file.read_exact(&mut section).ok()?;
        const DT_NULL: u64 = 0;
        const DT_STRTAB: u64 = 5;
        const DT_SONAME: u64 = 14;
        let entry_len = if class == 2 { 16 } else { 8 };
        let (mut strtab, mut soname_at) = (None, None);
        for entry in section.chunks_exact(entry_len) {
            let tag = word(entry, 0)?;
            let value = word(entry, entry_len / 2)?;
            match tag {
                DT_NULL => break,
                DT_STRTAB => strtab = Some(value),
                DT_SONAME => soname_at = Some(value),
                _ => {}
            }
        }
        let address = strtab? + soname_at?;
        // The string table's address is a virtual address: map it to the
        // file through the loadable segment that contains it.
        let file_offset = loads.iter().find_map(|&(offset, vaddr, filesz)| {
            (address >= vaddr && address < vaddr + filesz).then(|| offset + (address - vaddr))
        })?;
        let mut name = vec![0u8; 256];
        file.seek(SeekFrom::Start(file_offset)).ok()?;
        let read = file.read(&mut name).ok()?;
        name.truncate(read);
        let end = name.iter().position(|byte| *byte == 0)?;
        name.truncate(end);
        Some(name)
    });

    Some(ElfFacts {
        class,
        machine,
        interpreter,
        soname,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(path: &Path) -> Image {
        resolve(path.as_os_str().as_bytes(), Lookup::AsGiven, None).expect("a path resolves")
    }

    fn executable(path: &Path, contents: &[u8]) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::write(path, contents).expect("write the image");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    /// The linker this test binary was loaded by is recognised under a name
    /// that says nothing — through a symbolic link, by file identity — and by
    /// its own `DT_SONAME` when copied, while an ordinary program is not.
    #[test]
    fn a_dynamic_linker_is_known_by_what_it_is() {
        let own = read_elf(Path::new("/proc/self/exe")).expect("this test's own image");
        let linker = own.interpreter.expect("a dynamically linked test binary");
        let linker = Path::new(std::ffi::OsStr::from_bytes(&linker)).to_path_buf();
        let dir = tempfile::tempdir().expect("a temp dir");

        let link = dir.path().join("innocent-name");
        std::os::unix::fs::symlink(&linker, &link).expect("a symlink to the linker");
        let bytes = link.as_os_str().as_bytes();
        assert_eq!(
            classification_name(bytes, Some(&link)),
            DYNAMIC_LINKER_MARKER
        );

        let copy = dir.path().join("another-name");
        std::fs::copy(&linker, &copy).expect("a copy of the linker");
        let bytes = copy.as_os_str().as_bytes();
        assert_eq!(
            classification_name(bytes, Some(&copy)),
            DYNAMIC_LINKER_MARKER
        );

        // Through a descriptor, as `fexecve` reaches `execve`: the open file.
        let file = std::fs::File::open(&copy).expect("open the copy");
        use std::os::fd::AsRawFd as _;
        let through_fd = resolve(
            format!("/proc/self/fd/{}", file.as_raw_fd()).as_bytes(),
            Lookup::AsGiven,
            None,
        )
        .expect("a descriptor path resolves");
        assert_eq!(through_fd.name, copy.as_os_str().as_bytes());
        assert_eq!(
            classification_name(&through_fd.name, Some(&through_fd.open)),
            DYNAMIC_LINKER_MARKER
        );

        // The control: an ordinary dynamic program keeps its name.
        let exe = std::fs::read_link("/proc/self/exe").expect("this test's path");
        let bytes = exe.as_os_str().as_bytes();
        assert_eq!(classification_name(bytes, Some(&exe)), bytes);
    }

    /// A shell image this library cannot load into is named, directly, under
    /// a suffixed name, through a `#!` line, or as the `/bin/sh` fallback's
    /// target; one it can load into is not, and a non-shell is not judged.
    #[test]
    fn an_unhookable_shell_is_named_and_a_loadable_one_is_not() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let statically =
            |reason: Option<&str>| reason.is_some_and(|r| r.contains("statically linked"));

        let static_sh = dir.path().join("sh");
        executable(&static_sh, &minimal_static_elf());
        assert!(statically(unhookable(
            &image(&static_sh),
            None,
            Lookup::AsGiven
        )));

        let suffixed = dir.path().join("bash-static");
        executable(&suffixed, &minimal_static_elf());
        assert!(statically(unhookable(
            &image(&suffixed),
            None,
            Lookup::AsGiven
        )));

        // A neutral name started as `sh` (a multi-call binary's applet).
        let neutral = dir.path().join("tool");
        executable(&neutral, &minimal_static_elf());
        assert_eq!(unhookable(&image(&neutral), None, Lookup::AsGiven), None);
        assert!(statically(unhookable(
            &image(&neutral),
            Some(b"sh"),
            Lookup::AsGiven
        )));

        // A script whose interpreter is the static shell, two levels deep.
        let script = dir.path().join("job");
        executable(
            &script,
            format!("#!{}\necho hi\n", static_sh.display()).as_bytes(),
        );
        let outer = dir.path().join("outer");
        executable(&outer, format!("#! {} -e\n", script.display()).as_bytes());
        assert!(statically(unhookable(
            &image(&outer),
            None,
            Lookup::AsGiven
        )));

        // The control: this test's own (dynamic) image under a shell's name.
        let dynamic_sh = dir.path().join("bash");
        std::fs::copy(std::fs::read_link("/proc/self/exe").unwrap(), &dynamic_sh).unwrap();
        assert_eq!(unhookable(&image(&dynamic_sh), None, Lookup::AsGiven), None);
    }

    /// The `exec*p` retry through `/bin/sh` is judged for a file the kernel
    /// would not run; a spawn, which does not retry, is not.
    #[test]
    fn the_shell_fallback_is_judged_only_where_it_applies() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let plain = dir.path().join("commands");
        executable(&plain, b"echo no interpreter line\n");
        let img = image(&plain);
        let host_sh_loads = unhookable(
            &name_of(PathBuf::from(FALLBACK_SHELL)),
            None,
            Lookup::AsGiven,
        );
        assert_eq!(
            unhookable(
                &img,
                None,
                Lookup::Search {
                    shell_fallback: true
                }
            ),
            host_sh_loads
        );
        assert_eq!(
            unhookable(
                &img,
                None,
                Lookup::Search {
                    shell_fallback: false
                }
            ),
            None
        );
        assert_eq!(unhookable(&img, None, Lookup::AsGiven), None);
    }

    /// Shell names by their base, with the suffixes distributions use, and
    /// the names that merely start like one.
    #[test]
    fn shell_names_are_recognised_by_their_base() {
        for name in [
            &b"sh"[..],
            b"/bin/bash",
            b"-bash",
            b"bash-static",
            b"zsh-5.9",
            b"busybox.static",
            b"mksh",
        ] {
            assert!(is_shell_name(name), "{}", String::from_utf8_lossy(name));
        }
        for name in [
            &b"sha256sum"[..],
            b"shred",
            b"ashtray",
            b"bashful",
            b"fisher",
            b"rm",
        ] {
            assert!(!is_shell_name(name), "{}", String::from_utf8_lossy(name));
        }
    }

    /// `execveat` with `AT_EMPTY_PATH` runs the descriptor itself, and a
    /// relative path under a directory descriptor names a file there.
    #[test]
    fn execveat_names_the_file_its_descriptor_gives() {
        use std::os::fd::AsRawFd as _;
        let dir = tempfile::tempdir().expect("a temp dir");
        let target = dir.path().join("target");
        executable(&target, b"#!/bin/sh\n");
        let file = std::fs::File::open(&target).unwrap();
        let empty = resolve(
            b"",
            Lookup::At {
                dirfd: file.as_raw_fd(),
                flags: libc::AT_EMPTY_PATH,
            },
            None,
        )
        .expect("an empty path resolves");
        assert_eq!(empty.name, target.as_os_str().as_bytes());

        let directory = std::fs::File::open(dir.path()).unwrap();
        let relative = resolve(
            b"target",
            Lookup::At {
                dirfd: directory.as_raw_fd(),
                flags: 0,
            },
            None,
        )
        .expect("a relative path resolves");
        assert!(relative.open.is_file());
        assert_eq!(std::fs::read(&relative.open).unwrap(), b"#!/bin/sh\n");
    }

    /// An ELF64 header for this host's class and machine, with one `PT_LOAD`
    /// program header and no `PT_INTERP`.
    pub(crate) fn minimal_static_elf() -> Vec<u8> {
        let own = read_elf(Path::new("/proc/self/exe")).unwrap();
        let mut image = vec![0u8; 64 + 56];
        image[..4].copy_from_slice(b"\x7fELF");
        image[4] = 2; // ELFCLASS64
        image[5] = 1; // little-endian
        image[6] = 1; // EV_CURRENT
        image[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
        image[18..20].copy_from_slice(&own.machine.to_le_bytes());
        image[0x20..0x28].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
        image[0x34..0x36].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
        image[0x36..0x38].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
        image[0x38..0x3a].copy_from_slice(&1u16.to_le_bytes()); // e_phnum
        image[64..68].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
        image
    }
}
