// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test commands for one regular file held open several times at once, with
//! different access modes, by one process or by two.
//!
//! POSIX gives every open file description its own access mode, fixed when
//! the file is opened (open(2), <https://pubs.opengroup.org/onlinepubs/9799919799/functions/open.html>),
//! and close(2) releases only the descriptor it is given
//! (<https://pubs.opengroup.org/onlinepubs/9799919799/functions/close.html>).
//! So closing one descriptor never changes what another descriptor of the
//! same file may do, whichever process holds it. These commands check that
//! for each transport:
//!
//! - `reader-close-keeps-other-process-writer-ops`: process A holds the file
//!   read-only, process B opens it read-write, A closes; B's writes still land.
//! - `reader-close-keeps-same-process-writer-ops`: one process holds the file
//!   as read-only, read-only and read-write; closing the first read-only
//!   descriptor leaves the read-write one writable, and closing that leaves the
//!   remaining read-only one readable.
//! - `close-during-other-process-dirty-mapping-ops`: process A holds the file
//!   read-write and dirties a shared writable mapping of it
//!   (mmap(2): <https://pubs.opengroup.org/onlinepubs/9799919799/functions/mmap.html>);
//!   process B opens the file read-only and closes it, and that close succeeds
//!   even when A's dirty page is written back during it; A's mapped bytes are
//!   the file's content once A unmaps.
//! - `cross-identity-open-not-shared-ops`: two processes that the transport
//!   serves different views of the session (process B is bound to a branch
//!   made from a snapshot, process A is not) open the same path; each one's
//!   reads and writes go through its own open, so B reads the snapshot's bytes
//!   while A holds the file open with newer ones, and neither one's write shows
//!   through the other's open. See [`test_cross_identity_open_not_shared_ops`].
//!
//! The second process is this same helper binary started again with the
//! `shared-open-peer` command (see [`run_peer`]), so it is a distinct OS
//! process that inherits the transport's environment (the interpose shim's
//! variables, the working directory inside the mount). The two processes take
//! turns through the peer's stdin and stdout, never through sleeps.
//!
//! In the first three commands, on macOS every descriptor that moves file
//! data sets `F_NOCACHE`, so a `pwrite`/`pread` goes to the filesystem instead
//! of being absorbed by the unified buffer cache and written back later under
//! some other descriptor. Elsewhere the writes are followed by `fsync`, which
//! pushes them to the filesystem before the command checks the result. The
//! cross-identity command's peers need neither (see its documentation).

use std::ffi::CString;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

/// Size of the test file and of every transfer: one page, at offset 0, so a
/// cache-bypassing transfer is page-aligned in both the file and the buffer.
const FILE_LEN: usize = 4096;

/// The helper command that runs the second process of a two-process test.
pub const PEER_COMMAND: &str = "shared-open-peer";

/// Peer role: open read-write, wait for the go-ahead, then write, sync and
/// read back the pattern.
const PEER_ROLE_WRITER: &str = "writer";
/// Peer role: open read-only and close again.
const PEER_ROLE_READER_OPEN_CLOSE: &str = "reader-open-close";
/// Peer role: run one command per stdin line and answer each with
/// [`LINE_OK`] (see [`peer_script`]).
const PEER_ROLE_SCRIPT: &str = "script";

/// Protocol lines, one per line on the peer's stdout (peer → coordinator) or
/// stdin (coordinator → peer).
const LINE_OPENED: &str = "opened";
const LINE_WRITE: &str = "write";
const LINE_WRITTEN: &str = "written";
const LINE_CLOSED: &str = "closed";
const LINE_OK: &str = "ok";

type TestResult<T = ()> = Result<T, String>;

/// The file's content before the test writes to it.
fn initial_content() -> Vec<u8> {
    let mut content = b"initial content\n".to_vec();
    content.resize(FILE_LEN, b'.');
    content
}

/// The bytes the writer puts into the file. Differs from
/// [`initial_content`] from the first byte on, so a write that did not reach
/// the file cannot be mistaken for one that did.
fn written_pattern() -> Vec<u8> {
    (0..FILE_LEN).map(|i| b'A' + (i % 26) as u8).collect()
}

