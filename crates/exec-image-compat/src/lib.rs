// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whether an executable can run with libraries injected into it.
//!
//! On macOS dyld loads every `DYLD_INSERT_LIBRARIES` entry into a new image,
//! and when one cannot be loaded it **terminates the process** ("terminating
//! because inserted dylib … could not be loaded"). Agent Harbor injects its
//! command-trace shim (and the other `stackable-hooks` libraries) that way, so
//! both the recorder (which injects into the recorded command) and the
//! propagation hooks (which inject into everything the traced processes
//! execute) must not inject into an image that cannot take it. This crate
//! answers that question for one executable, [`injection_verdict`].
//!
//! # What makes an image unable to take an injected library
//!
//! * **Architecture.** The injected libraries are built for the injecting
//!   process's architecture. An image with no slice of it cannot load them
//!   (an `x86_64`-only image on Apple Silicon runs under Rosetta):
//!   [`Incompatibility::ForeignArchitecture`].
//! * **Pointer authentication.** Apple's own tools are `arm64e`. Whether an
//!   `arm64e` process may load an `arm64` library is **not** a property of
//!   the file: the kernel decides at `exec` whether the process runs with
//!   pointer authentication disabled, and passes that decision to dyld as the
//!   `ptrauth_disabled=1` "apple" string; dyld then accepts `arm64` libraries,
//!   and otherwise requires `arm64e` ones ("incompatible architecture (have
//!   'arm64', need 'arm64e')"). The Mach-O headers, CPU subtypes, code
//!   signature flags and entitlements of, say, `/bin/bash` (which runs with
//!   pointer authentication disabled — it loads plugins) and `/usr/bin/env`
//!   (which does not) are identical. So for an `arm64e`-only image the
//!   decision is **observed**: the image is started suspended
//!   (`POSIX_SPAWN_START_SUSPENDED`: not one instruction of it, nor of dyld,
//!   runs), the kernel's apple strings are read back through
//!   `KERN_PROCARGS2`, and the process is killed
//!   ([`Incompatibility::PointerAuthentication`]). The observation costs
//!   about 0.15 ms. It runs inside the process about to `exec` the image,
//!   so it never blocks: the kill is re-sent and the reaping polled and
//!   bounded (macOS occasionally loses the first `SIGKILL` sent to a
//!   suspended process). Its result is cached per file identity in a table
//!   the process shares with every child it forks, so a shell observes an
//!   image once, not in each child it forks to run it
//!   ([`share_observations_with_forked_children`]). An `arm64e` image whose
//!   decision cannot be observed is withheld from
//!   ([`Incompatibility::PointerAuthenticationUnobserved`]).
//! * **Node.js single executable applications.** A Node.js SEA (`postject`'s
//!   `NODE_SEA` segment, e.g. GitHub Copilot CLI) reads its embedded blob
//!   relative to the first loaded image and aborts on a corrupted magic number
//!   (`node_sea.cc`, "Assertion failed: (magic) == (kMagic)") when a library
//!   is inserted ahead of it: [`Incompatibility::NodeSingleExecutable`].
//!
//! dyld ignores `DYLD_*` variables altogether in a **restricted** process —
//! a set-user-ID or set-group-ID image, and, while System Integrity
//! Protection is enabled, every Apple platform binary (the shells included).
//! Injection into such an image is harmless but has no effect: the process
//! runs untraced. That is the only difference SIP makes here.
//!
//! An image that cannot be read, is not a regular file, or is not a Mach-O
//! (and is not a script whose interpreter is one) is **not judged**
//! ([`Verdict::NotJudged`]): injection proceeds as it always did. Off macOS
//! nothing is judged — `LD_PRELOAD` of an unloadable library is reported by
//! the dynamic loader and ignored, not fatal.
//!
//! References: `<mach-o/fat.h>`, `<mach-o/loader.h>`, `<mach/machine.h>`
//! (<https://github.com/apple-oss-distributions/xnu/blob/main/EXTERNAL_HEADERS/mach-o/loader.h>,
//! <https://github.com/apple-oss-distributions/xnu/blob/main/osfmk/mach/machine.h>),
//! dyld's restricted-process rules (`man dyld`, "DYLD_INSERT_LIBRARIES … is
//! ignored for setuid/setgid programs and programs with restricted
//! segments"), Node.js single executable applications
//! (<https://nodejs.org/api/single-executable-applications.html>).

#![deny(clippy::unwrap_used, clippy::expect_used)]

use std::ffi::CStr;
#[cfg(unix)]
use std::ffi::CString;

