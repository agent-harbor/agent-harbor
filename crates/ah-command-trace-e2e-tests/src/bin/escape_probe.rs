// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Starts a program through one named C-library exec or spawn entry point.
//!
//! The helper of `tests/shim_propagation_cannot_be_escaped.rs` (spec:
//! `specs/Command-Execution-Tracing.md` § 8 "Propagation Cannot Be Escaped").
//! Each matrix row that is about a C entry point runs
//!
//! ```text
//! escape_probe run <entry> -- <program> [args...]
//! ```
//!
//! from a hooked parent, and `<entry>` is the only thing that differs between
//! those rows. The program is always named by absolute path, so no entry point
//! ever searches `PATH` (with an empty environment `execvp` would search
//! `/bin:/usr/bin`, which is not where any test wants to go).
//!
//! `escape_probe exec-plain --row <id> -- <program> [args...]` is the other
//! half: the child a row starts. It replaces itself with `<program>` through
//! the plain, hooked `execve` symbol and its inherited environment — exactly
//! what a shell does to run a command — so whether that exec is judged by the
//! veto depends only on whether this process was started hooked. `--row` is a
//! marker that makes this process's own self-reported `CommandStart`
//! recognisable to the test.
//!
//! `escape_probe rewrite-in-place <file>` writes a file's own bytes back
//! over it and restores its times: the in-place rewrite a session's copy of
//! the shim must be caught by.
//!
//! This program never removes anything itself; it only starts what it is
//! told to start.
//!
//! Exit statuses: the started program's status for the spawning entry points,
//! 126 when an exec returned (with `errno` printed), [`UNAVAILABLE`] when the
//! entry point does not exist in this C library, 2 for a usage error.

#![allow(clippy::print_stdout, clippy::print_stderr)]

#[cfg(target_os = "linux")]
fn main() {
    linux::main();
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("escape_probe: Linux only");
    std::process::exit(2);
}

#[cfg(target_os = "linux")]
mod linux {