/// The bytes a second writer puts into the file. Differs from both
/// [`initial_content`] and [`written_pattern`] from the first byte on.
fn second_written_pattern() -> Vec<u8> {
    (0..FILE_LEN).map(|i| b'z' - (i % 26) as u8).collect()
}

/// The content a scripted peer's `create`, `write` and `expect` commands name.
fn named_content(name: &str) -> TestResult<Vec<u8>> {
    match name {
        "initial" => Ok(initial_content()),
        "a" => Ok(written_pattern()),
        "b" => Ok(second_written_pattern()),
        other => Err(format!("unknown content name {other:?}")),
    }
}

fn errno_text(what: &str) -> String {
    format!("{what}: {}", std::io::Error::last_os_error())
}

/// A page-aligned heap buffer of [`FILE_LEN`] bytes. A cache-bypassing
/// transfer on macOS goes straight to the filesystem only when the user
/// buffer is page-aligned too.
struct PageBuffer {
    ptr: *mut u8,
    layout: std::alloc::Layout,
}

impl PageBuffer {
    fn zeroed() -> Self {
        let layout = std::alloc::Layout::from_size_align(FILE_LEN, FILE_LEN)
            .expect("FILE_LEN is a power of two");
        // SAFETY: the layout has a non-zero size.
        let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
        if ptr.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        Self { ptr, layout }
    }

    fn from_bytes(bytes: &[u8]) -> Self {
        let mut buffer = Self::zeroed();
        buffer.as_mut_slice().copy_from_slice(bytes);
        buffer
    }

    fn as_slice(&self) -> &[u8] {
        // SAFETY: `ptr` points to `FILE_LEN` initialized bytes owned by self.
        unsafe { std::slice::from_raw_parts(self.ptr, FILE_LEN) }
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: as above, and `&mut self` makes the borrow unique.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, FILE_LEN) }
    }
}

impl Drop for PageBuffer {
    fn drop(&mut self) {
        // SAFETY: allocated in `zeroed` with this same layout.
        unsafe { std::alloc::dealloc(self.ptr, self.layout) };
    }
}

/// An open descriptor whose close is checked: [`Fd::close`] reports close(2)'s
/// result. A descriptor dropped on an error path is closed without a check.
///
/// Every descriptor is opened close-on-exec. Without it the peer process
/// would inherit the coordinator's descriptors, and a close in the coordinator
/// would no longer be the last reference to its open file description, so it
/// would not reach the filesystem at all.
struct Fd {
    raw: libc::c_int,
    label: &'static str,
}

impl Fd {
    fn open(path: &str, flags: libc::c_int, label: &'static str) -> TestResult<Self> {
        let c_path = CString::new(path).map_err(|e| format!("path {path:?}: {e}"))?;
        // SAFETY: `c_path` is a valid NUL-terminated string.
        let raw = unsafe {
            libc::open(
                c_path.as_ptr(),
                flags | libc::O_CLOEXEC,
                0o644 as libc::c_uint,
            )
        };
        if raw < 0 {
            return Err(errno_text(&format!("open {label} ({path})")));
        }
        Ok(Self { raw, label })
    }

    /// Make data transfers on this descriptor go to the filesystem rather
    /// than the page cache (macOS `F_NOCACHE`; see the module docs).
    fn bypass_page_cache(&self) -> TestResult {
        #[cfg(target_os = "macos")]
        {
            // SAFETY: plain fcntl on a descriptor this value owns.
            if unsafe { libc::fcntl(self.raw, libc::F_NOCACHE, 1) } < 0 {
                return Err(errno_text(&format!("fcntl(F_NOCACHE) on {}", self.label)));
            }
        }
        Ok(())
    }

