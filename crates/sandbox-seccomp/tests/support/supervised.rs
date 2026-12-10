// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A workload of raw system calls, run in a child process under the crate's
//! dynamic filter ([`FilterBuilder::block_filesystem_operations`]) while the
//! crate's [`NotificationHandler`] answers its notifications for a test
//! policy. Shared by the `mediation_*` tests.
//!
//! The parent exports the dynamic filter ([`SeccompFilter::export_bpf`]) and
//! forks. The child applies its private-memory patches, makes the workload's
//! set-up calls, sets `PR_SET_NO_NEW_PRIVS`, installs the program with
//! `seccomp(SECCOMP_SET_MODE_FILTER, SECCOMP_FILTER_FLAG_NEW_LISTENER)` and
//! hands the listener to the parent over a `SOCK_SEQPACKET` pair
//! (`SCM_RIGHTS`). It then waits for the parent's go and makes the workload's
//! filtered calls. Each call's return value (or `-errno`) lands in a
//! `MAP_SHARED` region, which also holds every string, argument vector and
//! output buffer a call uses. The parent serves the listener on a thread of
//! its own until the child is gone (`POLLHUP`) or the test gives up.
//!
//! The target is a separate process, so the supervisor and the target do not
//! share memory: a path the target names can be made to differ from what the
//! supervisor would find at the same address in its own memory
//! ([`Workload::private_cstr`]).
//!
//! The child of a multi-threaded test process may only make
//! async-signal-safe calls before it exits or execs, so the child side below
//! uses raw system calls and pre-built data only: no allocation, no locks, no
//! panics.

#![allow(dead_code)] // Each test binary uses a different part of the harness.

use async_trait::async_trait;
use sandbox_proto::{AuditEntry, FilesystemRequest, FilesystemResponse};
use sandbox_seccomp::{FilterBuilder, NotificationHandler, PathResolver, SupervisorClient};
use std::ffi::c_void;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::support::TestLog;

/// How long the child may take to install its filter and hand over the
/// listener.
const SETUP_WAIT: Duration = Duration::from_secs(10);

/// How long the filtered calls (and a program they exec) may take before the
/// test kills the child. A supervisor that leaves a notification unanswered
/// keeps the child blocked until then.
pub const WORKLOAD_WAIT: Duration = Duration::from_secs(15);

/// How long the supervisor thread waits for a notification before it checks
/// whether to stop, in milliseconds.
const POLL_INTERVAL_MS: libc::c_int = 20;

/// Size of the shared region that holds the results, strings and buffers.
const REGION_LEN: usize = 1 << 20;

/// The most calls a workload can make.
const MAX_STEPS: usize = 128;

/// The result slot of a call that never ran (an exec replaced the image, or
/// the child was killed first).
pub const NOT_RUN: i64 = i64::MIN;

/// Exit status of a child whose set-up failed, plus the step that failed.
const EXIT_SETUP: i32 = 120;

/// `SECCOMP_SET_MODE_FILTER` and `SECCOMP_FILTER_FLAG_NEW_LISTENER` from
/// `<linux/seccomp.h>`.
const SECCOMP_SET_MODE_FILTER: libc::c_long = 1;
const SECCOMP_FILTER_FLAG_NEW_LISTENER: libc::c_long = 1 << 3;

/// One argument of a call.
#[derive(Clone, Copy, Debug)]
pub enum Arg {
    /// The value itself, a pointer into the shared region included.
    Value(libc::c_long),
    /// The return value of an earlier step of the same workload (a
    /// descriptor it opened, for instance).
    Result(usize),
}

/// A plain value argument.
pub fn v(value: impl Into<i64>) -> Arg {
    Arg::Value(value.into() as libc::c_long)
}

/// The arguments of a call, padded with zeros to six.
pub fn args(list: &[Arg]) -> [Arg; 6] {
    let mut all = [Arg::Value(0); 6];
    all[..list.len()].copy_from_slice(list);
    all
}

/// One system call of the workload.
#[derive(Clone, Copy, Debug)]
struct Step {
    /// Made after the filter is installed (`true`) or before it (`false`).
    filtered: bool,
    nr: libc::c_long,
    args: [Arg; 6],
}