/// Why an image cannot run with the libraries injected into it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Incompatibility {
    /// No slice of the injecting process's architecture.
    ForeignArchitecture,
    /// An `arm64e`-only image the kernel runs with pointer authentication
    /// enabled: dyld would require `arm64e` libraries.
    PointerAuthentication,
    /// An `arm64e`-only image whose pointer-authentication decision could
    /// not be observed (the suspended start or the read-back failed). It is
    /// treated as incompatible: most `arm64e` images run with pointer
    /// authentication enabled, and the two mistakes are not alike — an image
    /// wrongly withheld from runs untraced (its start and end are still
    /// reported by its parent's spawn and wait hooks), one wrongly injected
    /// into is terminated by dyld, failing the command it was.
    PointerAuthenticationUnobserved,
    /// A Node.js single executable application.
    NodeSingleExecutable,
}

impl Incompatibility {
    /// A sentence for logs and warnings.
    #[must_use]
    pub fn reason(self) -> &'static str {
        match self {
            Self::ForeignArchitecture => {
                "the image has no slice of the injected libraries' architecture"
            }
            Self::PointerAuthentication => {
                "the image is arm64e and the kernel runs it with pointer authentication \
                 enabled, so dyld refuses arm64 libraries and would terminate it"
            }
            Self::PointerAuthenticationUnobserved => {
                "the image is arm64e and the kernel's pointer-authentication decision for it \
                 could not be observed; most such images refuse arm64 libraries, so none are \
                 inserted rather than risk dyld terminating it"
            }
            Self::NodeSingleExecutable => {
                "the image is a Node.js single executable application, which aborts when a \
                 library is inserted ahead of it"
            }
        }
    }
}

/// What injecting libraries into an image would do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The image loads the libraries (or dyld ignores the insertion for it).
    Compatible,
    /// Nothing to decide: not a regular file, unreadable, not an image (the
    /// `exec` itself fails or runs no dyld), or a set-ID image (dyld ignores
    /// the insertion). Injection is harmless and proceeds.
    NotJudged,
    /// Injecting would kill the process.
    Incompatible(Incompatibility),
}

impl Verdict {
    /// Whether injecting is allowed: everything but [`Verdict::Incompatible`].
    #[must_use]
    pub fn allows_injection(self) -> bool {
        !matches!(self, Self::Incompatible(_))
    }
}

/// What [`injection_verdict`] decides for the executable at `path` (a
/// script is judged by its `#!` interpreter, the image the kernel runs).
#[must_use]
pub fn injection_verdict(path: &CStr) -> Verdict {
    #[cfg(target_os = "macos")]
    {
        macho::verdict(path)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        Verdict::NotJudged
    }
}

/// Create the table [`injection_verdict`]'s observations are cached in, so
/// that the children this process forks from now on share it with it (what
/// one of them observes, the others and this process find). Without it the
/// table is created at the first observation — in a forked child, too late
/// to be shared. `stackable-hooks` calls this when it loads into a process.
/// A no-op off macOS.
pub fn share_observations_with_forked_children() {
    #[cfg(target_os = "macos")]
    {
        let _ = shared_cache::table();
    }
}

/// Whether libraries may be injected into the executable at `path`.
#[must_use]
pub fn can_load_injected_libraries(path: &CStr) -> bool {
    injection_verdict(path).allows_injection()
}

/// Resolve a `posix_spawnp`/`execvp` `file` the way they do: a name with a
/// slash is used as given, anything else is looked up in this process's
/// `PATH` (`_PATH_DEFPATH`, `/usr/bin:/bin`, without one) — the first
/// regular file the caller may execute wins ([`resolve_in_search_path`]).
///
/// `PATH` is read with the C library's `getenv`, as `posix_spawnp` and
/// `execvp` themselves read it (so this is as safe in an exec hook as the
/// call it hooks) — not through Rust's environment lock, which a child forked
/// from a multithreaded process could find held forever.
#[cfg(unix)]
#[must_use]
pub fn resolve_executable(file: &CStr) -> Option<CString> {
    if file.to_bytes().contains(&b'/') {
        return Some(file.to_owned());
    }
    // SAFETY: a NUL-terminated name; the value is only read here.
    let path = unsafe { libc::getenv(c"PATH".as_ptr()) };
    let search_path = if path.is_null() {
        DEFAULT_SEARCH_PATH
    } else {
        // SAFETY: getenv returned a valid C string.
        unsafe { CStr::from_ptr(path) }.to_bytes()
    };
    resolve_in_search_path(file.to_bytes(), search_path)
}