    /// Write `data` (exactly one page) at offset 0.
    fn pwrite_page(&self, data: &[u8]) -> TestResult {
        let buffer = PageBuffer::from_bytes(data);
        // SAFETY: the buffer holds FILE_LEN readable bytes.
        let n = unsafe {
            libc::pwrite(
                self.raw,
                buffer.as_slice().as_ptr() as *const libc::c_void,
                FILE_LEN,
                0,
            )
        };
        if n < 0 {
            return Err(errno_text(&format!("pwrite through {}", self.label)));
        }
        if n as usize != FILE_LEN {
            return Err(format!(
                "pwrite through {} wrote {n} of {FILE_LEN} bytes",
                self.label
            ));
        }
        Ok(())
    }

    /// Read the page at offset 0.
    fn pread_page(&self) -> TestResult<Vec<u8>> {
        let mut buffer = PageBuffer::zeroed();
        // SAFETY: the buffer has room for FILE_LEN bytes.
        let n = unsafe {
            libc::pread(
                self.raw,
                buffer.as_mut_slice().as_mut_ptr() as *mut libc::c_void,
                FILE_LEN,
                0,
            )
        };
        if n < 0 {
            return Err(errno_text(&format!("pread through {}", self.label)));
        }
        Ok(buffer.as_slice()[..n as usize].to_vec())
    }

    fn fsync(&self) -> TestResult {
        // SAFETY: plain fsync on a descriptor this value owns.
        if unsafe { libc::fsync(self.raw) } < 0 {
            return Err(errno_text(&format!("fsync of {}", self.label)));
        }
        Ok(())
    }

    /// A write through this descriptor must be refused with `EBADF`: the
    /// descriptor was opened without write access.
    fn expect_write_refused(&self) -> TestResult {
        let buffer = PageBuffer::from_bytes(&written_pattern());
        // SAFETY: the buffer holds FILE_LEN readable bytes.
        let n = unsafe {
            libc::pwrite(
                self.raw,
                buffer.as_slice().as_ptr() as *const libc::c_void,
                FILE_LEN,
                0,
            )
        };
        let err = std::io::Error::last_os_error();
        if n >= 0 {
            return Err(format!(
                "pwrite through read-only {} succeeded ({n} bytes); it must fail with EBADF",
                self.label
            ));
        }
        if err.raw_os_error() != Some(libc::EBADF) {
            return Err(format!(
                "pwrite through read-only {} failed with {err}; expected EBADF",
                self.label
            ));
        }
        Ok(())
    }

    fn close(self) -> TestResult {
        let raw = self.raw;
        let label = self.label;
        std::mem::forget(self);
        // SAFETY: `raw` is open and owned here; forgetting `self` above keeps
        // Drop from closing it a second time.
        if unsafe { libc::close(raw) } < 0 {
            return Err(errno_text(&format!("close of {label}")));
        }
        Ok(())
    }
}

impl Drop for Fd {
    fn drop(&mut self) {
        // SAFETY: `raw` is open and owned by this value.
        unsafe { libc::close(self.raw) };
    }
}

fn expect_content(what: &str, actual: &[u8], expected: &[u8]) -> TestResult {
    if actual == expected {
        return Ok(());
    }
    let first_difference = actual
        .iter()
        .zip(expected)
        .position(|(a, e)| a != e)
        .unwrap_or_else(|| actual.len().min(expected.len()));
    Err(format!(
        "{what}: got {} bytes, expected {}; first difference at byte {first_difference} \
         (got {:?}, expected {:?})",
        actual.len(),
        expected.len(),
        String::from_utf8_lossy(
            &actual[first_difference..(first_difference + 16).min(actual.len())]
        ),
        String::from_utf8_lossy(
            &expected[first_difference..(first_difference + 16).min(expected.len())]
        ),
    ))
}

/// Create (or truncate) the file and give it [`initial_content`].
fn create_with_initial_content(path: &str) -> TestResult {
    let fd = Fd::open(
        path,
        libc::O_CREAT | libc::O_TRUNC | libc::O_RDWR,
        "creating descriptor",
    )?;
    fd.bypass_page_cache()?;
    fd.pwrite_page(&initial_content())?;
    fd.fsync()?;
    fd.close()
}

