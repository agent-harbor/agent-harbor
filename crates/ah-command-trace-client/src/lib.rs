// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! High-level client for interacting with the command trace server.
//!
//! This crate wraps the low-level SSZ-based RPC protocol exposed by the
//! command trace server and provides a convenient API for other components
//! (such as the interpose shim) to establish a handshake and issue requests.

pub mod io_trait;

use ah_command_trace_proto::{
    CommandChunk, CommandEnd, CommandStart, ExecCheckEnvironmentRequest, ExecCheckRequest,
    ExecCheckResponse, FileWrite, HandshakeMessage, ReportsEnd, Request, Response, decode_ssz,
    encode_ssz,
};
use anyhow::{Context, Result, anyhow};
use io_trait::{SocketHandle, SocketIO};
use std::path::Path;
use std::time::Duration;

/// Socket send buffer every client asks for unless
/// [`ClientConfigBuilder::send_buffer_bytes`] says otherwise.
///
/// A `CommandStart` carries the traced process's whole environment -- about
/// 190 KB in a Nix development shell -- plus its argv and working directory.
/// A send buffer that does not hold the frame turns one message into dozens of
/// partial writes that each wait for the recorder.
///
/// This is **insurance against a stalled or oversubscribed recorder, not a
/// saving on every exec** (issue #701). A traced process start costs about
/// 2 ms at the median (p90 12-16 ms); the earlier figures of 0.3-0.5 s and
/// then 130 ms per exec were withdrawn as artifacts of a swap-thrashing host,
/// and the environment-proportional context switches they were read from
/// appear identically with no shim loaded at all -- they are the kernel's own
/// cost of exec'ing with a 187 KB environment. What the buffer does bound is
/// the bad case: measured on macOS, a 187 KB send against a receiver stalled
/// 3 s blocks for the whole 3050 ms at the 8 KiB default and for 0.1 ms at
/// 1 MiB, because on a unix socket it is the *sender's* buffer that bounds a
/// write.
///
/// 1 MiB holds an environment several times the one measured, and stays well
/// under `kern.ipc.maxsockbuf` (8 MiB on macOS 15.5), the ceiling a larger
/// request is clamped to.
///
/// That the **shim's** own connection really gets this is pinned down from
/// the shim's side by
/// `crates/ah-command-trace-shim/tests/trace_connection_send_buffer.rs`,
/// which reads `SO_SNDBUF` off the real socket (1048576 bytes observed,
/// against a macOS default of 8192) and watches a full-environment start
/// against a stalled recorder.
pub const DEFAULT_SEND_BUFFER_BYTES: usize = 1 << 20;

/// Configuration describing how a client should identify itself to the server.
#[derive(Clone, Debug)]
pub struct ClientConfig {
    handshake_version: String,
    #[allow(dead_code)] // Reserved for future handshake extensions
    shim_name: String,
    #[allow(dead_code)] // Reserved for future handshake extensions
    crate_version: String,
    #[allow(dead_code)] // Reserved for future handshake extensions
    features: Vec<String>,
    process: ProcessConfig,
    read_timeout: Option<Duration>,
    write_timeout: Option<Duration>,
    #[cfg_attr(not(unix), allow(dead_code))] // Read on Unix only
    descriptor_floor: Option<i32>,
    send_buffer_bytes: Option<usize>,
}

impl ClientConfig {
    /// Start building configuration for a client.
    pub fn builder(
        shim_name: impl Into<String>,
        crate_version: impl Into<String>,
    ) -> ClientConfigBuilder {
        ClientConfigBuilder {
            handshake_version: Some("1.0".to_string()),
            shim_name: Some(shim_name.into()),
            crate_version: Some(crate_version.into()),
            features: Vec::new(),
            process: None,
            read_timeout: None,
            write_timeout: None,
            descriptor_floor: None,
            send_buffer_bytes: Some(DEFAULT_SEND_BUFFER_BYTES),
        }
    }
}