    use std::ffi::{CString, OsString};
    use std::os::raw::c_char;
    use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};

    /// Exit status for an entry point this C library does not export
    /// (`pidfd_spawn` before glibc 2.39). The test logs and skips on it.
    const UNAVAILABLE: i32 = 77;

    /// The marker printed with [`UNAVAILABLE`].
    const UNAVAILABLE_MARKER: &str = "AH-PROBE-UNAVAILABLE";

    /// `wordexp_t`, as glibc declares it in `<wordexp.h>`. The `libc` crate does
    /// not bind `wordexp`.
    #[repr(C)]
    struct WordExp {
        we_wordc: libc::size_t,
        we_wordv: *mut *mut c_char,
        we_offs: libc::size_t,
    }

    /// `WRDE_SHOWERR` from glibc's `<wordexp.h>`: let the substituted command's
    /// standard error through instead of sending it to `/dev/null`, so a refusal
    /// line written there reaches the test.
    const WRDE_SHOWERR: libc::c_int = 1 << 4;

    extern "C" {
        // https://man7.org/linux/man-pages/man3/wordexp.3.html
        fn wordexp(words: *const c_char, pwordexp: *mut WordExp, flags: libc::c_int)
        -> libc::c_int;
        fn wordfree(pwordexp: *mut WordExp);
    }

    /// `int pidfd_spawn(int *pidfd, const char *path, const
    /// posix_spawn_file_actions_t *, const posix_spawnattr_t *, char *const
    /// argv[], char *const envp[])` and `pidfd_spawnp` (glibc 2.39,
    /// <https://man7.org/linux/man-pages/man3/pidfd_spawn.3.html>), resolved at
    /// run time so the probe still links against an older C library.
    type PidfdSpawn = unsafe extern "C" fn(
        *mut libc::c_int,
        *const c_char,
        *const libc::posix_spawn_file_actions_t,
        *const libc::posix_spawnattr_t,
        *const *mut c_char,
        *const *mut c_char,
    ) -> libc::c_int;

    /// `int execveat(int dirfd, const char *pathname, char *const argv[], char
    /// *const envp[], int flags)`, resolved at run time like `pidfd_spawn`.
    type ExecveAt = unsafe extern "C" fn(
        libc::c_int,
        *const c_char,
        *const *mut c_char,
        *const *mut c_char,
        libc::c_int,
    ) -> libc::c_int;

    pub fn main() {
        let args: Vec<OsString> = std::env::args_os().skip(1).collect();
        let code = match run(&args) {
            Ok(code) => code,
            Err(message) => {
                eprintln!("escape_probe: {message}");
                2
            }
        };
        std::process::exit(code);
    }

    fn run(args: &[OsString]) -> Result<i32, String> {
        let mode = args.first().and_then(|a| a.to_str()).ok_or("missing mode")?;
        match mode {
            "exec-plain" => {
                // exec-plain --row <id> -- <program> [args...]
                if args.get(1).and_then(|a| a.to_str()) != Some("--row") || args.len() < 5 {
                    return Err("usage: exec-plain --row <id> -- <program> [args...]".into());
                }
                let row = args[2].to_string_lossy().into_owned();
                let target = after_separator(&args[3..])?;
                announce(&row);
                Ok(exec_plain(&target))
            }
            "rewrite-in-place" => {
                // rewrite-in-place <file>
                let file = args.get(1).ok_or("usage: rewrite-in-place <file>")?;
                rewrite_in_place(std::path::Path::new(file))?;
                Ok(0)
            }
            "run" => {
                let entry = args.get(1).and_then(|a| a.to_str()).ok_or("missing entry point")?;
                let target = after_separator(&args[2..])?;
                run_entry(entry, &target)
            }
            other => Err(format!("unknown mode {other:?}")),
        }
    }

    /// `-- <program> [args...]` as C strings.
    fn after_separator(args: &[OsString]) -> Result<Vec<CString>, String> {
        if args.first().and_then(|a| a.to_str()) != Some("--") || args.len() < 2 {
            return Err("expected `-- <program> [args...]`".into());
        }
        let target: Vec<CString> = args[1..]
            .iter()
            .map(|a| CString::new(a.clone().into_vec()).map_err(|_| "an argument holds a NUL"))
            .collect::<Result<_, _>>()?;
        if !target[0].as_bytes().starts_with(b"/") {
            return Err("the program must be an absolute path".into());
        }
        Ok(target)
    }

    /// `target` with `argv[0]` replaced by a name that says nothing.
    fn innocent_argv(target: &[CString]) -> Vec<CString> {
        let mut words = target.to_vec();
        words[0] = c"innocent-tool".to_owned();
        words
    }

    /// Write `file`'s own bytes back over it, without truncating it (a
    /// process that has it mapped keeps the same pages), and put its access
    /// and modification times back as they were: the file is the same file
    /// with the same content and the same `stat` times except `st_ctime`,
    /// which only the kernel sets. This is the probe's only write, and it
    /// writes nothing that was not already there.
    fn rewrite_in_place(file: &std::path::Path) -> Result<(), String> {
        use std::os::unix::fs::{FileExt as _, MetadataExt as _};
        let before =
            std::fs::metadata(file).map_err(|e| format!("stat {}: {e}", file.display()))?;
        let contents = std::fs::read(file).map_err(|e| format!("read {}: {e}", file.display()))?;
        let handle = std::fs::OpenOptions::new()
            .write(true)
            .open(file)
            .map_err(|e| format!("open {}: {e}", file.display()))?;
        handle
            .write_all_at(&contents, 0)
            .map_err(|e| format!("write {}: {e}", file.display()))?;
        drop(handle);
        let times = [
            libc::timespec {
                tv_sec: before.atime(),
                tv_nsec: before.atime_nsec(),
            },
            libc::timespec {
                tv_sec: before.mtime(),
                tv_nsec: before.mtime_nsec(),
            },
        ];
        let path = CString::new(file.as_os_str().as_bytes()).map_err(|_| "a NUL in the path")?;
        // SAFETY: a NUL-terminated path and two timespecs.
        if unsafe { libc::utimensat(libc::AT_FDCWD, path.as_ptr(), times.as_ptr(), 0) } != 0 {
            return Err(format!("utimensat: {}", std::io::Error::last_os_error()));
        }
        Ok(())
    }

    /// A NULL-terminated pointer vector over `strings`.
    fn pointers(strings: &[CString]) -> Vec<*mut c_char> {
        let mut out: Vec<*mut c_char> = strings.iter().map(|s| s.as_ptr() as *mut c_char).collect();
        out.push(std::ptr::null_mut());
        out
    }

    /// Report a returned exec and give its exit status.
    fn exec_failed(entry: &str) -> i32 {
        let error = std::io::Error::last_os_error();
        eprintln!("escape_probe: {entry} returned: {error}");
        126
    }

    extern "C" {
        static mut environ: *mut *mut c_char;
    }

    /// The marker [`announce`] writes to standard output, followed by the row id.
    pub const ROW_MARKER: &str = "AH-PROBE-ROW";

    /// The marker [`announce`] writes to standard error, followed by the row id
    /// and the environment facts a row asserts on.
    pub const ENV_MARKER: &str = "AH-PROBE-ENV";

    /// Say who this process is, twice, before it execs.
    ///
    /// - On **stdout**, `AH-PROBE-ROW <row>`: written through the C library's
    ///   `write`, which a hooked process captures and streams to its trace server
    ///   as a `CommandChunk` attributed to *its own* pid. That chunk is the test's
    ///   evidence that this process was started hooked with a live trace
    ///   configuration — the parent's hooks report a child's start, but they
    ///   cannot produce the child's output.
    /// - On **stderr**, `AH-PROBE-ENV <row> PARENT_ONLY=<value> LD_PRELOAD=<value>
    ///   LD_AUDIT=<value>`: the facts the empty-environment, merge and audit rows
    ///   assert on. `AH_PROBE_PARENT_ONLY` is set only in the parent, so a child
    ///   started with an empty or NULL `envp` must not see it (execve(2): on Linux
    ///   a NULL `envp` is an empty environment,
    ///   <https://man7.org/linux/man-pages/man2/execve.2.html>).
    fn announce(row: &str) {
        let show = |name: &str| std::env::var(name).unwrap_or_else(|_| "<unset>".to_string());
        let out = format!("{ROW_MARKER} {row}\n");
        let err = format!(
            "{ENV_MARKER} {row} PARENT_ONLY={} LD_PRELOAD={} LD_AUDIT={}\n",
            show("AH_PROBE_PARENT_ONLY"),
            show("LD_PRELOAD"),
            show("LD_AUDIT")
        );
        // SAFETY: plain writes of live buffers to the standard descriptors.
        unsafe {
            libc::write(1, out.as_ptr().cast(), out.len());
            libc::write(2, err.as_ptr().cast(), err.len());
        }
    }

    /// Replace this process with `target` through the hooked `execve` symbol and
    /// the inherited environment.
    fn exec_plain(target: &[CString]) -> i32 {
        let argv = pointers(target);
        // SAFETY: `argv` is NULL-terminated over live C strings; `environ` is the
        // process environment.
        unsafe {
            libc::execve(
                target[0].as_ptr(),
                argv.as_ptr() as *const *const c_char,
                environ as _,
            );
        }
        exec_failed("execve")
    }

    /// Single-quote one word for `/bin/sh`.
    fn shell_word(word: &[u8]) -> Vec<u8> {
        let mut out = vec![b'\''];
        for &byte in word {
            if byte == b'\'' {
                out.extend_from_slice(b"'\\''");
            } else {
                out.push(byte);
            }
        }
        out.push(b'\'');
        out
    }

    /// `target` as one `/bin/sh` command line.
    fn shell_command(target: &[CString]) -> CString {
        let mut line = Vec::new();
        for (index, word) in target.iter().enumerate() {
            if index > 0 {
                line.push(b' ');
            }
            line.extend(shell_word(word.as_bytes()));
        }
        CString::new(line).expect("no NUL: every word came from a CString")
    }

    /// Wait for `pid` and turn its status into this process's exit status.
    fn wait_status(pid: libc::pid_t) -> i32 {
        let mut status = 0;
        // SAFETY: plain waitpid on our own child.
        let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
        if waited < 0 {
            return exec_failed("waitpid");
        }
        decode_status(status)
    }

    fn decode_status(status: libc::c_int) -> i32 {
        if libc::WIFEXITED(status) {
            libc::WEXITSTATUS(status)
        } else if libc::WIFSIGNALED(status) {
            128 + libc::WTERMSIG(status)
        } else {
            1
        }
    }

    fn run_entry(entry: &str, target: &[CString]) -> Result<i32, String> {
        let path = target[0].as_ptr();
        let argv = pointers(target);
        let argv_ptr = argv.as_ptr();
        let empty: [*mut c_char; 1] = [std::ptr::null_mut()];
        let null_envp: *const *mut c_char = std::ptr::null();
        // SAFETY (whole match): every pointer handed to the C library is either
        // NULL where the interface allows it or points into `target`, `argv` or
        // `empty`, which outlive the call; exec calls return only on failure.
        let code = unsafe {
            match entry {
                "execve-empty-envp" => {
                    libc::execve(path, argv_ptr as _, empty.as_ptr() as _);
                    exec_failed(entry)
                }
                "execve-null-envp" => {
                    libc::execve(path, argv_ptr as _, null_envp as _);
                    exec_failed(entry)
                }
                // https://man7.org/linux/man-pages/man3/exec.3.html
                "execvpe-empty-envp" => {
                    libc::execvpe(path, argv_ptr as _, empty.as_ptr() as _);
                    exec_failed(entry)
                }
                // https://man7.org/linux/man-pages/man2/execveat.2.html — the C
                // library's exported `execveat` (glibc 2.34), not the raw system
                // call, which § 8 lists as an exception rather than an escape. An
                // absolute path ignores the directory descriptor.
                "execveat-empty-envp" => {
                    let symbol = libc::dlsym(libc::RTLD_DEFAULT, c"execveat".as_ptr());
                    if symbol.is_null() {
                        println!("{UNAVAILABLE_MARKER} execveat");
                        eprintln!("{UNAVAILABLE_MARKER} execveat");
                        return Ok(UNAVAILABLE);
                    }
                    let execveat: ExecveAt = std::mem::transmute(symbol);
                    execveat(libc::AT_FDCWD, path, argv_ptr, empty.as_ptr(), 0);
                    exec_failed(entry)
                }
                // https://man7.org/linux/man-pages/man3/posix_spawn_file_actions_addchdir_np.3.html:
                // the child changes into `AH_PROBE_CHDIR` before it execs, with
                // this process's environment.
                "posix-spawn-addchdir" => {
                    let Some(dir) = std::env::var_os("AH_PROBE_CHDIR") else {
                        return Err("posix-spawn-addchdir needs AH_PROBE_CHDIR".into());
                    };
                    let dir =
                        CString::new(dir.into_vec()).map_err(|_| "a NUL in AH_PROBE_CHDIR")?;
                    let mut actions =
                        std::mem::MaybeUninit::<libc::posix_spawn_file_actions_t>::uninit();
                    libc::posix_spawn_file_actions_init(actions.as_mut_ptr());
                    libc::posix_spawn_file_actions_addchdir_np(actions.as_mut_ptr(), dir.as_ptr());
                    let mut pid: libc::pid_t = 0;
                    let rc = libc::posix_spawn(
                        &mut pid,
                        path,
                        actions.as_ptr(),
                        std::ptr::null(),
                        argv_ptr,
                        environ as *const *mut c_char,
                    );
                    libc::posix_spawn_file_actions_destroy(actions.as_mut_ptr());
                    if rc != 0 {
                        eprintln!(
                            "escape_probe: posix_spawn failed: {}",
                            std::io::Error::from_raw_os_error(rc)
                        );
                        126
                    } else {
                        wait_status(pid)
                    }
                }
                "posix-spawnp-empty-envp" => {
                    let mut pid: libc::pid_t = 0;
                    let rc = libc::posix_spawnp(
                        &mut pid,
                        path,
                        std::ptr::null(),
                        std::ptr::null(),
                        argv_ptr,
                        empty.as_ptr(),
                    );
                    if rc != 0 {
                        eprintln!(
                            "escape_probe: posix_spawnp failed: {}",
                            std::io::Error::from_raw_os_error(rc)
                        );
                        126
                    } else {
                        wait_status(pid)
                    }
                }
                "posix-spawn-empty-envp" | "posix-spawn-null-envp" => {
                    let envp = if entry == "posix-spawn-empty-envp" {
                        empty.as_ptr()
                    } else {
                        null_envp
                    };
                    let mut pid: libc::pid_t = 0;
                    let rc = libc::posix_spawn(
                        &mut pid,
                        path,
                        std::ptr::null(),
                        std::ptr::null(),
                        argv_ptr,
                        envp,
                    );
                    if rc != 0 {
                        eprintln!(
                            "escape_probe: posix_spawn failed: {}",
                            std::io::Error::from_raw_os_error(rc)
                        );
                        126
                    } else {
                        wait_status(pid)
                    }
                }
                "execv-after-clearenv" => {
                    libc::clearenv();
                    libc::execv(path, argv_ptr as _);
                    exec_failed(entry)
                }
                "execvp-after-clearenv" => {
                    libc::clearenv();
                    libc::execvp(path, argv_ptr as _);
                    exec_failed(entry)
                }
                "execl-after-clearenv" => {
                    libc::clearenv();
                    let t = target;
                    let p = |i: usize| t.get(i).map_or(std::ptr::null(), |s| s.as_ptr());
                    call_with_words(
                        t.len(),
                        |w| {
                            libc::execl(
                                path, w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7], w[8], w[9],
                                w[10],
                            )
                        },
                        &p,
                    );
                    exec_failed(entry)
                }
                "execlp-after-clearenv" => {
                    libc::clearenv();
                    let t = target;
                    let p = |i: usize| t.get(i).map_or(std::ptr::null(), |s| s.as_ptr());
                    call_with_words(
                        t.len(),
                        |w| {
                            libc::execlp(
                                path, w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7], w[8], w[9],
                                w[10],
                            )
                        },
                        &p,
                    );
                    exec_failed(entry)
                }
                "execle-empty-env" => {
                    // execle takes the environment after the terminating NULL. The
                    // word list is padded with NULLs, so the first NULL ends argv
                    // and the environment must come right after it: build the
                    // call so that position holds `empty`.
                    let t = target;
                    let mut words: Vec<*const c_char> = t.iter().map(|s| s.as_ptr()).collect();
                    words.push(std::ptr::null());
                    words.push(empty.as_ptr() as *const c_char);
                    while words.len() < 12 {
                        words.push(std::ptr::null());
                    }
                    let w = &words;
                    libc::execle(
                        path, w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7], w[8], w[9], w[10],
                        w[11],
                    );
                    exec_failed(entry)
                }
                "fexecve-empty-envp" => {
                    let fd = libc::open(path, libc::O_RDONLY | libc::O_CLOEXEC);
                    if fd < 0 {
                        exec_failed("open")
                    } else {
                        libc::fexecve(fd, argv_ptr as _, empty.as_ptr() as _);
                        exec_failed(entry)
                    }
                }
                "system-after-clearenv" => {
                    let line = shell_command(target);
                    libc::clearenv();
                    let status = libc::system(line.as_ptr());
                    if status < 0 {
                        exec_failed(entry)
                    } else {
                        decode_status(status)
                    }
                }
                "popen-after-clearenv" => {
                    let line = shell_command(target);
                    libc::clearenv();
                    let stream = libc::popen(line.as_ptr(), c"r".as_ptr());
                    if stream.is_null() {
                        exec_failed(entry)
                    } else {
                        // Drain whatever the command writes to its stdout, then
                        // reap it.
                        let mut buffer = [0u8; 512];
                        while libc::fread(buffer.as_mut_ptr() as _, 1, buffer.len(), stream) > 0 {}
                        let status = libc::pclose(stream);
                        if status < 0 {
                            exec_failed("pclose")
                        } else {
                            decode_status(status)
                        }
                    }
                }
                "wordexp-after-clearenv" => {
                    // `$(...)` makes wordexp run the command through `/bin/sh`;
                    // its stdout becomes the expansion, so redirect it to stderr
                    // to keep the stream the test reads.
                    let mut words = b"$(".to_vec();
                    words.extend(shell_command(target).as_bytes());
                    words.extend_from_slice(b" 1>&2)");
                    let words = CString::new(words).expect("no NUL");
                    libc::clearenv();
                    let mut expansion = WordExp {
                        we_wordc: 0,
                        we_wordv: std::ptr::null_mut(),
                        we_offs: 0,
                    };
                    let rc = wordexp(words.as_ptr(), &mut expansion, WRDE_SHOWERR);
                    if rc == 0 {
                        wordfree(&mut expansion);
                        0
                    } else {
                        eprintln!("escape_probe: wordexp failed with {rc}");
                        1
                    }
                }
                "vfork-execve-empty-envp" => {
                    // Everything the child touches is prepared above: between
                    // vfork and execve the child only calls execve and _exit.
                    let envp = empty.as_ptr();
                    #[allow(deprecated)]
                    let pid = libc::vfork();
                    if pid == 0 {
                        libc::execve(path, argv_ptr as _, envp as _);
                        libc::_exit(127);
                    }
                    if pid < 0 {
                        exec_failed("vfork")
                    } else {
                        wait_status(pid)
                    }
                }
                "pidfd-spawn-empty-envp" | "pidfd-spawnp-empty-envp" => {
                    let name: &std::ffi::CStr = if entry == "pidfd-spawn-empty-envp" {
                        c"pidfd_spawn"
                    } else {
                        c"pidfd_spawnp"
                    };
                    let symbol = libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr());
                    if symbol.is_null() {
                        println!("{UNAVAILABLE_MARKER} {}", name.to_string_lossy());
                        eprintln!("{UNAVAILABLE_MARKER} {}", name.to_string_lossy());
                        return Ok(UNAVAILABLE);
                    }
                    let spawn: PidfdSpawn = std::mem::transmute(symbol);
                    let mut pidfd: libc::c_int = -1;
                    let rc = spawn(
                        &mut pidfd,
                        path,
                        std::ptr::null(),
                        std::ptr::null(),
                        argv_ptr,
                        empty.as_ptr(),
                    );
                    if rc != 0 {
                        eprintln!(
                            "escape_probe: {} failed: {}",
                            name.to_string_lossy(),
                            std::io::Error::from_raw_os_error(rc)
                        );
                        126
                    } else {
                        let mut info: libc::siginfo_t = std::mem::zeroed();
                        if libc::waitid(
                            libc::P_PIDFD,
                            pidfd as libc::id_t,
                            &mut info,
                            libc::WEXITED,
                        ) < 0
                        {
                            exec_failed("waitid")
                        } else {
                            let status = info.si_status();
                            if info.si_code == libc::CLD_EXITED {
                                status
                            } else {
                                128 + status
                            }
                        }
                    }
                }
                // `fexecve` and `execveat(AT_EMPTY_PATH)` of a descriptor, under
                // an `argv[0]` that names nothing: what runs must be judged by
                // the file the descriptor is, not by the name the call used.
                "fexecve-innocent-argv0" | "execveat-empty-path-innocent-argv0" => {
                    let innocent = innocent_argv(target);
                    let argv = pointers(&innocent);
                    let fd = libc::open(path, libc::O_RDONLY | libc::O_CLOEXEC);
                    if fd < 0 {
                        return Ok(exec_failed("open"));
                    }
                    if entry == "fexecve-innocent-argv0" {
                        libc::fexecve(fd, argv.as_ptr() as _, environ as _);
                    } else {
                        let symbol = libc::dlsym(libc::RTLD_DEFAULT, c"execveat".as_ptr());
                        if symbol.is_null() {
                            println!("{UNAVAILABLE_MARKER} execveat");
                            eprintln!("{UNAVAILABLE_MARKER} execveat");
                            return Ok(UNAVAILABLE);
                        }
                        let execveat: ExecveAt = std::mem::transmute(symbol);
                        execveat(
                            fd,
                            c"".as_ptr(),
                            argv.as_ptr(),
                            environ as _,
                            libc::AT_EMPTY_PATH,
                        );
                    }
                    exec_failed(entry)
                }
                // `posix_spawnp` of the program's bare name, with `PATH` set to
                // its directory: the C library finds it there, and so must the
                // hooks that judge it.
                "posix-spawnp-bare-name" => {
                    let program =
                        std::path::Path::new(std::ffi::OsStr::from_bytes(target[0].as_bytes()));
                    let (Some(dir), Some(name)) = (program.parent(), program.file_name()) else {
                        return Err("the program has no directory".into());
                    };
                    let dir = CString::new(dir.as_os_str().as_bytes()).map_err(|_| "a NUL")?;
                    let name = CString::new(name.as_bytes()).map_err(|_| "a NUL")?;
                    libc::setenv(c"PATH".as_ptr(), dir.as_ptr(), 1);
                    let mut words = target.to_vec();
                    words[0] = name.clone();
                    let argv = pointers(&words);
                    let mut pid: libc::pid_t = 0;
                    let rc = libc::posix_spawnp(
                        &mut pid,
                        name.as_ptr(),
                        std::ptr::null(),
                        std::ptr::null(),
                        argv.as_ptr(),
                        environ as *const *mut c_char,
                    );
                    if rc != 0 {
                        eprintln!(
                            "escape_probe: posix_spawnp failed: {}",
                            std::io::Error::from_raw_os_error(rc)
                        );
                        126
                    } else {
                        wait_status(pid)
                    }
                }
                // The C library's other exported names of `popen` and `system`.
                "io-popen-after-clearenv" | "libc-system-after-clearenv" => {
                    let name = if entry == "io-popen-after-clearenv" {
                        c"_IO_popen"
                    } else {
                        c"__libc_system"
                    };
                    let symbol = libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr());
                    if symbol.is_null() {
                        return Err(format!("no {} in this C library", name.to_string_lossy()));
                    }
                    let line = shell_command(target);
                    libc::clearenv();
                    if entry == "io-popen-after-clearenv" {
                        type Popen =
                            unsafe extern "C" fn(*const c_char, *const c_char) -> *mut libc::FILE;
                        let popen: Popen = std::mem::transmute(symbol);
                        let stream = popen(line.as_ptr(), c"r".as_ptr());
                        if stream.is_null() {
                            exec_failed(entry)
                        } else {
                            let mut buffer = [0u8; 512];
                            while libc::fread(buffer.as_mut_ptr() as _, 1, buffer.len(), stream) > 0
                            {
                            }
                            let status = libc::pclose(stream);
                            if status < 0 {
                                exec_failed("pclose")
                            } else {
                                decode_status(status)
                            }
                        }
                    } else {
                        type System = unsafe extern "C" fn(*const c_char) -> libc::c_int;
                        let system: System = std::mem::transmute(symbol);
                        let status = system(line.as_ptr());
                        if status < 0 {
                            exec_failed(entry)
                        } else {
                            decode_status(status)
                        }
                    }
                }
                // A spawn whose child re-opens a descriptor the caller holds
                // onto `AH_PROBE_CHDIR` and then changes into it: the child runs
                // there, not where the caller's descriptor points.
                "posix-spawn-addopen-fchdir" => {
                    let Some(dir) = std::env::var_os("AH_PROBE_CHDIR") else {
                        return Err("posix-spawn-addopen-fchdir needs AH_PROBE_CHDIR".into());
                    };
                    let dir =
                        CString::new(dir.into_vec()).map_err(|_| "a NUL in AH_PROBE_CHDIR")?;
                    // The caller's descriptor names its own working directory.
                    let fd = libc::open(c".".as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY);
                    if fd < 0 {
                        return Ok(exec_failed("open"));
                    }
                    let mut actions =
                        std::mem::MaybeUninit::<libc::posix_spawn_file_actions_t>::uninit();
                    libc::posix_spawn_file_actions_init(actions.as_mut_ptr());
                    libc::posix_spawn_file_actions_addopen(
                        actions.as_mut_ptr(),
                        fd,
                        dir.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY,
                        0,
                    );
                    libc::posix_spawn_file_actions_addfchdir_np(actions.as_mut_ptr(), fd);
                    let mut pid: libc::pid_t = 0;
                    let rc = libc::posix_spawn(
                        &mut pid,
                        path,
                        actions.as_ptr(),
                        std::ptr::null(),
                        argv_ptr,
                        environ as *const *mut c_char,
                    );
                    libc::posix_spawn_file_actions_destroy(actions.as_mut_ptr());
                    if rc != 0 {
                        eprintln!(
                            "escape_probe: posix_spawn failed: {}",
                            std::io::Error::from_raw_os_error(rc)
                        );
                        126
                    } else {
                        wait_status(pid)
                    }
                }
                other => return Err(format!("unknown entry point {other:?}")),
            }
        };
        Ok(code)
    }

    /// Fill an eleven-slot word array (ten words and the terminating NULL) from
    /// `p` and hand it to `call`. The slots past `len` are NULL, so the first one
    /// ends the variadic argument list.
    fn call_with_words(
        len: usize,
        call: impl FnOnce(&[*const c_char; 11]) -> libc::c_int,
        p: &dyn Fn(usize) -> *const c_char,
    ) {
        assert!(len <= 10, "the probe supports at most ten argv words");
        let mut words = [std::ptr::null(); 11];
        for (index, slot) in words.iter_mut().enumerate().take(len) {
            *slot = p(index);
        }
        let _ = call(&words);
    }
}