/// The file's content as a new open sees it, after an `fsync` that pushes
/// anything still cached to the filesystem.
fn read_through_new_open(path: &str) -> TestResult<Vec<u8>> {
    let fd = Fd::open(path, libc::O_RDONLY, "new read-only descriptor")?;
    fd.fsync()?;
    fd.bypass_page_cache()?;
    let content = fd.pread_page()?;
    fd.close()?;
    Ok(content)
}

/// The second process of a two-process test, started with [`run_peer`]'s
/// command line and driven line by line.
struct Peer {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    role: &'static str,
}

impl Peer {
    fn spawn(role: &'static str, path: &str) -> TestResult<Self> {
        Self::spawn_with(role, &[PEER_COMMAND, role, path], &[])
    }

    /// A [`PEER_ROLE_SCRIPT`] peer called `name` in messages, run with the
    /// extra environment `env`.
    fn spawn_script(name: &'static str, path: &str, env: &[(String, String)]) -> TestResult<Self> {
        Self::spawn_with(name, &[PEER_COMMAND, PEER_ROLE_SCRIPT, path, name], env)
    }

    fn spawn_with(name: &'static str, args: &[&str], env: &[(String, String)]) -> TestResult<Self> {
        let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
        let mut child = Command::new(&exe)
            .args(args)
            .envs(env.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("spawn {} {args:?}: {e}", exe.display()))?;
        let stdin = child.stdin.take().ok_or("peer stdin was not piped")?;
        let stdout = child.stdout.take().ok_or("peer stdout was not piped")?;
        Ok(Self {
            child,
            stdin: Some(stdin),
            stdout: BufReader::new(stdout),
            role: name,
        })
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Have a scripted peer run `command` and wait for its [`LINE_OK`].
    fn step(&mut self, command: &str) -> TestResult {
        self.send(command)?;
        self.expect(LINE_OK)
            .map_err(|e| format!("{} could not {command:?}: {e}", self.role))
    }

    /// Wait for the peer to report `expected`. A peer that exits first has
    /// failed; its exit status is in the error and its stderr in ours.
    fn expect(&mut self, expected: &str) -> TestResult {
        let mut line = String::new();
        let n = self
            .stdout
            .read_line(&mut line)
            .map_err(|e| format!("reading from {} peer: {e}", self.role))?;
        if n == 0 {
            let status = self.child.wait().map_err(|e| format!("waiting for peer: {e}"))?;
            return Err(format!(
                "{} peer exited ({status}) before reporting {expected:?}",
                self.role
            ));
        }
        if line.trim_end() != expected {
            return Err(format!(
                "{} peer reported {:?}, expected {expected:?}",
                self.role,
                line.trim_end()
            ));
        }
        Ok(())
    }

    fn send(&mut self, line: &str) -> TestResult {
        let stdin = self.stdin.as_mut().ok_or("peer stdin already closed")?;
        writeln!(stdin, "{line}")
            .and_then(|()| stdin.flush())
            .map_err(|e| format!("writing {line:?} to {} peer: {e}", self.role))
    }

    /// Close the peer's stdin and require a successful exit.
    fn finish(mut self) -> TestResult {
        drop(self.stdin.take());
        let status = self.child.wait().map_err(|e| format!("waiting for peer: {e}"))?;
        if !status.success() {
            return Err(format!("{} peer exited with {status}", self.role));
        }
        Ok(())
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        // On an error path the peer may still be waiting for a line; closing
        // its stdin makes it exit, and waiting reaps it.
        drop(self.stdin.take());
        let _ = self.child.wait();
    }
}

/// Run one test body: print its outcome, exit 1 on failure.
fn run(name: &str, args: &[String], body: impl FnOnce(&str) -> TestResult) {
    let Some(test_dir) = args.first() else {
        eprintln!("Usage: {name} <test_directory>");
        std::process::exit(1);
    };
    match body(test_dir) {
        Ok(()) => println!("{name}: PASSED"),
        Err(e) => {
            eprintln!("{name}: FAILED: {e}");
            std::process::exit(1);
        }
    }
}

/// Process A opens the file read-only, process B opens it read-write, A
/// closes; B's write, sync and read-back still succeed, and a new open sees
/// B's bytes.
pub fn test_reader_close_keeps_other_process_writer_ops(args: &[String]) {
    run("reader-close-keeps-other-process-writer-ops", args, |dir| {
        let path = format!("{dir}/reader_close_other_process_writer.bin");
        create_with_initial_content(&path)?;

        let reader = Fd::open(&path, libc::O_RDONLY, "process A's read-only descriptor")?;
        reader.bypass_page_cache()?;
        expect_content(
            "process A's read before B opens",
            &reader.pread_page()?,
            &initial_content(),
        )?;
        // Negative control: a refused write is detected as one.
        reader.expect_write_refused()?;

        let mut writer = Peer::spawn(PEER_ROLE_WRITER, &path)?;
        writer.expect(LINE_OPENED)?;
        println!("process B holds the file read-write; process A closes its read-only descriptor");
        reader.close()?;

        writer.send(LINE_WRITE)?;
        writer.expect(LINE_WRITTEN)?;
        writer.finish()?;

        let after = read_through_new_open(&path)?;
        expect_content("content after B's write", &after, &written_pattern())?;
        if after == initial_content() {
            return Err("the file still holds its initial content".to_string());
        }
        Ok(())
    });
}

/// One process opens the file read-only, read-only and read-write. Closing the
/// first read-only descriptor leaves the read-write one writable; closing that
/// leaves the remaining read-only one readable.
pub fn test_reader_close_keeps_same_process_writer_ops(args: &[String]) {
    run("reader-close-keeps-same-process-writer-ops", args, |dir| {
        let path = format!("{dir}/reader_close_same_process_writer.bin");
        create_with_initial_content(&path)?;

        let first_reader = Fd::open(&path, libc::O_RDONLY, "first read-only descriptor")?;
        let second_reader = Fd::open(&path, libc::O_RDONLY, "second read-only descriptor")?;
        let writer = Fd::open(&path, libc::O_RDWR, "read-write descriptor")?;
        for fd in [&first_reader, &second_reader, &writer] {
            fd.bypass_page_cache()?;
        }
        expect_content(
            "first read-only descriptor before the write",
            &first_reader.pread_page()?,
            &initial_content(),
        )?;
        // Negative control: a refused write is detected as one.
        second_reader.expect_write_refused()?;

        first_reader.close()?;
        writer.pwrite_page(&written_pattern())?;
        writer.fsync()?;
        expect_content(
            "read-write descriptor's read-back",
            &writer.pread_page()?,
            &written_pattern(),
        )?;

        writer.close()?;
        expect_content(
            "remaining read-only descriptor after the writer closed",
            &second_reader.pread_page()?,
            &written_pattern(),
        )?;
        second_reader.close()?;

        expect_content(
            "content through a new open",
            &read_through_new_open(&path)?,
            &written_pattern(),
        )
    });
}

/// Process A holds the file open read-write and dirties a shared writable
/// mapping of it. Process B opens the file read-only and closes it: that close
/// succeeds, even when the filesystem writes A's dirty page back during it.
/// Once A unmaps and closes, the mapped bytes are the file's content.
pub fn test_close_during_other_process_dirty_mapping_ops(args: &[String]) {
    run(
        "close-during-other-process-dirty-mapping-ops",
        args,
        |dir| {
            let path = format!("{dir}/close_during_dirty_mapping.bin");
            create_with_initial_content(&path)?;

            let fd = Fd::open(&path, libc::O_RDWR, "process A's read-write descriptor")?;
            // SAFETY: maps FILE_LEN bytes of a file that is FILE_LEN bytes long.
            let map = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    FILE_LEN,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    fd.raw,
                    0,
                )
            };
            if map == libc::MAP_FAILED {
                return Err(errno_text("mmap of process A's descriptor"));
            }
            let pattern = written_pattern();
            // SAFETY: the mapping is FILE_LEN bytes, writable, and not aliased by
            // any Rust reference.
            //
            // Nothing in this process syncs the page before B's close, so it is
            // still dirty then unless the kernel wrote it back on its own in the
            // milliseconds between. In that case B's close has nothing to write
            // back and the command still passes: the timing can make the check
            // weaker, never make it fail on a filesystem that behaves correctly.
            unsafe { std::ptr::copy_nonoverlapping(pattern.as_ptr(), map as *mut u8, FILE_LEN) };

            let mut reader = Peer::spawn(PEER_ROLE_READER_OPEN_CLOSE, &path)?;
            let peer_result = reader.expect(LINE_CLOSED).and_then(|()| reader.finish());

            // SAFETY: unmaps exactly the mapping created above.
            let unmapped = unsafe { libc::munmap(map, FILE_LEN) };
            let unmap_error = (unmapped < 0).then(|| errno_text("munmap"));
            let close_result = fd.close();
            peer_result?;
            if let Some(e) = unmap_error {
                return Err(e);
            }
            close_result?;

            let after = read_through_new_open(&path)?;
            expect_content("content after the mapping was unmapped", &after, &pattern)?;
            if after == initial_content() {
                return Err("the file still holds its initial content".to_string());
            }
            Ok(())
        },
    );
}