/// Builder for [`ClientConfig`].
pub struct ClientConfigBuilder {
    send_buffer_bytes: Option<usize>,
    handshake_version: Option<String>,
    shim_name: Option<String>,
    crate_version: Option<String>,
    features: Vec<String>,
    process: Option<ProcessConfig>,
    read_timeout: Option<Duration>,
    write_timeout: Option<Duration>,
    descriptor_floor: Option<i32>,
}

impl ClientConfigBuilder {
    /// Override the handshake protocol version (defaults to `1.0`).
    pub fn handshake_version(mut self, version: impl Into<String>) -> Self {
        self.handshake_version = Some(version.into());
        self
    }

    /// Add a single feature string advertised in the handshake.
    pub fn feature(mut self, feature: impl Into<String>) -> Self {
        self.features.push(feature.into());
        self
    }

    /// Replace the feature list with the provided entries.
    pub fn features<I, S>(mut self, features: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.features = features.into_iter().map(Into::into).collect();
        self
    }

    /// Provide explicit process metadata used during the handshake.
    pub fn process(mut self, process: ProcessConfig) -> Self {
        self.process = Some(process);
        self
    }

    /// Set the read timeout applied to the underlying socket.
    pub fn read_timeout(mut self, timeout: Duration) -> Self {
        self.read_timeout = Some(timeout);
        self
    }

    /// Set the write timeout applied to the underlying socket. The connect
    /// itself waits no longer than this either.
    pub fn write_timeout(mut self, timeout: Duration) -> Self {
        self.write_timeout = Some(timeout);
        self
    }

    /// Move the connection to the lowest free descriptor at or above `floor`
    /// (`F_DUPFD_CLOEXEC`) once it is open. Unix only.
    ///
    /// For a client living inside another program (the shim): a program
    /// that assumes the descriptors above stderr are its own (`exec 3>file`,
    /// a socket opened right after `closefrom(3)`) then rarely lands on the
    /// connection. When no descriptor at or above `floor` is available (a low
    /// `RLIMIT_NOFILE`), the connection stays where it was opened. Ownership
    /// does not depend on this: see [`CommandTraceClient::owns_connection`].
    pub fn descriptor_floor(mut self, floor: i32) -> Self {
        self.descriptor_floor = Some(floor);
        self
    }

    /// Ask for `bytes` of socket send buffer once the connection is open,
    /// instead of [`DEFAULT_SEND_BUFFER_BYTES`]. `None` keeps whatever the
    /// platform gives, and with it the partial writes the default avoids.
    pub fn send_buffer_bytes(mut self, bytes: Option<usize>) -> Self {
        self.send_buffer_bytes = bytes;
        self
    }

    /// Finalise the configuration.
    pub fn build(self) -> Result<ClientConfig> {
        let handshake_version =
            self.handshake_version.ok_or_else(|| anyhow!("handshake version missing"))?;
        let shim_name = self.shim_name.ok_or_else(|| anyhow!("shim name missing"))?;
        let crate_version = self.crate_version.ok_or_else(|| anyhow!("crate version missing"))?;

        let process = match self.process {
            Some(process) => process,
            None => ProcessConfig::current_process()
                .context("failed to gather current process metadata")?,
        };

        Ok(ClientConfig {
            handshake_version,
            shim_name,
            crate_version,
            features: self.features,
            process,
            read_timeout: self.read_timeout,
            write_timeout: self.write_timeout,
            descriptor_floor: self.descriptor_floor,
            send_buffer_bytes: self.send_buffer_bytes,
        })
    }
}

/// Process metadata used during handshake.
#[derive(Clone, Debug)]
pub struct ProcessConfig {
    pub pid: u32,
    pub ppid: u32,
    pub uid: u32,
    pub gid: u32,
    pub exe_path: String,
    pub exe_name: String,
}

impl ProcessConfig {
    pub fn new(
        pid: u32,
        ppid: u32,
        uid: u32,
        gid: u32,
        exe_path: impl Into<String>,
        exe_name: impl Into<String>,
    ) -> Self {
        Self {
            pid,
            ppid,
            uid,
            gid,
            exe_path: exe_path.into(),
            exe_name: exe_name.into(),
        }
    }

