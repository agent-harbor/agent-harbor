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
//!
//! The second process is this same helper binary started again with the
//! `shared-open-peer` command (see [`run_peer`]), so it is a distinct OS
//! process that inherits the transport's environment (the interpose shim's
//! variables, the working directory inside the mount). The two processes take
//! turns through the peer's stdin and stdout, never through sleeps.
//!
//! On macOS every descriptor that moves file data sets `F_NOCACHE`, so a
//! `pwrite`/`pread` goes to the filesystem instead of being absorbed by the
//! unified buffer cache and written back later under some other descriptor.
//! Elsewhere the writes are followed by `fsync`, which pushes them to the
//! filesystem before the command checks the result.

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

/// Protocol lines, one per line on the peer's stdout (peer → coordinator) or
/// stdin (coordinator → peer).
const LINE_OPENED: &str = "opened";
const LINE_WRITE: &str = "write";
const LINE_WRITTEN: &str = "written";
const LINE_CLOSED: &str = "closed";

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
        let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
        let mut child = Command::new(&exe)
            .args([PEER_COMMAND, role, path])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("spawn {} {PEER_COMMAND} {role}: {e}", exe.display()))?;
        let stdin = child.stdin.take().ok_or("peer stdin was not piped")?;
        let stdout = child.stdout.take().ok_or("peer stdout was not piped")?;
        Ok(Self {
            child,
            stdin: Some(stdin),
            stdout: BufReader::new(stdout),
            role,
        })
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

/// Entry point of the second process: `shared-open-peer <role> <path>`.
///
/// - `writer`: opens the file read-write and reports `opened`; on `write`,
///   writes [`written_pattern`], syncs, reads it back, closes and reports
///   `written`.
/// - `reader-open-close`: opens the file read-only, closes it and reports
///   `closed`.
///
/// Any failure goes to stderr and exits 1, which the coordinator sees as the
/// peer exiting before its next line.
pub fn run_peer(args: &[String]) {
    let (Some(role), Some(path)) = (args.first(), args.get(1)) else {
        eprintln!("Usage: {PEER_COMMAND} <role> <path>");
        std::process::exit(1);
    };
    let result = match role.as_str() {
        PEER_ROLE_WRITER => peer_writer(path),
        PEER_ROLE_READER_OPEN_CLOSE => peer_reader_open_close(path),
        other => Err(format!("unknown peer role {other:?}")),
    };
    if let Err(e) = result {
        eprintln!("{PEER_COMMAND} {role}: {e}");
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