/// The command name of [`test_cross_identity_open_not_shared_ops`].
pub const CROSS_IDENTITY_COMMAND: &str = "cross-identity-open-not-shared-ops";

/// Why [`test_cross_identity_open_not_shared_ops`] cannot run on a transport
/// that offers no [`ProcessBranches`].
pub const NO_PROCESS_VIEWS_REASON: &str = "the transport resolves no distinct caller identities \
     that are served different content: it binds branches by path, not by process, so every \
     process that opens one path sees the same view";

/// What [`test_cross_identity_open_not_shared_ops`] needs from a transport:
/// a way to serve one process a view of the session of its own.
///
/// Two processes that open the same path are two caller identities, and the
/// opens each one makes belong to it. When both are served the same view,
/// one identity's open serving the other's reads would return the very bytes
/// its own open would, so nothing could tell the difference. A process bound
/// to its own branch reads that branch's bytes through its own open, and
/// another identity's open of the same path holds different ones.
///
/// The interpose transport binds processes to branches; its implementation
/// lives with the helper binary (`agentharborfs-e2e-tests`), which owns the
/// connection to the daemon. Transports that bind branches by path have none.
pub trait ProcessBranches {
    /// Snapshot the session's default branch as it is now and create a branch
    /// from that snapshot. Returns the new branch's id.
    fn branch_from_snapshot(&mut self) -> Result<String, String>;