/// `execvp`'s default search path when the environment has no `PATH`
/// (`_PATH_DEFPATH`, `<paths.h>`), also `env`'s.
#[cfg(unix)]
const DEFAULT_SEARCH_PATH: &[u8] = b"/usr/bin:/bin";

/// The longest path built while searching (`PATH_MAX` on macOS and Linux
/// is 1024 and 4096; longer candidates are skipped, as `execvp` fails them).
#[cfg(unix)]
const MAX_CANDIDATE: usize = 4096;

/// `name` resolved as `execvp` resolves it against `search_path`: a name
/// with a slash as given; otherwise the first `dir/name` that is a regular
/// file the caller may execute (`faccessat(…, X_OK, AT_EACCESS)`: its
/// effective identity, as the kernel checks), an empty entry being the
/// current directory. Candidates are built on the stack — this runs in exec
/// hooks, often in a child just forked — and only the result allocates.
#[cfg(unix)]
#[must_use]
pub fn resolve_in_search_path(name: &[u8], search_path: &[u8]) -> Option<CString> {
    if name.is_empty() || name.contains(&0) {
        return None;
    }
    if name.contains(&b'/') {
        return CString::new(name).ok();
    }
    let mut buffer = [0u8; MAX_CANDIDATE + 1];
    for dir in search_path.split(|byte| *byte == b':') {
        let dir: &[u8] = if dir.is_empty() { b"." } else { dir };
        let slash = usize::from(!dir.ends_with(b"/"));
        let length = dir.len() + slash + name.len();
        if length > MAX_CANDIDATE || dir.contains(&0) {
            continue;
        }
        buffer[..dir.len()].copy_from_slice(dir);
        if slash == 1 {
            buffer[dir.len()] = b'/';
        }
        buffer[dir.len() + slash..length].copy_from_slice(name);
        buffer[length] = 0;
        let candidate = buffer.as_ptr().cast::<libc::c_char>();
        // SAFETY: `candidate` is NUL-terminated within `buffer`; `stat` is
        // written by the call.
        let regular = unsafe {
            let mut stat: libc::stat = std::mem::zeroed();
            libc::stat(candidate, &mut stat) == 0 && (stat.st_mode & libc::S_IFMT) == libc::S_IFREG
        };
        // SAFETY: as above.
        if regular
            && unsafe { libc::faccessat(libc::AT_FDCWD, candidate, libc::X_OK, libc::AT_EACCESS) }
                == 0
        {
            return CString::new(&buffer[..length]).ok();
        }
    }
    None
}

/// The interpreter of a `#!/usr/bin/env NAME` script, to run the script
/// with directly ([`env_script_interpreter`]). Unix-only, like the function
/// that produces it and the `CString` import it holds.
#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvScriptInterpreter {
    /// `NAME`, resolved through the search path as `env` resolves it.
    pub path: CString,
    /// `NAME` as the script writes it: the `argv[0]` `env` gives the
    /// interpreter.
    pub name: CString,
}