    pub fn current_process() -> Result<Self> {
        let pid = std::process::id();
        #[cfg(unix)]
        let ppid = unsafe { libc::getppid() as u32 };
        #[cfg(not(unix))]
        let ppid = 0;
        #[cfg(unix)]
        let uid = unsafe { libc::geteuid() as u32 };
        #[cfg(not(unix))]
        let uid = 0;
        #[cfg(unix)]
        let gid = unsafe { libc::getegid() as u32 };
        #[cfg(not(unix))]
        let gid = 0;

        let exe_path =
            std::env::current_exe().context("failed to resolve current executable path")?;

        let exe_name = exe_path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| anyhow!("current executable name not valid UTF-8"))?
            .to_string();

        Ok(Self {
            pid,
            ppid,
            uid,
            gid,
            exe_path: exe_path.display().to_string(),
            exe_name,
        })
    }
}

/// Handshake connection to the command trace server.
///
/// The connection is a raw descriptor, and inside the shim it lives in a
/// program that may close it behind the client's back (`closefrom`,
/// `close_range`, a raw syscall, a `dup2` over it) and reuse the number for
/// its own file or socket. The client therefore never trusts the number
/// alone: it remembers what the descriptor named when it was opened and
/// checks that before every write, read and close. Once the check fails the
/// client is *detached*: it never touches the descriptor again, every send
/// fails, and dropping it closes nothing.
/// @spec specs/Command-Execution-Tracing.md § "2. Fail-Open Connection Strategy"
pub struct CommandTraceClient<IO: SocketIO> {
    fd: SocketHandle,
    /// What `fd` named at connect time; `None` where that cannot be learned
    /// (Windows), in which case the descriptor is trusted as before.
    identity: Option<DescriptorIdentity>,
    detached: bool,
    io: IO,
}

/// The kernel object a descriptor refers to: `(st_dev, st_ino)` from
/// `fstat(2)`. Every socket has its own inode on the socket filesystem, so a
/// reused descriptor number names a different identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(unix), allow(dead_code))] // Never constructed off Unix
struct DescriptorIdentity {
    dev: u64,
    ino: u64,
}

#[cfg(unix)]
// `dev_t` and `ino_t` differ by platform (`st_dev` is `i32` on macOS, `u64`
// on 64-bit Linux), so the `as u64` casts below are needed on some targets
// and redundant on others.
#[allow(clippy::unnecessary_cast)]
fn descriptor_identity(fd: SocketHandle) -> Option<DescriptorIdentity> {
    // SAFETY: fstat writes into a zeroed, correctly sized stat buffer; an
    // fd that is not open returns EBADF.
    unsafe {
        let mut stat: libc::stat = std::mem::zeroed();
        if libc::fstat(fd, &mut stat) != 0 {
            return None;
        }
        Some(DescriptorIdentity {
            dev: stat.st_dev as u64,
            ino: stat.st_ino as u64,
        })
    }
}

#[cfg(not(unix))]
fn descriptor_identity(_fd: SocketHandle) -> Option<DescriptorIdentity> {
    None
}

/// Move `fd` to the lowest free descriptor at or above `floor`, closing the
/// original. Keeps `fd` when it is already there or no such descriptor is
/// free.
#[cfg(unix)]
fn relocate_descriptor<IO: SocketIO>(io: &IO, fd: SocketHandle, floor: i32) -> SocketHandle {
    if fd >= floor {
        return fd;
    }
    // SAFETY: duplicates a descriptor this client just opened.
    let moved = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, floor) };
    if moved < 0 {
        return fd;
    }
    let _ = io.close(fd);
    moved
}