    /// Bind process `pid` to `branch`: from then on the session serves that
    /// process, and each open it makes, from `branch`.
    fn bind(&mut self, branch: &str, pid: u32) -> Result<(), String>;

    /// Extra environment for the peer processes, so that the session holds
    /// each of their opens on that process's behalf and serves every read and
    /// write through it.
    fn peer_env(&self) -> Vec<(String, String)>;
}

/// Two caller identities never share an open: one identity's open never
/// serves another identity's reads or writes.
///
/// Process A, served from the default branch, creates the file with
/// [`initial_content`]; the session is snapshotted and a branch made from the
/// snapshot. A opens the file read-write, writes [`written_pattern`] and holds
/// it open. Process B, bound to the branch, opens the same path: its reads
/// must return the snapshot's bytes, not A's. B's read-only open must refuse a
/// write (negative control); B then opens the file read-write and writes
/// [`second_written_pattern`], and A's open still reads A's bytes. Process C,
/// served from the default branch like A, must read A's bytes through an open
/// of its own (control: the read path does see A's write wherever the view is
/// A's). After every descriptor is closed, a new open by A reads A's bytes and
/// a new open by B reads B's.
///
/// A transport that served B's open, read or write through A's open, or A's
/// through B's, fails one of these reads: the three contents differ from the
/// first byte on.
///
/// The peers' transfers do not set `F_NOCACHE` or `fsync`: on the interpose
/// transport each of their opens is held by the daemon and every read and
/// write is a request to it (see [`ProcessBranches::peer_env`]), so no page
/// cache sits between a peer and the open that serves it.
///
/// Without [`ProcessBranches`] the command reports itself unavailable
/// ([`crate::report_unavailable`]) instead of passing.
pub fn test_cross_identity_open_not_shared_ops(
    args: &[String],
    branches: Option<&mut dyn ProcessBranches>,
) {
    let Some(branches) = branches else {
        crate::report_unavailable(CROSS_IDENTITY_COMMAND, NO_PROCESS_VIEWS_REASON);
    };
    run(CROSS_IDENTITY_COMMAND, args, |dir| {
        cross_identity_open_not_shared(dir, branches)
    });
}