/// The interpreter to run a `#!/usr/bin/env NAME` script with directly, so it
/// keeps the injected libraries.
///
/// npm installs every Node.js command-line tool — the coding agents among
/// them — as a script starting `#!/usr/bin/env node`. On macOS `/usr/bin/env`
/// is an `arm64e` image the kernel runs with pointer authentication enabled
/// (and, under System Integrity Protection, a restricted platform binary
/// that drops `DYLD_*` variables), so the libraries are withheld from it and
/// the interpreter it starts — the whole tool — runs untraced. `env` does
/// nothing for such a script but look `NAME` up in `PATH` and execute
/// `NAME script args…`; doing exactly that directly keeps the libraries.
///
/// For the script at `script` whose `#!` line, read as the kernel reads it,
/// is `#!/usr/bin/env NAME` (one word: no `env` option, assignment or `-S`
/// string; no `\r`; within the kernel's 512-byte limit), returns `NAME`
/// resolved through `search_path` — the `PATH` the script runs with
/// (`env`'s default `/usr/bin:/bin` without one) as `env`'s `execvp`
/// resolves it — provided:
///
/// * the kernel would run the script for the caller at all: it has an
///   execute bit, the caller's effective identity may execute it, and its
///   file system is not mounted `noexec`;
/// * it is not set-user-ID or set-group-ID (with `kern.sugid_scripts` the
///   kernel would run it with changed credentials);
/// * `/usr/bin/env` cannot take injected libraries, and the resolved
///   interpreter is an image that can ([`Verdict::Compatible`]; an
///   interpreter that is itself a script does not qualify).
///
/// Executing [`EnvScriptInterpreter::path`] with the argument vector
/// `[name, script, args…]` is then what `env` would execute. `None`
/// otherwise, and always off macOS — the exec is then left as it is.
#[cfg(unix)]
#[must_use]
pub fn env_script_interpreter(
    script: &CStr,
    search_path: Option<&[u8]>,
) -> Option<EnvScriptInterpreter> {
    #[cfg(target_os = "macos")]
    {
        let name = macho::env_script_name(script)?;
        if injection_verdict(c"/usr/bin/env") == Verdict::Compatible {
            return None;
        }
        let path = resolve_in_search_path(&name, search_path.unwrap_or(DEFAULT_SEARCH_PATH))?;
        if injection_verdict(&path) != Verdict::Compatible {
            return None;
        }
        Some(EnvScriptInterpreter {
            path,
            name: CString::new(name).ok()?,
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (script, search_path);
        None
    }
}

#[cfg(target_os = "macos")]
mod macho;
#[cfg(target_os = "macos")]
mod probe;
#[cfg(target_os = "macos")]
mod shared_cache;

#[cfg(test)]
mod tests {
    /// Off macOS nothing is judged.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn nothing_is_judged_off_macos() {
        use super::*;
        let path = std::ffi::CString::new("/bin/sh").expect("path");
        assert_eq!(injection_verdict(&path), Verdict::NotJudged);
    }

    #[cfg(target_os = "macos")]
    mod macos {
        use super::super::macho::*;
        use super::super::*;
        use std::ffi::CString;

        fn fat(entries: &[(i32, i32)]) -> Vec<u8> {
            let mut bytes = 0xcafe_babe_u32.to_be_bytes().to_vec();
            bytes.extend_from_slice(&(entries.len() as u32).to_be_bytes());
            for (cputype, subtype) in entries {
                bytes.extend_from_slice(&(*cputype as u32).to_be_bytes());
                bytes.extend_from_slice(&(*subtype as u32).to_be_bytes());
                // offset 0x1000, size, align
                bytes.extend_from_slice(&0x1000_u32.to_be_bytes());
                bytes.extend_from_slice(&[0u8; 8]);
            }
            bytes
        }

        fn thin(cputype: i32, subtype: i32) -> Vec<u8> {
            let mut bytes = 0xfeed_facf_u32.to_le_bytes().to_vec();
            bytes.extend_from_slice(&(cputype as u32).to_le_bytes());
            bytes.extend_from_slice(&(subtype as u32).to_le_bytes());
            bytes
        }

        /// A thin image with one `LC_SEGMENT_64` named `segment`.
        fn thin_with_segment(cputype: i32, segment: &[u8]) -> Vec<u8> {
            let mut bytes = 0xfeed_facf_u32.to_le_bytes().to_vec();
            bytes.extend_from_slice(&(cputype as u32).to_le_bytes());
            bytes.extend_from_slice(&0u32.to_le_bytes()); // cpusubtype
            bytes.extend_from_slice(&2u32.to_le_bytes()); // filetype
            bytes.extend_from_slice(&1u32.to_le_bytes()); // ncmds
            bytes.extend_from_slice(&72u32.to_le_bytes()); // sizeofcmds
            bytes.extend_from_slice(&[0u8; 8]); // flags, reserved
            bytes.extend_from_slice(&0x19u32.to_le_bytes());
            bytes.extend_from_slice(&72u32.to_le_bytes());
            let mut name = segment.to_vec();
            name.resize(16, 0);
            bytes.extend_from_slice(&name);
            bytes.resize(32 + 72, 0);
            bytes
        }

        fn classify(bytes: &[u8]) -> Classification {
            let image = bytes.to_vec();
            classify_image(bytes, move |offset, len| {
                let start = (offset as usize).min(image.len());
                image[start..(start + len).min(image.len())].to_vec()
            })
        }

        /// The file-level decision on synthetic headers: an `arm64e`-only
        /// image (with or without the pointer-authentication ABI bits) needs
        /// the observation, an `arm64` one loads, a foreign one (Rosetta)
        /// does not, a Node.js SEA does not, and a non-image is not judged.
        #[cfg(target_arch = "aarch64")]
        #[test]
        fn arm64e_and_foreign_images_cannot_load_arm64_libraries() {
            let ptrauth = CPU_SUBTYPE_ARM64E | 0x8000_0000_u32 as i32;
            assert_eq!(
                classify(&thin(CPU_TYPE_ARM64, ptrauth)),
                Classification::Arm64eOnly
            );
            assert_eq!(
                classify(&thin(CPU_TYPE_ARM64, CPU_SUBTYPE_ARM64E)),
                Classification::Arm64eOnly
            );
            assert_eq!(
                classify(&thin(CPU_TYPE_ARM64, 0)),
                Classification::Compatible
            );
            assert_eq!(classify(&thin(CPU_TYPE_X86_64, 3)), Classification::Foreign);
            assert_eq!(
                classify(&fat(&[(CPU_TYPE_X86_64, 3), (CPU_TYPE_ARM64, ptrauth)])),
                Classification::Arm64eOnly
            );
            assert_eq!(
                classify(&fat(&[(CPU_TYPE_X86_64, 3)])),
                Classification::Foreign
            );
            assert_eq!(
                classify(&thin_with_segment(CPU_TYPE_ARM64, b"NODE_SEA")),
                Classification::NodeSea
            );
            assert_eq!(
                classify(&thin_with_segment(CPU_TYPE_ARM64, b"__TEXT")),
                Classification::Compatible
            );
            assert_eq!(
                classify(b"plain text, not an image"),
                Classification::NotImage
            );
        }

        /// The `#!` line is read as the kernel reads it (XNU
        /// `exec_shell_imgact`): words split on spaces and tabs, the line
        /// ending at the first `\n` or `#`, which must be within the first 512
        /// bytes (a line without one, or a file whose only line has no
        /// newline, is not run); a `\r` is part of a word.
        #[test]
        fn shebang_lines_are_read_as_the_kernel_reads_them() {
            let parse = |bytes: &[u8]| {
                parse_shebang(bytes).map(|line| {
                    let mut words = vec![String::from_utf8_lossy(line.interpreter).into_owned()];
                    words.extend(
                        line.arguments
                            .iter()
                            .map(|word| String::from_utf8_lossy(word).into_owned()),
                    );
                    words
                })
            };
            assert_eq!(
                parse(b"#!/usr/bin/env node\n"),
                Some(vec!["/usr/bin/env".into(), "node".into()])
            );
            assert_eq!(
                parse(b"#!  /bin/echo a\tb  c  \n"),
                Some(vec!["/bin/echo".into(), "a".into(), "b".into(), "c".into()])
            );
            assert_eq!(
                parse(b"#!/bin/echo hi # there\n"),
                Some(vec!["/bin/echo".into(), "hi".into()])
            );
            assert_eq!(
                parse(b"#!/usr/bin/env node\r\n"),
                Some(vec!["/usr/bin/env".into(), "node\r".into()])
            );
            assert_eq!(parse(b"#!/bin/echo hi"), None, "no end of line");
            assert_eq!(parse(b"#!  \n"), None, "no interpreter");
            assert_eq!(parse(b"#!#/bin/sh\n"), None, "a comment, no interpreter");
            assert_eq!(parse(b"/bin/echo\n"), None, "not a script");
            // The 512-byte limit: the end of line at index 511 is read, at
            // index 512 it is not.
            let line = |newline_at: usize| {
                let mut bytes = b"#!/usr/bin/env node".to_vec();
                bytes.resize(newline_at, b' ');
                bytes.push(b'\n');
                bytes
            };
            assert!(parse(&line(511)).is_some());
            assert_eq!(parse(&line(512)), None);
        }

        /// A `#!/usr/bin/env NAME` script is run through `NAME` directly when
        /// `NAME` resolves (through the script's search path, as `env` would
        /// resolve it) to an image that takes the libraries — and only when
        /// the kernel would run the script for the caller as `env` would run
        /// it. Anything else is left as written: `env` options, assignments,
        /// several words, a missing interpreter, an interpreter that refuses
        /// the libraries (`ls`), a non-script, a script without an execute
        /// bit or one the caller may not execute, a set-user-ID or
        /// set-group-ID script, a `\r` in the line (the kernel hands `env`
        /// `NAME\r`), a line the kernel's 512-byte limit refuses.
        #[cfg(target_arch = "aarch64")]
        #[test]
        fn test_env_scripts_run_through_their_interpreter_directly() {
            use std::os::unix::fs::PermissionsExt as _;
            let dir = tempfile::tempdir().expect("tempdir");
            let bin = dir.path().join("bin");
            std::fs::create_dir(&bin).expect("bin dir");
            // An arm64 interpreter: this test binary.
            let interpreter = bin.join("ah-test-interpreter");
            std::fs::copy(std::env::current_exe().expect("current exe"), &interpreter)
                .expect("copy the interpreter");
            let script_with = |name: &str, content: &[u8], mode: u32| {
                use std::os::unix::fs::MetadataExt as _;
                let path = dir.path().join(name);
                std::fs::write(&path, content).expect("write script");
                // The caller's own group, so a set-group-ID bit is kept (the
                // kernel drops it for a group the caller is not in).
                // SAFETY: plain getter.
                std::os::unix::fs::chown(&path, None, Some(unsafe { libc::getegid() }))
                    .expect("chgrp");
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))
                    .expect("chmod");
                let actual = std::fs::metadata(&path).expect("stat").mode() & 0o7777;
                assert_eq!(actual, mode, "{name}: the mode was set as asked");
                CString::new(path.as_os_str().as_encoded_bytes()).expect("path")
            };
            let script = |name: &str, line: &str| {
                script_with(name, format!("{line}\nbody\n").as_bytes(), 0o755)
            };
            // An interpreter whose name ends in `\r`, as `env` would look one up
            // for a CRLF script: a line with a `\r` is still not rewritten.
            std::fs::copy(&interpreter, bin.join("ah-test-interpreter\r"))
                .expect("copy the CR interpreter");
            let search = format!("/nonexistent:{}", bin.display());
            let resolve = |path: &CString| env_script_interpreter(path, Some(search.as_bytes()));

            let found = resolve(&script("plain", "#!/usr/bin/env ah-test-interpreter"));
            assert_eq!(
                found,
                Some(EnvScriptInterpreter {
                    path: CString::new(interpreter.as_os_str().as_encoded_bytes()).expect("path"),
                    name: CString::new("ah-test-interpreter").expect("name"),
                })
            );
            assert!(resolve(&script("spaces", "#!/usr/bin/env  ah-test-interpreter  ")).is_some());
            assert!(
                resolve(&script(
                    "comment",
                    "#!/usr/bin/env ah-test-interpreter # a comment"
                ))
                .is_some()
            );
            for (name, line) in [
                ("split", "#!/usr/bin/env -S ah-test-interpreter --flag"),
                ("assign", "#!/usr/bin/env A=1 ah-test-interpreter"),
                ("two", "#!/usr/bin/env ah-test-interpreter --flag"),
                ("direct", "#!/bin/sh"),
                ("missing", "#!/usr/bin/env ah-no-such-interpreter"),
                ("crlf", "#!/usr/bin/env ah-test-interpreter\r"),
                ("cr-inside", "#!/usr/bin/env ah-test\rinterpreter"),
            ] {
                assert_eq!(resolve(&script(name, line)), None, "{line:?}");
            }
            let mut oversize = b"#!/usr/bin/env ah-test-interpreter".to_vec();
            oversize.resize(512, b' ');
            oversize.extend_from_slice(b"\nbody\n");
            assert_eq!(
                resolve(&script_with("oversize", &oversize, 0o755)),
                None,
                "past IMG_SHSIZE"
            );
            let line = b"#!/usr/bin/env ah-test-interpreter\n";
            assert_eq!(
                resolve(&script_with("noexec", line, 0o644)),
                None,
                "no execute bit"
            );
            assert_eq!(
                resolve(&script_with("others-only", line, 0o601)),
                None,
                "an execute bit the caller's identity does not have"
            );
            assert_eq!(
                resolve(&script_with("setuid", line, 0o4755)),
                None,
                "set-user-ID"
            );
            assert_eq!(
                resolve(&script_with("setgid", line, 0o2755)),
                None,
                "set-group-ID"
            );
            assert!(resolve(&script_with("plain-again", line, 0o755)).is_some());
            // `ls` resolves to an image that refuses the libraries.
            assert_eq!(
                env_script_interpreter(&script("ls", "#!/usr/bin/env ls"), Some(b"/bin")),
                None
            );
            // `NAME` is found as `execvp` finds it: a non-executable file of
            // that name earlier in the search path is passed over.
            let early = dir.path().join("early");
            std::fs::create_dir(&early).expect("early dir");
            std::fs::write(early.join("ah-test-interpreter"), b"not executable").expect("write");
            let both = format!("{}:{}", early.display(), bin.display());
            assert_eq!(
                env_script_interpreter(
                    &script("order", "#!/usr/bin/env ah-test-interpreter"),
                    Some(both.as_bytes())
                )
                .map(|found| found.path),
                Some(CString::new(interpreter.as_os_str().as_encoded_bytes()).expect("path"))
            );
            // Not a script at all.
            assert_eq!(resolve(&CString::new("/bin/zsh").expect("path")), None);
        }

        /// A file is found on a search path as `execvp` finds it: the first
        /// regular file the caller may execute; a name with a slash as given.
        #[test]
        fn names_are_resolved_as_execvp_resolves_them() {
            use std::os::unix::fs::PermissionsExt as _;
            let dir = tempfile::tempdir().expect("tempdir");
            let (first, second) = (dir.path().join("first"), dir.path().join("second"));
            for sub in [&first, &second] {
                std::fs::create_dir(sub).expect("dir");
            }
            std::fs::write(first.join("tool"), b"x").expect("write");
            std::fs::create_dir(first.join("dir-tool")).expect("a directory");
            std::fs::write(second.join("tool"), b"x").expect("write");
            std::fs::write(second.join("dir-tool"), b"x").expect("write");
            std::fs::set_permissions(second.join("tool"), std::fs::Permissions::from_mode(0o755))
                .expect("chmod");
            std::fs::set_permissions(
                second.join("dir-tool"),
                std::fs::Permissions::from_mode(0o755),
            )
            .expect("chmod");
            let search = format!("{}:{}", first.display(), second.display());
            let found = |name: &str| {
                resolve_in_search_path(name.as_bytes(), search.as_bytes())
                    .map(|path| path.to_string_lossy().into_owned())
            };
            let expected = |name: &str| Some(second.join(name).to_string_lossy().into_owned());
            assert_eq!(
                found("tool"),
                expected("tool"),
                "a non-executable file is passed over"
            );
            assert_eq!(
                found("dir-tool"),
                expected("dir-tool"),
                "a directory is passed over"
            );
            assert_eq!(found("nothing"), None);
            assert_eq!(found("./tool").as_deref(), Some("./tool"));
        }

        /// On the real system, whether a library is injected into Apple's
        /// tools follows what the kernel actually decides for them, measured by
        /// starting each one suspended and reading its pointer-auth flag. Which
        /// tools get it disabled is Apple's choice and changes between macOS
        /// versions, so that is recorded rather than asserted; what is asserted
        /// is that every one of them is MEASURED (never `NotJudged` or an
        /// unobserved probe) and that the enabled arm has a real binary behind
        /// it -- see the comment in the body for the gap this leaves on macOS
        /// 26.5.1. A script is judged by its interpreter, and a FIFO named as
        /// the target is not opened for reading (it would block).
        #[cfg(target_arch = "aarch64")]
        #[test]
        fn test_system_tools_follow_the_kernels_pointer_authentication_decision() {
            let verdict = |path: &str| injection_verdict(&CString::new(path).expect("path"));
            // Apple's tools are a RECORD of what one macOS decided, not a
            // property this crate can be right or wrong about: the probe starts
            // each binary suspended and reads the kernel's own pointer-auth flag
            // for that process (`probe::observe`). When this list was written
            // `/bin/sh`, `/bin/bash`, `/bin/zsh` and `/usr/bin/perl` were
            // DISABLED and the other six ENABLED; on macOS 26.5.1 the kernel
            // answers ENABLED for all ten.
            //
            // So what is asserted is what this crate owns: every one of them
            // must come back as one of the two REAL verdicts -- never
            // `NotJudged`, `ForeignArchitecture` or
            // `PointerAuthenticationUnobserved`, each of which would mean the
            // measurement itself failed -- and at least one must be ENABLED, so
            // that arm keeps a real system binary behind it.
            //
            // Honest gap, stated rather than left to be inferred: on macOS
            // 26.5.1 nothing in this list reaches the DISABLED arm, and a
            // `cargo` test binary is plain `arm64` (so `classify_path` answers
            // `Compatible` without probing at all). That arm therefore has no
            // system-binary fixture on this OS version. It is the same shape of
            // gap census row `L02` recorded for the probe's file branch.
            let mut unmeasured = Vec::new();
            let mut pointer_authentication_enabled = 0usize;
            for tool in [
                "/bin/sh",
                "/bin/bash",
                "/bin/zsh",
                "/usr/bin/perl",
                "/usr/bin/env",
                "/bin/ls",
                "/bin/cat",
                "/bin/date",
                "/usr/bin/git",
                "/bin/dash",
            ] {
                match verdict(tool) {
                    Verdict::Compatible => {}
                    Verdict::Incompatible(Incompatibility::PointerAuthentication) => {
                        pointer_authentication_enabled += 1;
                    }
                    other => unmeasured.push(format!("{tool}: {other:?}")),
                }
            }
            assert!(
                unmeasured.is_empty(),
                "every Apple tool must be measured as one of the two real answers:\n{}",
                unmeasured.join("\n")
            );
            assert!(
                pointer_authentication_enabled > 0,
                "no Apple tool ran with pointer authentication enabled, so that arm has no \
                 real system binary behind it"
            );

            // Set-user-ID: dyld ignores the insertion, nothing to decide.
            assert!(verdict("/bin/ps").allows_injection());

            let dir = tempfile::tempdir().expect("tempdir");
            let own = std::env::current_exe().expect("current exe");
            assert_eq!(verdict(&own.to_string_lossy()), Verdict::Compatible);
            let env_script = dir.path().join("env-script");
            std::fs::write(&env_script, "#!/usr/bin/env node\nconsole.log(1)\n").expect("write");
            let bash_script = dir.path().join("bash-script");
            std::fs::write(&bash_script, "#! /bin/bash -e\necho\n").expect("write");
            use std::os::unix::fs::PermissionsExt as _;
            for script in [&env_script, &bash_script] {
                std::fs::set_permissions(script, std::fs::Permissions::from_mode(0o755))
                    .expect("chmod");
            }
            assert_eq!(
                verdict(&env_script.to_string_lossy()),
                Verdict::Incompatible(Incompatibility::PointerAuthentication),
                "its interpreter is env"
            );
            // A script is judged by its interpreter, so it gets whatever answer
            // `/bin/bash` itself gets -- which is the property, and is not a
            // fixed verdict: it was `Compatible` when this was written and is
            // `Incompatible(PointerAuthentication)` on macOS 26.5.1. Asserting
            // the pair also rules out both sides degrading to `NotJudged`
            // together, which would make the equality vacuous.
            let bash_verdict = verdict("/bin/bash");
            assert!(
                matches!(
                    bash_verdict,
                    Verdict::Compatible
                        | Verdict::Incompatible(Incompatibility::PointerAuthentication)
                ),
                "/bin/bash must be measured; got {bash_verdict:?}"
            );
            assert_eq!(
                verdict(&bash_script.to_string_lossy()),
                bash_verdict,
                "a script is judged by its interpreter"
            );
            // A set-user-ID script is judged by its interpreter's own bits:
            // its interpreter `env` is no restricted image, and refuses the
            // libraries.
            let setuid_script = dir.path().join("setuid-script");
            std::fs::write(&setuid_script, "#!/usr/bin/env node\n").expect("write");
            std::fs::set_permissions(&setuid_script, std::fs::Permissions::from_mode(0o4755))
                .expect("chmod");
            assert_eq!(
                verdict(&setuid_script.to_string_lossy()),
                Verdict::Incompatible(Incompatibility::PointerAuthentication),
                "a set-user-ID script's interpreter is not set-ID"
            );
            // A script the kernel refuses (no end of `#!` line) runs nothing.
            let refused = dir.path().join("refused");
            std::fs::write(&refused, "#!/usr/bin/env node").expect("write");
            assert_eq!(verdict(&refused.to_string_lossy()), Verdict::NotJudged);
            assert_eq!(
                verdict(&dir.path().join("missing").to_string_lossy()),
                Verdict::NotJudged
            );

            let fifo = dir.path().join("fifo");
            let fifo_c = CString::new(fifo.as_os_str().as_encoded_bytes()).expect("path");
            // SAFETY: a valid path.
            assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o700) }, 0);
            // Judged on a thread, so that a blocking open fails the test
            // instead of hanging it: past the deadline the FIFO is opened for
            // writing, which releases the stuck reader.
            let (done, judged) = std::sync::mpsc::channel();
            let judge = {
                let fifo_c = fifo_c.clone();
                std::thread::spawn(move || {
                    let _ = done.send(injection_verdict(&fifo_c));
                })
            };
            let fifo_verdict = judged.recv_timeout(std::time::Duration::from_secs(5));
            if fifo_verdict.is_err() {
                let _release = std::fs::OpenOptions::new().write(true).open(&fifo);
            }
            let _ = judge.join();
            assert_eq!(
                fifo_verdict,
                Ok(Verdict::NotJudged),
                "a FIFO named as the target never blocks"
            );

            assert!(resolve_executable(&CString::new("env").expect("name")).is_some());
        }
    }
}