/// Bytes the child copies into its private memory before it installs the
/// filter, so that the parent's copy at the same address keeps other bytes.
#[derive(Clone, Copy, Debug)]
struct Patch {
    destination: *mut u8,
    source: *const u8,
    len: usize,
}

/// An output buffer in the shared region, read back after the run.
#[derive(Clone, Copy, Debug)]
pub struct Out {
    offset: usize,
    len: usize,
}

/// The shared anonymous mapping a workload lives in.
struct Region {
    base: *mut u8,
    used: usize,
}

impl Region {
    fn new() -> Self {
        // SAFETY: a fresh anonymous mapping; the result is checked.
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                REGION_LEN,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(base, libc::MAP_FAILED, "map the shared region");
        let region = Self {
            base: base.cast(),
            used: MAX_STEPS * 8,
        };
        for step in 0..MAX_STEPS {
            // SAFETY: the result slots lie at the start of the mapping.
            unsafe { region.results().add(step).write(NOT_RUN) };
        }
        region
    }

    fn results(&self) -> *mut i64 {
        self.base.cast()
    }

    /// Reserves `len` zeroed bytes aligned to 8 and returns their offset.
    fn reserve(&mut self, len: usize) -> usize {
        let offset = self.used.next_multiple_of(8);
        assert!(offset + len <= REGION_LEN, "the shared region is full");
        self.used = offset + len;
        offset
    }

    fn address(&self, offset: usize) -> *mut u8 {
        // SAFETY: offsets come from `reserve`, inside the mapping.
        unsafe { self.base.add(offset) }
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: the mapping is `REGION_LEN` bytes long and stays mapped
        // for the life of `self`.
        unsafe { std::slice::from_raw_parts(self.base, REGION_LEN) }
    }
}

impl Drop for Region {
    fn drop(&mut self) {
        // SAFETY: unmaps exactly the mapping `new` created.
        unsafe { libc::munmap(self.base.cast(), REGION_LEN) };
    }
}

/// The raw system calls a child makes, and the memory they use.
pub struct Workload {
    region: Region,
    steps: Vec<Step>,
    patches: Vec<Patch>,
    /// Private buffers the patches rewrite in the child. Kept alive (and at
    /// the same address) until the child is gone.
    private: Vec<Box<[u8]>>,
}

impl Default for Workload {
    fn default() -> Self {
        Self::new()
    }
}

impl Workload {
    pub fn new() -> Self {
        Self {
            region: Region::new(),
            steps: Vec::new(),
            patches: Vec::new(),
            private: Vec::new(),
        }
    }

    /// A NUL-terminated copy of `bytes` in the shared region.
    pub fn cstr(&mut self, bytes: &[u8]) -> Arg {
        let offset = self.region.reserve(bytes.len() + 1);
        let address = self.region.address(offset);
        // SAFETY: `reserve` returned `bytes.len() + 1` zeroed bytes.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), address, bytes.len()) };
        Arg::Value(address as libc::c_long)
    }

    /// A NUL-terminated copy of `path` in the shared region.
    pub fn path(&mut self, path: &Path) -> Arg {
        self.cstr(path.as_os_str().as_bytes())
    }

    /// A zeroed output buffer of `len` bytes in the shared region.
    pub fn out(&mut self, len: usize) -> (Arg, Out) {
        let offset = self.region.reserve(len);
        (
            Arg::Value(self.region.address(offset) as libc::c_long),
            Out { offset, len },
        )
    }

    /// A NULL-terminated argument or environment vector in the shared
    /// region.
    pub fn vector(&mut self, items: &[&[u8]]) -> Arg {
        let pointers: Vec<libc::c_long> = items
            .iter()
            .map(|item| match self.cstr(item) {
                Arg::Value(pointer) => pointer,
                Arg::Result(_) => unreachable!("cstr returns a value"),
            })
            .collect();
        let offset = self.region.reserve((pointers.len() + 1) * 8);
        let array = self.region.address(offset).cast::<libc::c_long>();
        for (index, pointer) in pointers.iter().enumerate() {
            // SAFETY: `reserve` returned room for every pointer and the NULL.
            unsafe { array.add(index).write(*pointer) };
        }
        Arg::Value(array as libc::c_long)
    }