fn cross_identity_open_not_shared(dir: &str, branches: &mut dyn ProcessBranches) -> TestResult {
    let path = format!("{dir}/cross_identity_open.bin");
    let env = branches.peer_env();

    let mut a = Peer::spawn_script("process A (default branch)", &path, &env)?;
    a.step("create initial")?;
    let branch = branches.branch_from_snapshot()?;
    println!("branch {branch} made from a snapshot that holds the initial content");

    // Vacuity guard: A's write is in A's open before B opens anything, so a
    // B that were served through A's open would read A's bytes.
    a.step("open-rw")?;
    a.step("write a")?;
    a.step("expect a")?;

    // B is bound before it opens anything: it is blocked on its stdin until
    // its first command.
    let mut b = Peer::spawn_script("process B (bound to the branch)", &path, &env)?;
    branches.bind(&branch, b.pid())?;
    println!("process B (pid {}) bound to branch {branch}", b.pid());

    b.step("open-ro")?;
    b.step("expect initial")?;
    // Negative control: a refused write through B's read-only open is
    // detected as one.
    b.step("refuse-write")?;
    b.step("close")?;

    b.step("open-rw")?;
    b.step("write b")?;
    b.step("expect b")?;
    a.step("expect a")?;

    // Control: an identity served A's view reads A's bytes through an open of
    // its own, so B's reads above saw the snapshot because B's opens are B's.
    let mut c = Peer::spawn_script("process C (default branch)", &path, &env)?;
    c.step("open-ro")?;
    c.step("expect a")?;
    c.step("close")?;
    c.finish()?;

    b.step("close")?;
    a.step("close")?;

    a.step("open-ro")?;
    a.step("expect a")?;
    a.step("close")?;
    b.step("open-ro")?;
    b.step("expect b")?;
    b.step("close")?;
    a.finish()?;
    b.finish()
}

/// Entry point of the second process: `shared-open-peer <role> <path>`.
///
/// - `writer`: opens the file read-write and reports `opened`; on `write`,
///   writes [`written_pattern`], syncs, reads it back, closes and reports
///   `written`.
/// - `reader-open-close`: opens the file read-only, closes it and reports
///   `closed`.
/// - `script <path> <name>`: runs the commands it reads, one per line, and
///   answers each with `ok` (see [`peer_script`]); `name` labels its errors.
///
/// Any failure goes to stderr and exits 1, which the coordinator sees as the
/// peer exiting before its next line.
pub fn run_peer(args: &[String]) {
    let (Some(role), Some(path)) = (args.first(), args.get(1)) else {
        eprintln!("Usage: {PEER_COMMAND} <role> <path> [<name>]");
        std::process::exit(1);
    };
    let name = args.get(2).map_or(role.as_str(), String::as_str);
    let result = match role.as_str() {
        PEER_ROLE_WRITER => peer_writer(path),
        PEER_ROLE_READER_OPEN_CLOSE => peer_reader_open_close(path),
        PEER_ROLE_SCRIPT => peer_script(path),
        other => Err(format!("unknown peer role {other:?}")),
    };
    if let Err(e) = result {
        eprintln!("{PEER_COMMAND} {name}: {e}");
        std::process::exit(1);
    }
}