impl<IO: SocketIO> CommandTraceClient<IO> {
    /// Establish a handshake and return a ready-to-use client.
    pub fn connect(socket_path: &Path, config: &ClientConfig, io: IO) -> Result<Self> {
        let socket_display = socket_path.display();
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut fd = io
            .connect_within(socket_path, config.write_timeout)
            .with_context(|| format!("failed to connect to {}", socket_display))?;
        #[cfg(unix)]
        if let Some(floor) = config.descriptor_floor {
            fd = relocate_descriptor(&io, fd, floor);
        }
        // Owned from here on, so every error below closes the connection.
        let client = Self {
            fd,
            identity: descriptor_identity(fd),
            detached: false,
            io,
        };

        if let Some(timeout) = config.read_timeout {
            client
                .io
                .set_read_timeout(fd, timeout)
                .with_context(|| format!("failed to set read timeout on {}", socket_display))?;
        }
        if let Some(timeout) = config.write_timeout {
            client
                .io
                .set_write_timeout(fd, timeout)
                .with_context(|| format!("failed to set write timeout on {}", socket_display))?;
        }

        // Asked for before anything is sent, and fail-open: a kernel that
        // refuses the size leaves a usable connection, with the partial
        // writes this is here to avoid.
        if let Some(bytes) = config.send_buffer_bytes {
            let _ = client.io.set_send_buffer(fd, bytes);
        }

        let handshake = build_handshake(config)?;
        client
            .io
            .write_all(fd, &frame(&encode_ssz(&handshake)))
            .with_context(|| format!("failed to send handshake to {}", socket_display))?;

        // Read response (length + SSZ message)
        let mut len_buf = [0u8; 4];
        client.io.read_exact(fd, &mut len_buf).with_context(|| {
            format!(
                "failed to read handshake acknowledgement from {}",
                socket_display
            )
        })?;
        let response_len = u32::from_le_bytes(len_buf) as usize;

        let mut response_buf = vec![0u8; response_len];
        client.io.read_exact(fd, &mut response_buf).with_context(|| {
            format!(
                "failed to read handshake response payload from {}",
                socket_display
            )
        })?;

        // Decode SSZ response
        let response_msg: Response = decode_ssz(&response_buf)
            .map_err(|e| anyhow!("Failed to decode SSZ response: {:?}", e))?;

        match response_msg {
            Response::Handshake(response) => {
                if !response.success {
                    return Err(anyhow!("Handshake failed"));
                }
            }
            other => {
                return Err(anyhow!(
                    "unexpected response to handshake: {:?}",
                    std::mem::discriminant(&other)
                ));
            }
        }

        Ok(client)
    }

    /// The raw descriptor this client was opened on. It names the connection
    /// only while [`owns_connection`](Self::owns_connection) holds.
    pub fn raw_handle(&self) -> SocketHandle {
        self.fd
    }

    /// Whether the descriptor still names the connection this client opened.
    ///
    /// `false` once the program closed it or put something else at its
    /// number; the client is then detached for good (see the type's docs).
    pub fn owns_connection(&mut self) -> bool {
        self.owns_connection_identified_by(|fd| {
            descriptor_identity(fd).map(|identity| (identity.dev, identity.ino))
        })
    }

    /// [`owns_connection`](Self::owns_connection), with the descriptor's
    /// `(st_dev, st_ino)` learned by `identify` (`None` when it is not open)
    /// instead of by `libc::fstat`. For a caller that must not reach the
    /// `fstat` symbol: the command-trace shim's signal-context path, where
    /// another library's `fstat` hook may take a lock the interrupted code
    /// holds, issues the system call itself.
    pub fn owns_connection_identified_by(
        &mut self,
        identify: impl FnOnce(SocketHandle) -> Option<(u64, u64)>,
    ) -> bool {
        if self.detached {
            return false;
        }
        if let Some(identity) = self.identity {
            if identify(self.fd) != Some((identity.dev, identity.ino)) {
                self.detached = true;
                return false;
            }
        }
        true
    }

    /// The descriptor, if it is still this client's to use.
    fn owned_fd(&mut self) -> Result<SocketHandle> {
        if self.owns_connection() {
            Ok(self.fd)
        } else {
            // `{:?}`, not `{}`: `SocketHandle` is a raw `c_void` pointer on
            // Windows, which has no `Display`. A unix descriptor (`i32`)
            // prints the same either way.
            Err(anyhow!(
                "the command trace connection's descriptor {:?} was closed or reused by the program",
                self.fd
            ))
        }
    }

    /// Send a raw request and expect no response (one-way message).
    pub fn send_request(&mut self, request: Request) -> Result<()> {
        let framed = frame(&encode_ssz(&request));

        let fd = self.owned_fd()?;
        self.io.write_all(fd, &framed).context("failed to send command trace request")?;

        Ok(())
    }