    /// A NUL-terminated string in private (copy-on-write) memory that holds
    /// `parent` in the parent, where the supervisor runs, and `child` in the
    /// child, which rewrites its copy before it installs the filter.
    pub fn private_cstr(&mut self, parent: &[u8], child: &[u8]) -> Arg {
        let mut buffer = vec![0u8; parent.len().max(child.len()) + 1].into_boxed_slice();
        buffer[..parent.len()].copy_from_slice(parent);
        let destination = buffer.as_mut_ptr();
        let Arg::Value(source) = self.cstr(child) else {
            unreachable!("cstr returns a value")
        };
        self.patches.push(Patch {
            destination,
            source: source as *const u8,
            len: child.len() + 1,
        });
        self.private.push(buffer);
        Arg::Value(destination as libc::c_long)
    }

    /// A call the child makes before it installs the filter. Returns its
    /// step number.
    pub fn before_filter(&mut self, nr: libc::c_long, args: [Arg; 6]) -> usize {
        self.push(false, nr, args)
    }

    /// A call the child makes under the filter. Returns its step number.
    pub fn call(&mut self, nr: libc::c_long, args: [Arg; 6]) -> usize {
        self.push(true, nr, args)
    }

    fn push(&mut self, filtered: bool, nr: libc::c_long, args: [Arg; 6]) -> usize {
        assert!(self.steps.len() < MAX_STEPS, "too many steps");
        self.steps.push(Step { filtered, nr, args });
        self.steps.len() - 1
    }

    /// Runs the workload under the dynamic filter, the notifications
    /// answered by the crate's handler for `policy`.
    pub fn run_supervised(self, policy: TestPolicy, log: &mut TestLog) -> Ran {
        let handler = handler_for(policy);
        self.run_served(move |listener, stop| serve(&handler, listener, stop), log)
    }

    /// Runs the workload under the dynamic filter, its listener served by
    /// `serve` (on a thread of its own) until the child is gone. `serve`
    /// returns the errors it wants the test to see.
    pub fn run_served<F>(self, serve: F, log: &mut TestLog) -> Ran
    where
        F: FnOnce(RawFd, &AtomicBool) -> Vec<String> + Send + 'static,
    {
        let program = dynamic_filter_program();
        self.run_child(Some((program, Box::new(serve))), log)
    }

    /// Runs the workload in a child without any filter: the control.
    pub fn run_unfiltered(self, log: &mut TestLog) -> Ran {
        self.run_child(None, log)
    }

    fn run_child(self, supervision: Option<Supervision>, log: &mut TestLog) -> Ran {
        let program = supervision.as_ref().map(|(program, _)| libc::sock_fprog {
            len: u16::try_from(program.len()).expect("the program fits a sock_fprog"),
            filter: program.as_ptr().cast_mut(),
        });
        let mut pair = [0 as RawFd; 2];
        // SAFETY: `pair` has room for both descriptors.
        let made = unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                0,
                pair.as_mut_ptr(),
            )
        };
        assert_eq!(made, 0, "socketpair: {}", std::io::Error::last_os_error());
        // SAFETY: fork(2); the child only runs `child_main`.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork: {}", std::io::Error::last_os_error());
        if pid == 0 {
            // SAFETY: the child side, async-signal-safe throughout.
            unsafe {
                libc::close(pair[0]);
                child_main(
                    pair[1],
                    program.as_ref(),
                    &self.steps,
                    &self.patches,
                    self.region.results(),
                )
            }
        }
        // SAFETY: both descriptors came from socketpair and nothing else
        // owns them in the parent.
        let (parent_end, child_end) =
            unsafe { (OwnedFd::from_raw_fd(pair[0]), OwnedFd::from_raw_fd(pair[1])) };
        drop(child_end);

        let setup = receive_setup(&parent_end, supervision.is_some());
        let listener = match setup {
            Ok(listener) => listener,
            Err(error) => {
                let exit = wait_child(pid, Duration::ZERO);
                log.note(format!("the child's set-up failed: {error}; exit {exit:?}"));
                panic!(
                    "the child's set-up failed ({error}, exit {exit:?}): installing the dynamic \
                     filter with a listener of its own is required for this test; {}",
                    log.hint()
                );
            }
        };

        let stop = Arc::new(AtomicBool::new(false));
        let supervisor = match (supervision, listener) {
            (Some((_, serve)), Some(listener)) => {
                let stop = Arc::clone(&stop);
                Some(std::thread::spawn(move || {
                    let errors = serve(listener.as_raw_fd(), &stop);
                    drop(listener);
                    errors
                }))
            }
            _ => None,
        };

        // SAFETY: one byte from a valid buffer.
        let sent = unsafe { libc::write(parent_end.as_raw_fd(), b"g".as_ptr().cast(), 1) };
        assert_eq!(sent, 1, "send the child its go");
        let exit = wait_child(pid, WORKLOAD_WAIT);
        stop.store(true, Ordering::Release);
        let handler_errors = supervisor
            .map(|thread| thread.join().expect("the supervisor thread panicked"))
            .unwrap_or_default();

        let bytes = self.region.bytes().to_vec();
        let results = (0..self.steps.len())
            .map(|step| {
                // SAFETY: a result slot of this workload.
                unsafe { self.region.results().add(step).read() }
            })
            .collect();
        let ran = Ran {
            results,
            bytes,
            exit,
            handler_errors,
        };
        log.note(format!(
            "steps: {:?}\nresults: {:?}\nexit: {:?}\nhandler errors: {:?}",
            self.steps, ran.results, ran.exit, ran.handler_errors
        ));
        ran
    }
}