fn report(line: &str) -> TestResult {
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{line}")
        .and_then(|()| stdout.flush())
        .map_err(|e| format!("reporting {line:?}: {e}"))
}

fn await_line(expected: &str) -> TestResult {
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| format!("waiting for {expected:?}: {e}"))?;
    if line.trim_end() != expected {
        return Err(format!(
            "got {:?} while waiting for {expected:?}",
            line.trim_end()
        ));
    }
    Ok(())
}

fn peer_writer(path: &str) -> TestResult {
    let fd = Fd::open(path, libc::O_RDWR, "process B's read-write descriptor")?;
    fd.bypass_page_cache()?;
    report(LINE_OPENED)?;
    await_line(LINE_WRITE)?;
    fd.pwrite_page(&written_pattern())?;
    fd.fsync()?;
    expect_content(
        "process B's read-back",
        &fd.pread_page()?,
        &written_pattern(),
    )?;
    fd.close()?;
    report(LINE_WRITTEN)
}

fn peer_reader_open_close(path: &str) -> TestResult {
    let fd = Fd::open(path, libc::O_RDONLY, "process B's read-only descriptor")?;
    fd.close()?;
    report(LINE_CLOSED)
}

/// A scripted peer: holds at most one descriptor of `path` and runs the
/// commands it reads from stdin, one per line, answering each with
/// [`LINE_OK`]:
///
/// - `create <content>`: create or truncate the file, write `<content>`, close;
/// - `open-ro` / `open-rw`: open the file read-only / read-write and hold it;
/// - `write <content>`: write `<content>` through the held descriptor;
/// - `expect <content>`: read through the held descriptor; it must be `<content>`;
/// - `refuse-write`: a write through the held descriptor must fail with `EBADF`;
/// - `close`: close the held descriptor.
///
/// `<content>` is `initial`, `a` or `b` ([`named_content`]). The first failing
/// command ends the peer with an error. It exits when its stdin closes.
fn peer_script(path: &str) -> TestResult {
    let mut held: Option<Fd> = None;
    for line in std::io::stdin().lock().lines() {
        let line = line.map_err(|e| format!("reading a command: {e}"))?;
        let (verb, operand) = line.split_once(' ').unwrap_or((line.as_str(), ""));
        match verb {
            "create" => {
                let fd = Fd::open(
                    path,
                    libc::O_CREAT | libc::O_TRUNC | libc::O_RDWR,
                    "creating descriptor",
                )?;
                fd.pwrite_page(&named_content(operand)?)?;
                fd.close()?;
            }
            "open-ro" | "open-rw" => {
                if held.is_some() {
                    return Err(format!("{line:?} while a descriptor is already open"));
                }
                held = Some(if verb == "open-ro" {
                    Fd::open(path, libc::O_RDONLY, "read-only descriptor")?
                } else {
                    Fd::open(path, libc::O_RDWR, "read-write descriptor")?
                });
            }
            "write" => held_descriptor(&held, &line)?.pwrite_page(&named_content(operand)?)?,
            "expect" => {
                let fd = held_descriptor(&held, &line)?;
                expect_content(
                    &format!("read through the {}", fd.label),
                    &fd.pread_page()?,
                    &named_content(operand)?,
                )?;
            }
            "refuse-write" => held_descriptor(&held, &line)?.expect_write_refused()?,
            "close" => match held.take() {
                Some(fd) => fd.close()?,
                None => return Err(no_descriptor(&line)),
            },
            _ => return Err(format!("unknown command {line:?}")),
        }
        report(LINE_OK)?;
    }
    Ok(())
}

/// The scripted peer's held descriptor, which the command `line` needs.
fn held_descriptor<'a>(held: &'a Option<Fd>, line: &str) -> TestResult<&'a Fd> {
    held.as_ref().ok_or_else(|| no_descriptor(line))
}

fn no_descriptor(line: &str) -> String {
    format!("{line:?} with no descriptor open")
}