    /// Send a request and read the one response it expects.
    ///
    /// Unlike [`send_request`](Self::send_request) this blocks until the
    /// server answers, bounded by the socket's read timeout
    /// ([`ClientConfigBuilder::read_timeout`]). Every error — a short write, a
    /// timeout, a closed connection, an unexpected variant — is returned, so a
    /// caller that must fail closed can.
    pub fn request_response(&mut self, request: Request) -> Result<Response> {
        let framed = frame(&encode_ssz(&request));
        let fd = self.owned_fd()?;
        self.io.write_all(fd, &framed).context("failed to send command trace request")?;

        // Checked again before reading: a read from a descriptor the program
        // now owns would consume its bytes, and could block on them.
        let fd = self.owned_fd()?;
        let mut len_buf = [0u8; 4];
        self.io
            .read_exact(fd, &mut len_buf)
            .context("failed to read the response length")?;
        let response_len = u32::from_le_bytes(len_buf) as usize;
        let mut response_buf = vec![0u8; response_len];
        self.io
            .read_exact(fd, &mut response_buf)
            .context("failed to read the response payload")?;
        decode_ssz(&response_buf).map_err(|e| anyhow!("failed to decode SSZ response: {:?}", e))
    }

    /// Ask the exec-time veto whether this already-expanded command may run.
    ///
    /// The caller is inside an exec hook and must **not** exec on an error:
    /// an `Err` here means no verdict arrived, which the shim treats as a
    /// denial. @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
    pub fn exec_check(&mut self, request: ExecCheckRequest) -> Result<ExecCheckResponse> {
        match self.request_response(Request::ExecCheck(request))? {
            Response::ExecCheck(response) => Ok(response),
            other => Err(anyhow!(
                "unexpected response to an exec check: {:?}",
                std::mem::discriminant(&other)
            )),
        }
    }

    /// [`Self::exec_check`] with the values of the exec's environment the
    /// check needs. A server older than this request cannot decode it and
    /// gives no verdict, which the caller treats as a denial.
    pub fn exec_check_with_environment(
        &mut self,
        request: ExecCheckEnvironmentRequest,
    ) -> Result<ExecCheckResponse> {
        match self.request_response(Request::ExecCheckWithEnvironment(request))? {
            Response::ExecCheck(response) => Ok(response),
            other => Err(anyhow!(
                "unexpected response to an exec check: {:?}",
                std::mem::discriminant(&other)
            )),
        }
    }

    /// Send a CommandStart notification.
    pub fn send_command_start(&mut self, command_start: CommandStart) -> Result<()> {
        self.send_request(Request::CommandStart(command_start))
    }

    /// Send a CommandChunk notification.
    pub fn send_command_chunk(&mut self, command_chunk: CommandChunk) -> Result<()> {
        self.send_request(Request::CommandChunk(command_chunk))
    }

    /// Send a CommandEnd notification.
    ///
    /// This notifies the server that a command has completed execution,
    /// either with an exit code or due to a signal.
    pub fn send_command_end(&mut self, command_end: CommandEnd) -> Result<()> {
        self.send_request(Request::CommandEnd(command_end))
    }

    /// Send the last notification of a process whose shim goes silent.
    pub fn send_reports_end(&mut self, reports_end: ReportsEnd) -> Result<()> {
        self.send_request(Request::ReportsEnd(reports_end))
    }

    /// Send a FileWrite notification.
    ///
    /// This notifies the server that a file write operation was intercepted
    /// by the shim. Used for tracking file modifications made by commands.
    pub fn send_file_write(&mut self, file_write: FileWrite) -> Result<()> {
        self.send_request(Request::FileWrite(file_write))
    }
}

impl<IO: SocketIO> Drop for CommandTraceClient<IO> {
    fn drop(&mut self) {
        // A detached descriptor may by now be one the program owns.
        if self.owns_connection() {
            let _ = self.io.close(self.fd);
        }
    }
}

/// Type alias for standard client using normal I/O
pub type StandardClient = CommandTraceClient<io_trait::StandardIO>;