/// The exported program and the function that serves its listener.
type Supervision = (
    Vec<libc::sock_filter>,
    Box<dyn FnOnce(RawFd, &AtomicBool) -> Vec<String> + Send>,
);

/// What a workload did.
pub struct Ran {
    results: Vec<i64>,
    bytes: Vec<u8>,
    /// How the child ended.
    pub exit: Exit,
    /// The errors the supervisor's handler returned.
    pub handler_errors: Vec<String>,
}

/// How a child ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// It exited with this status (its own, or that of a program it
    /// exec'ed).
    Code(i32),
    /// A signal killed it.
    Signal(i32),
    /// It did not end within [`WORKLOAD_WAIT`] and the test killed it.
    TimedOut,
}

/// A call's outcome: its return value, or the errno it failed with.
pub type CallResult = Result<i64, i32>;

impl Ran {
    /// The outcome of `step`, or `None` if it never ran.
    pub fn result(&self, step: usize) -> Option<CallResult> {
        match self.results[step] {
            NOT_RUN => None,
            value if value < 0 => Some(Err(i32::try_from(-value).unwrap_or(i32::MAX))),
            value => Some(Ok(value)),
        }
    }

    /// The bytes of an output buffer after the run.
    pub fn out(&self, out: Out) -> &[u8] {
        &self.bytes[out.offset..out.offset + out.len]
    }
}

/// Describes an outcome for an assertion message.
pub fn describe(result: Option<CallResult>) -> String {
    match result {
        None => "never ran".to_string(),
        Some(Ok(value)) => format!("succeeded ({value})"),
        Some(Err(errno)) => format!(
            "failed with {} ({errno})",
            std::io::Error::from_raw_os_error(errno)
        ),
    }
}

/// The dynamic filter's rules, exported for a child to install.
pub fn dynamic_filter_program() -> Vec<libc::sock_filter> {
    let mut builder = FilterBuilder::new();
    builder.block_filesystem_operations().expect("build the dynamic filter's rules");
    builder
        .build()
        .expect("build the dynamic filter")
        .export_bpf()
        .expect("export the dynamic filter")
}

/// What the supervisor asked the policy and what it audited.
#[derive(Clone, Default)]
pub struct Record {
    requests: Arc<Mutex<Vec<FilesystemRequest>>>,
    audits: Arc<Mutex<Vec<AuditEntry>>>,
}

impl Record {
    /// The requests the policy answered, in order.
    pub fn requests(&self) -> Vec<FilesystemRequest> {
        self.requests.lock().expect("requests lock").clone()
    }

    /// The audit entries the supervisor sent, in order.
    pub fn audits(&self) -> Vec<AuditEntry> {
        self.audits.lock().expect("audits lock").clone()
    }

    /// Whether the policy was asked for `operation` on `path`.
    pub fn asked(&self, operation: &str, path: &Path) -> bool {
        self.requests()
            .iter()
            .any(|request| request.operation == operation && Path::new(&request.path) == path)
    }