/// The error the client's operations return.
pub use anyhow::Error;

/// Whether an operation failed because the recorder did nothing for as long
/// as the client's timeout allows, and not because it is gone.
pub fn recorder_timed_out(error: &Error) -> bool {
    error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<std::io::Error>())
        .any(io_trait::is_timeout)
}

/// A length-prefixed frame: the little-endian u32 length of `payload`
/// followed by `payload`, in one buffer.
///
/// One buffer so the frame is one `write_all`. Written as a prefix and a body
/// it is two syscalls, and on a socket whose buffer the body does not fit the
/// prefix waits for the recorder on its own (issue #701).
fn frame(payload: &[u8]) -> Vec<u8> {
    let mut framed = Vec::with_capacity(std::mem::size_of::<u32>() + payload.len());
    framed.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    framed.extend_from_slice(payload);
    framed
}

fn build_handshake(config: &ClientConfig) -> Result<Request> {
    Ok(Request::Handshake(HandshakeMessage {
        version: config.handshake_version.as_bytes().to_vec(),
        pid: config.process.pid,
        platform: std::env::consts::OS.as_bytes().to_vec(),
    }))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use ah_command_trace_proto::HandshakeResponse;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, Mutex};

    /// A recorder on a socket private to this test process that answers one
    /// handshake, waits `read_delay`, then reads until EOF and returns how
    /// many bytes followed the handshake.
    ///
    /// The delay stands for a recorder busy elsewhere, which is the state a
    /// traced process start must not have to wait out.
    fn recorder_delaying(
        name: &str,
        read_delay: Duration,
    ) -> (std::path::PathBuf, std::thread::JoinHandle<usize>) {
        let socket =
            std::env::temp_dir().join(format!("ah-ctc-{}-{name}.sock", std::process::id()));
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).expect("bind");
        let path = socket.clone();
        let thread = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let _ = std::fs::remove_file(&path);
            let mut len = [0u8; 4];
            stream.read_exact(&mut len).expect("handshake length");
            let mut body = vec![0u8; u32::from_le_bytes(len) as usize];
            stream.read_exact(&mut body).expect("handshake body");
            let ack = encode_ssz(&Response::Handshake(HandshakeResponse {
                success: true,
                error_message: None,
            }));
            stream.write_all(&(ack.len() as u32).to_le_bytes()).expect("ack length");
            stream.write_all(&ack).expect("ack body");
            std::thread::sleep(read_delay);
            let mut rest = Vec::new();
            let _ = stream.read_to_end(&mut rest);
            rest.len()
        });
        (socket, thread)
    }

    /// A recorder that reads as soon as the handshake is answered.
    fn one_shot_recorder(name: &str) -> (std::path::PathBuf, std::thread::JoinHandle<usize>) {
        recorder_delaying(name, Duration::ZERO)
    }

    /// A `CommandStart` whose environment is about `env_bytes` long, as a
    /// traced process in a development shell has (about 190 KB there).
    fn command_start_with_env(env_bytes: usize) -> CommandStart {
        let entry = vec![b'v'; 1024];
        let env = vec![entry; env_bytes / 1024];
        CommandStart {
            command_id: 1,
            pid: 1,
            ppid: 1,
            cwd: b"/".to_vec(),
            executable: b"/bin/true".to_vec(),
            args: vec![b"true".to_vec()],
            env,
            start_time_ns: 0,
        }
    }

    fn config() -> ClientConfig {
        ClientConfig::builder("test", "0")
            .descriptor_floor(500)
            .build()
            .expect("config")
    }

    fn end() -> CommandEnd {
        CommandEnd {
            command_id: 1,
            exit_code: 0,
            signal: 0,
            end_time_ns: 0,
        }
    }

    /// The connection moves to the floor, and a descriptor the program put
    /// at its number is neither written to nor closed by the client.
    ///
    /// @spec specs/Command-Execution-Tracing.md
    #[test]
    fn a_reused_descriptor_is_never_written_or_closed() {
        let (socket, recorder) = one_shot_recorder("reused");
        let mut client =
            CommandTraceClient::connect(&socket, &config(), io_trait::StandardIO).expect("connect");
        let fd = client.raw_handle();
        // SAFETY: getrlimit into a zeroed rlimit.
        let open_limit = unsafe {
            let mut limit: libc::rlimit = std::mem::zeroed();
            libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit);
            limit.rlim_cur
        };
        if open_limit > 500 {
            assert!(
                fd >= 500,
                "the connection was not moved to the floor: fd {fd}"
            );
        }
        assert!(client.owns_connection());

        // The program closes the connection and puts a pipe at its number.
        let mut pipe = [0; 2];
        // SAFETY: plain descriptor operations on descriptors this test owns.
        unsafe {
            assert_eq!(libc::pipe(pipe.as_mut_ptr()), 0);
            assert_eq!(libc::dup2(pipe[1], fd), fd);
            libc::close(pipe[1]);
        }

        assert!(!client.owns_connection());
        assert!(client.send_command_end(end()).is_err());
        drop(client);

        // SAFETY: as above.
        unsafe {
            assert_ne!(
                libc::fcntl(fd, libc::F_GETFD),
                -1,
                "the client closed a descriptor it no longer owned"
            );
            libc::close(fd);
            let mut buf = [0u8; 16];
            let n = libc::read(pipe[0], buf.as_mut_ptr() as *mut libc::c_void, buf.len());
            assert_eq!(n, 0, "the client wrote {n} bytes into the program's pipe");
            libc::close(pipe[0]);
        }
        assert_eq!(recorder.join().expect("recorder"), 0);
    }

    /// While the descriptor is the client's own, sends reach the recorder.
    #[test]
    fn an_owned_descriptor_carries_requests() {
        let (socket, recorder) = one_shot_recorder("owned");
        let mut client =
            CommandTraceClient::connect(&socket, &config(), io_trait::StandardIO).expect("connect");
        client.send_command_end(end()).expect("send");
        drop(client);
        assert!(recorder.join().expect("recorder") > 0);
    }

    /// A `CommandStart` carrying a development shell's environment does not
    /// wait for the recorder to read it.
    ///
    /// The connection asks for a send buffer that holds the frame
    /// ([`DEFAULT_SEND_BUFFER_BYTES`]). Without it macOS gives the socket
    /// 8 KiB and the send becomes dozens of partial writes that each wait for
    /// the recorder to drain the one before.
    ///
    /// What that costs is the **stalled-recorder case, not every exec**
    /// (issue #701): a traced process start costs about 2 ms at the median,
    /// and the earlier 130 ms per exec was withdrawn as a measurement artifact
    /// of a swap-thrashing host. Against a recorder that is busy elsewhere,
    /// though, the whole of its delay lands on the traced process, which is
    /// what this case measures with `READ_DELAY`.
    ///
    /// This drives a test double, so it covers the client and says nothing
    /// about the shim's own call sites; those are covered by
    /// `crates/ah-command-trace-shim/tests/trace_connection_send_buffer.rs`.
    #[test]
    fn a_large_command_start_does_not_wait_for_the_recorder() {
        const READ_DELAY: Duration = Duration::from_secs(2);
        const ENV_BYTES: usize = 192 * 1024;
        let (socket, recorder) = recorder_delaying("large-start", READ_DELAY);
        let mut client =
            CommandTraceClient::connect(&socket, &config(), io_trait::StandardIO).expect("connect");

        let began = std::time::Instant::now();
        client.send_command_start(command_start_with_env(ENV_BYTES)).expect("send");
        let waited = began.elapsed();
        drop(client);

        let received = recorder.join().expect("recorder");
        assert!(
            received >= ENV_BYTES,
            "the recorder received {received} bytes of a {ENV_BYTES} byte environment"
        );
        assert!(
            waited < READ_DELAY / 4,
            "the send waited {waited:?} for a recorder that read after {READ_DELAY:?}: \
             the connection is not getting a send buffer that holds the frame"
        );
    }

    /// Records what the client writes, and answers the handshake from memory.
    ///
    /// `connect` hands out one end of a real socketpair, because the client
    /// fstats the descriptor to learn the connection's identity.
    struct RecordingIO {
        writes: Arc<Mutex<Vec<Vec<u8>>>>,
        send_buffer_asked: Arc<Mutex<Option<usize>>>,
        reads: Mutex<std::io::Cursor<Vec<u8>>>,
        peer: Mutex<Option<SocketHandle>>,
    }

    impl RecordingIO {
        fn new() -> Self {
            let ack = frame(&encode_ssz(&Response::Handshake(HandshakeResponse {
                success: true,
                error_message: None,
            })));
            Self {
                writes: Arc::new(Mutex::new(Vec::new())),
                send_buffer_asked: Arc::new(Mutex::new(None)),
                reads: Mutex::new(std::io::Cursor::new(ack)),
                peer: Mutex::new(None),
            }
        }
    }

    impl Drop for RecordingIO {
        fn drop(&mut self) {
            if let Some(fd) = self.peer.lock().expect("peer").take() {
                // SAFETY: a descriptor this double opened and still owns.
                unsafe { libc::close(fd) };
            }
        }
    }

    impl SocketIO for RecordingIO {
        fn connect(&self, _path: &Path) -> std::io::Result<SocketHandle> {
            let mut pair = [0; 2];
            // SAFETY: socketpair fills two descriptors into a sized array.
            let made =
                unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, pair.as_mut_ptr()) };
            if made != 0 {
                return Err(std::io::Error::last_os_error());
            }
            *self.peer.lock().expect("peer") = Some(pair[1]);
            Ok(pair[0])
        }

        fn write_all(&self, _fd: SocketHandle, buf: &[u8]) -> std::io::Result<()> {
            self.writes.lock().expect("writes").push(buf.to_vec());
            Ok(())
        }

        fn read_exact(&self, _fd: SocketHandle, buf: &mut [u8]) -> std::io::Result<()> {
            Read::read_exact(&mut *self.reads.lock().expect("reads"), buf)
        }

        fn close(&self, fd: SocketHandle) -> std::io::Result<()> {
            // SAFETY: a descriptor handed out by this double.
            unsafe { libc::close(fd) };
            Ok(())
        }

        fn set_read_timeout(&self, _fd: SocketHandle, _t: Duration) -> std::io::Result<()> {
            Ok(())
        }

        fn set_write_timeout(&self, _fd: SocketHandle, _t: Duration) -> std::io::Result<()> {
            Ok(())
        }

        fn set_send_buffer(&self, _fd: SocketHandle, bytes: usize) -> std::io::Result<()> {
            *self.send_buffer_asked.lock().expect("asked") = Some(bytes);
            Ok(())
        }
    }

    /// Every message leaves as one write whose first four bytes are the
    /// length of the rest, and the connection asks for the send buffer that
    /// makes a large one fit.
    #[test]
    fn a_message_is_written_as_one_frame() {
        let io = RecordingIO::new();
        let writes = Arc::clone(&io.writes);
        let asked = Arc::clone(&io.send_buffer_asked);
        // No descriptor floor: this test is about the frames, and relocating
        // the socketpair end would say nothing about them.
        let config = ClientConfig::builder("test", "0").build().expect("config");

        let mut client =
            CommandTraceClient::connect(Path::new("/unused-by-the-double"), &config, io)
                .expect("connect");
        client.send_command_start(command_start_with_env(192 * 1024)).expect("send");
        drop(client);

        assert_eq!(
            *asked.lock().expect("asked"),
            Some(DEFAULT_SEND_BUFFER_BYTES),
            "the connection did not ask for a send buffer"
        );
        let writes = writes.lock().expect("writes");
        assert_eq!(
            writes.len(),
            2,
            "expected one write for the handshake and one for the CommandStart, got {}",
            writes.len()
        );
        for (which, write) in ["handshake", "CommandStart"].iter().zip(writes.iter()) {
            let (prefix, body) = write.split_at(std::mem::size_of::<u32>());
            let declared = u32::from_le_bytes(prefix.try_into().expect("prefix")) as usize;
            assert_eq!(
                declared,
                body.len(),
                "the {which} frame declares {declared} bytes and carries {}",
                body.len()
            );
        }
    }
}