    /// Whether the supervisor audited `operation` on the file at `path`
    /// (the entry's `resolved_path`, the file it found), for syscall `nr`
    /// when one is given.
    pub fn audited(&self, nr: Option<libc::c_long>, operation: &str, path: &Path) -> bool {
        let path = path.to_string_lossy();
        self.audits().iter().any(|entry| {
            let field = |name: &str| entry.details.get(name);
            nr.is_none_or(|nr| field("syscall").and_then(|value| value.as_i64()) == Some(nr))
                && field("operation").and_then(|value| value.as_str()) == Some(operation)
                && field("resolved_path").and_then(|value| value.as_str()) == Some(&*path)
        })
    }

    /// The requests as `operation path` lines, for assertion messages.
    pub fn summary(&self) -> String {
        let requests: Vec<String> = self
            .requests()
            .iter()
            .map(|request| format!("{} {}", request.operation, request.path))
            .collect();
        format!("requests: {requests:?}; audits: {:?}", self.audits())
    }
}

/// The decision function of a [`TestPolicy`].
type Decide = dyn Fn(&FilesystemRequest) -> bool + Send + Sync;

/// A supervisor policy for tests: decides each request with a function and
/// records every request and audit entry.
pub struct TestPolicy {
    decide: Box<Decide>,
    record: Record,
}

impl TestPolicy {
    /// A policy that decides with `decide`; returns it and its record.
    pub fn new(
        decide: impl Fn(&FilesystemRequest) -> bool + Send + Sync + 'static,
    ) -> (Self, Record) {
        let record = Record::default();
        (
            Self {
                decide: Box::new(decide),
                record: record.clone(),
            },
            record,
        )
    }

    /// A policy that allows every request.
    pub fn allow_all() -> (Self, Record) {
        Self::new(|_| true)
    }

    /// A policy that denies every request.
    pub fn deny_all() -> (Self, Record) {
        Self::new(|_| false)
    }
}

#[async_trait]
impl SupervisorClient for TestPolicy {
    async fn request_access(
        &self,
        request: FilesystemRequest,
    ) -> sandbox_seccomp::Result<FilesystemResponse> {
        let allow = (self.decide)(&request);
        self.record.requests.lock().expect("requests lock").push(request);
        Ok(FilesystemResponse {
            allow,
            reason: (!allow).then(|| "denied by the test policy".to_string()),
        })
    }

    async fn send_audit(&self, entry: AuditEntry) -> sandbox_seccomp::Result<()> {
        self.record.audits.lock().expect("audits lock").push(entry);
        Ok(())
    }
}

/// The crate's handler for `policy`, resolving paths from `/`.
pub fn handler_for(policy: TestPolicy) -> NotificationHandler {
    let mut handler = NotificationHandler::with_supervisor(
        Box::new(policy),
        PathResolver::new(PathBuf::from("/")),
    );
    handler.initialize().expect("initialize the notification handler");
    handler
}

/// Answers every notification on `listener` with `handler` until no filtered
/// task is left (`POLLHUP`) or `stop` is set. Returns the handler's errors.
pub fn serve(handler: &NotificationHandler, listener: RawFd, stop: &AtomicBool) -> Vec<String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build the supervisor's runtime");
    let mut errors = Vec::new();
    runtime.block_on(async {
        while !stop.load(Ordering::Acquire) {
            if !wait_readable(listener, POLL_INTERVAL_MS) {
                if listener_hung_up(listener) {
                    break;
                }
                continue;
            }
            if let Err(error) = handler.handle_next(listener).await {
                errors.push(error.to_string());
            }
        }
    });
    errors
}

/// Whether `listener` has a notification within `timeout_ms`.
pub fn wait_readable(listener: RawFd, timeout_ms: libc::c_int) -> bool {
    let mut pollfd = libc::pollfd {
        fd: listener,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid `pollfd`.
    let ready = unsafe { libc::poll(&mut pollfd, 1, timeout_ms) };
    ready > 0 && pollfd.revents & libc::POLLIN != 0
}

/// Whether no task uses the filter of `listener` any more.
fn listener_hung_up(listener: RawFd) -> bool {
    let mut pollfd = libc::pollfd {
        fd: listener,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid `pollfd`.
    let ready = unsafe { libc::poll(&mut pollfd, 1, 0) };
    ready > 0 && pollfd.revents & (libc::POLLHUP | libc::POLLERR) != 0
}

/// Waits for the child's set-up: the listener when it installs the filter,
/// a plain byte when it does not.
fn receive_setup(socket: &OwnedFd, supervised: bool) -> Result<Option<OwnedFd>, String> {
    let mut pollfd = libc::pollfd {
        fd: socket.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let timeout = libc::c_int::try_from(SETUP_WAIT.as_millis()).unwrap_or(libc::c_int::MAX);
    // SAFETY: one valid `pollfd`.
    let ready = unsafe { libc::poll(&mut pollfd, 1, timeout) };
    if ready <= 0 || pollfd.revents & libc::POLLIN == 0 {
        return Err("no word from the child".to_string());
    }
    let mut byte = 0u8;
    let mut iov = libc::iovec {
        iov_base: (&raw mut byte).cast(),
        iov_len: 1,
    };
    let mut control = ControlBuffer([0; 64]);
    // SAFETY: an all-zero msghdr is valid; the fields set below point to
    // live buffers.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = control.0.as_mut_ptr().cast();
    message.msg_controllen = control.0.len() as _;
    // SAFETY: `message` describes valid buffers.
    let received =
        unsafe { libc::recvmsg(socket.as_raw_fd(), &mut message, libc::MSG_CMSG_CLOEXEC) };
    if received != 1 {
        return Err(format!("the child sent {received} bytes"));
    }
    if !supervised {
        return Ok(None);
    }
    // SAFETY: `message` was filled by recvmsg.
    let header = unsafe { libc::CMSG_FIRSTHDR(&message) };
    if header.is_null() {
        return Err(format!("the child sent {:?} and no listener", byte as char));
    }
    // SAFETY: a control message from the kernel; SCM_RIGHTS carries ints.
    unsafe {
        if (*header).cmsg_level != libc::SOL_SOCKET || (*header).cmsg_type != libc::SCM_RIGHTS {
            return Err("the child sent an unexpected control message".to_string());
        }
        let fd = std::ptr::read_unaligned(libc::CMSG_DATA(header).cast::<RawFd>());
        Ok(Some(OwnedFd::from_raw_fd(fd)))
    }
}

/// Room for one `SCM_RIGHTS` control message, aligned for `cmsghdr`.
#[repr(C, align(8))]
struct ControlBuffer([u8; 64]);

/// Waits up to `limit` for the child to end, then kills and reaps it.
fn wait_child(pid: libc::pid_t, limit: Duration) -> Exit {
    let deadline = Instant::now() + limit;
    loop {
        let mut status = 0;
        // SAFETY: waits for our own child.
        let reaped = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if reaped == pid {
            return if libc::WIFEXITED(status) {
                Exit::Code(libc::WEXITSTATUS(status))
            } else {
                Exit::Signal(libc::WTERMSIG(status))
            };
        }
        if Instant::now() >= deadline {
            // SAFETY: signals and reaps our own child.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
                libc::waitpid(pid, &mut status, 0);
            }
            return Exit::TimedOut;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The child: patches its private memory, makes the set-up calls, installs
/// the filter (when `program` is given), hands over the listener, waits for
/// the go and makes the filtered calls.
///
/// # Safety
///
/// Runs in the child of a multi-threaded process: async-signal-safe calls
/// only. Every pointer it is given stays valid across the fork.
unsafe fn child_main(
    socket: RawFd,
    program: Option<&libc::sock_fprog>,
    steps: &[Step],
    patches: &[Patch],
    results: *mut i64,
) -> ! {
    unsafe {
        for patch in patches {
            std::ptr::copy_nonoverlapping(patch.source, patch.destination, patch.len);
        }
        for (index, step) in steps.iter().enumerate() {
            if !step.filtered {
                results.add(index).write(perform(step, results));
            }
        }
        match program {
            Some(program) => {
                if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                    libc::_exit(EXIT_SETUP);
                }
                let listener = libc::syscall(
                    libc::SYS_seccomp,
                    SECCOMP_SET_MODE_FILTER,
                    SECCOMP_FILTER_FLAG_NEW_LISTENER,
                    program as *const libc::sock_fprog,
                );
                if listener < 0 {
                    libc::_exit(EXIT_SETUP + 1);
                }
                let listener = listener as RawFd;
                if send_listener(socket, listener) != 0 {
                    libc::_exit(EXIT_SETUP + 2);
                }
                libc::close(listener);
            }
            None => {
                if libc::write(socket, b"u".as_ptr().cast(), 1) != 1 {
                    libc::_exit(EXIT_SETUP + 2);
                }
            }
        }
        let mut go = 0u8;
        if libc::read(socket, (&raw mut go).cast::<c_void>(), 1) != 1 {
            libc::_exit(EXIT_SETUP + 3);
        }
        for (index, step) in steps.iter().enumerate() {
            if step.filtered {
                results.add(index).write(perform(step, results));
            }
        }
        libc::_exit(0)
    }
}

/// Makes one call and returns its value, or `-errno`.
///
/// # Safety
///
/// Async-signal-safe; `results` points at the workload's result slots.
unsafe fn perform(step: &Step, results: *const i64) -> i64 {
    let mut values = [0 as libc::c_long; 6];
    for (value, arg) in values.iter_mut().zip(step.args.iter()) {
        *value = match *arg {
            Arg::Value(value) => value,
            // SAFETY: an earlier step's slot of this workload.
            Arg::Result(index) => (unsafe { results.add(index).read() }) as libc::c_long,
        };
    }
    // SAFETY: the workload's own call; its pointers point into memory the
    // child owns.
    let returned = unsafe {
        libc::syscall(
            step.nr, values[0], values[1], values[2], values[3], values[4], values[5],
        )
    };
    if returned < 0 {
        // SAFETY: reading this thread's errno.
        -i64::from(unsafe { *libc::__errno_location() })
    } else {
        returned as i64
    }
}

/// Sends `listener` over `socket` (`SCM_RIGHTS`) with one data byte.
///
/// # Safety
///
/// Async-signal-safe.
unsafe fn send_listener(socket: RawFd, listener: RawFd) -> i32 {
    unsafe {
        let mut byte = b'L';
        let mut iov = libc::iovec {
            iov_base: (&raw mut byte).cast(),
            iov_len: 1,
        };
        let mut control = ControlBuffer([0; 64]);
        let mut message: libc::msghdr = std::mem::zeroed();
        message.msg_iov = &mut iov;
        message.msg_iovlen = 1;
        message.msg_control = control.0.as_mut_ptr().cast();
        message.msg_controllen = libc::CMSG_SPACE(4) as _;
        let header = libc::CMSG_FIRSTHDR(&message);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(4) as _;
        std::ptr::write_unaligned(libc::CMSG_DATA(header).cast::<RawFd>(), listener);
        if libc::sendmsg(socket, &message, 0) == 1 {
            0
        } else {
            -1
        }
    }
}

/// A fixture directory and the canonical path of each name in it.
pub struct Fixture {
    _directory: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    pub fn new() -> Self {
        let directory = tempfile::tempdir().expect("create a temporary directory");
        let root = directory.path().canonicalize().expect("canonicalize the fixture");
        Self {
            _directory: directory,
            root,
        }
    }

    /// The canonical path of `name` in the fixture.
    pub fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// Writes `contents` to `name` (creating directories on the way) and
    /// returns its path.
    pub fn file(&self, name: &str, contents: &[u8]) -> PathBuf {
        let path = self.path(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create the fixture's directories");
        }
        std::fs::write(&path, contents).expect("write a fixture file");
        path
    }

    /// Creates directory `name` and returns its path.
    pub fn dir(&self, name: &str) -> PathBuf {
        let path = self.path(name);
        std::fs::create_dir_all(&path).expect("create a fixture directory");
        path
    }
}

impl Default for Fixture {
    fn default() -> Self {
        Self::new()
    }
}

/// `O_RDONLY | O_CLOEXEC` as a call argument.
pub fn read_only() -> Arg {
    v(libc::O_RDONLY | libc::O_CLOEXEC)
}

/// `O_PATH | O_CLOEXEC` (plus `extra`) as a call argument.
pub fn o_path(extra: libc::c_int) -> Arg {
    v(libc::O_PATH | libc::O_CLOEXEC | extra)
}

/// `AT_FDCWD` as a call argument.
pub fn at_fdcwd() -> Arg {
    v(libc::AT_FDCWD)
}
