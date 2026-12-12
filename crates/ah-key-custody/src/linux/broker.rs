// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Linux custodian: a Unix-socket broker that holds a [`ReadKey`] and
//! serves only pinned Agent Harbor executables (see [`super::policy`]).
//!
//! **Production shape.** The broker runs as its own system uid, installed by
//! the elevated installer or the NixOS module, and serves one user's
//! processes ([`PeerPolicy::served_uid`]). Reading a client's
//! `/proc/<pid>/exe` and `maps` across uids needs `CAP_SYS_PTRACE`
//! (`PTRACE_MODE_READ_FSCREDS`); [`Broker::bind`] refuses to start a broker
//! that could not inspect its clients rather than refuse every request later.
//! What the separate uid adds over a same-uid broker follows from ordinary
//! Unix permissions and is documented, not measured here (see the spec's
//! per-OS table): the user cannot read the broker's key at rest, signal or
//! replace it, read its environment, or attach to it. The tests run the
//! broker as the same uid as its clients, because creating a system account
//! needs root.
//!
//! **Sender identity.** Each request is judged by the process that wrote it,
//! from the `SCM_CREDENTIALS` and `SCM_PIDFD` the kernel attaches to that
//! message, not by `SO_PEERCRED`, which names whoever called `connect(2)`: a
//! connected socket can be inherited by or passed to another process, and the
//! connecting process can `execve` another program afterwards
//! ([unix(7)](https://man7.org/linux/man-pages/man7/unix.7.html)).

use std::io::{self, Write as _};
use std::os::fd::{AsFd as _, AsRawFd as _, OwnedFd};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use super::policy::{PeerPolicy, decide};
use super::{process, sys, yama_ptrace_scope};
use crate::decision::DecisionService;
use crate::key::ReadKey;
use crate::protocol::{GREETING, MAX_LINE, Refusal, RefusalCode, Request, Response};
use crate::service::CustodyService;

/// Why a broker could not start.
#[derive(Debug, thiserror::Error)]
pub enum BrokerError {
    /// The socket could not be created.
    #[error("cannot listen on {path}: {source}")]
    Listen {
        /// The socket path.
        path: PathBuf,
        /// What failed.
        source: io::Error,
    },
    /// The kernel lacks per-message pidfds (Linux 6.5).
    #[error("the kernel cannot attach a pidfd to each message (SO_PASSPIDFD, Linux 6.5): {0}")]
    NoPerMessagePidfd(io::Error),
    /// The broker runs as another uid than its clients and lacks
    /// `CAP_SYS_PTRACE`, so it could not read their executables.
    #[error(
        "the broker runs as uid {own_uid} and serves uid {served_uid} without CAP_SYS_PTRACE, \
         so it cannot read its clients' /proc/<pid>/exe"
    )]
    CannotInspectPeers {
        /// The broker's effective uid.
        own_uid: u32,
        /// The uid it would serve.
        served_uid: u32,
    },
    /// The capability set could not be read.
    #[error("cannot read the broker's capabilities: {0}")]
    Capabilities(io::Error),
}

/// A broker: a listening socket, a policy and the custody service it hands
/// every verified request to.
pub struct Broker {
    listener: UnixListener,
    path: PathBuf,
    policy: PeerPolicy,
    service: CustodyService,
    /// The decision service (APR-AREQ14), when this broker holds decision
    /// keys.
    decisions: Option<DecisionService>,
}

/// What one exchange ended with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// The response sent (or, when the client was gone, that would have been).
    pub response: Response,
    /// The pid of the process the decision was about, when known.
    pub judged_pid: Option<i32>,
}

impl Broker {
    /// Listen on `path` (mode `socket_mode`) with `policy`, holding `key`. The
    /// broker serves the SDS13 `MAC` served-proof only (a MAC-only
    /// [`CustodyService`]); use [`Broker::bind_service`] to serve budgeted,
    /// masked content queries too. The path must not exist.
    pub fn bind(
        path: &Path,
        socket_mode: u32,
        policy: PeerPolicy,
        key: ReadKey,
    ) -> Result<Self, BrokerError> {
        Self::bind_service(path, socket_mode, policy, CustodyService::mac_only(key))
    }

    /// Listen on `path` (mode `socket_mode`) with `policy`, handing every
    /// verified request to `service` — the full SDS21 custody service that
    /// answers budgeted, masked `SEARCH`/`FETCH`/`DEBUG` queries as well as the
    /// `MAC` served-proof. The path must not exist.
    pub fn bind_service(
        path: &Path,
        socket_mode: u32,
        policy: PeerPolicy,
        service: CustodyService,
    ) -> Result<Self, BrokerError> {
        let own_uid = sys::effective_uid();
        if own_uid != policy.served_uid
            && !sys::has_cap_sys_ptrace().map_err(BrokerError::Capabilities)?
        {
            return Err(BrokerError::CannotInspectPeers {
                own_uid,
                served_uid: policy.served_uid,
            });
        }
        let listen_error = |source| BrokerError::Listen {
            path: path.to_path_buf(),
            source,
        };
        let listener = UnixListener::bind(path).map_err(listen_error)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(socket_mode))
            .map_err(listen_error)?;
        // Set on the listener so an accepted socket has it from the moment
        // the client connected; see the protocol greeting too.
        sys::enable_per_message_credentials(listener.as_raw_fd())
            .map_err(BrokerError::NoPerMessagePidfd)?;
        Ok(Self {
            listener,
            path: path.to_path_buf(),
            policy,
            service,
            decisions: None,
        })
    }

    /// Hold approval front-ends' decision keys too: a verified peer's
    /// `DECISION-*` request goes to `decisions`, with the peer's pid as the
    /// subject polkit authenticates the person for (APR-AREQ14).
    pub fn with_decisions(mut self, decisions: DecisionService) -> Self {
        self.decisions = Some(decisions);
        self
    }

    /// The socket path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Accept one client and greet it.
    pub fn accept(&self) -> io::Result<Connection<'_>> {
        let (stream, _) = self.listener.accept()?;
        // Accepted sockets inherit SO_PASSCRED/SO_PASSPIDFD; setting them
        // again is harmless and keeps this correct if they did not.
        sys::enable_per_message_credentials(stream.as_raw_fd())?;
        let mut connection = Connection {
            broker: self,
            stream,
        };
        connection.write_line(GREETING)?;
        Ok(connection)
    }

    /// Serve clients one after another until `limit` connections were
    /// handled (forever when `None`). Errors of one connection do not stop
    /// the broker.
    pub fn serve(&self, limit: Option<usize>) -> io::Result<Vec<Outcome>> {
        let mut outcomes = Vec::new();
        let mut handled = 0;
        while limit.is_none_or(|limit| handled < limit) {
            handled += 1;
            let Ok(mut connection) = self.accept() else {
                continue;
            };
            while let Ok(Some(outcome)) = connection.serve_one() {
                outcomes.push(outcome);
            }
        }
        Ok(outcomes)
    }

    /// Serve until the process ends, keeping no outcome: the long-running
    /// form `ah server key-custody` uses, where [`Broker::serve`]'s record
    /// of every outcome would grow without bound. Connections are served one
    /// at a time, so a decision signature waiting for the person's polkit
    /// prompt holds the others until it is answered.
    pub fn serve_forever(&self) -> ! {
        loop {
            let Ok(mut connection) = self.accept() else {
                continue;
            };
            while let Ok(Some(_outcome)) = connection.serve_one() {}
        }
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// One accepted client.
pub struct Connection<'a> {
    broker: &'a Broker,
    stream: UnixStream,
}

/// A request line and the identity of the process that wrote it.
struct ReceivedRequest {
    line: Vec<u8>,
    sender: Result<(i32, OwnedFd), Refusal>,
}

impl Connection<'_> {
    /// Read one request, decide, and answer it. `Ok(None)` when the client
    /// closed the connection before a complete request.
    pub fn serve_one(&mut self) -> io::Result<Option<Outcome>> {
        let Some(received) = self.receive_request()? else {
            return Ok(None);
        };
        let (response, judged_pid) = self.respond(received);
        // A client that left meanwhile gets nothing; the outcome still counts.
        let _ = self.write_line(&response.encode());
        Ok(Some(Outcome {
            response,
            judged_pid,
        }))
    }

    fn respond(&self, received: ReceivedRequest) -> (Response, Option<i32>) {
        let (pid, pidfd) = match received.sender {
            Ok(sender) => sender,
            Err(refusal) => return (Response::Refused(refusal), None),
        };
        let Ok(line) = std::str::from_utf8(&received.line) else {
            return (
                Response::Refused(Refusal::new(RefusalCode::Malformed, "not UTF-8")),
                Some(pid),
            );
        };
        let request = match Request::parse(line) {
            Ok(request) => request,
            Err(reason) => {
                return (
                    Response::Refused(Refusal::new(RefusalCode::Malformed, reason)),
                    Some(pid),
                );
            }
        };
        let verdict = process::snapshot(&pidfd)
            .and_then(|peer| decide(&self.broker.policy, &peer, yama_ptrace_scope()));
        // A verified peer's request is answered by the custody service, which
        // masks and budgets it and never returns key bytes; an unverified peer
        // is refused before the request is ever answered.
        // A verified peer's decision request goes to the decision service,
        // with the peer's pid as the subject polkit authenticates the person
        // for (APR-AREQ14); a broker without one refuses it.
        let response = match verdict {
            Ok(()) if crate::decision::is_decision_request(&request) => {
                match &self.broker.decisions {
                    Some(decisions) => decisions.handle(pid, &request),
                    None => crate::decision::no_decision_service(),
                }
            }
            Ok(()) => self.broker.service.handle(&request),
            Err(refusal) => Response::Refused(refusal),
        };
        (response, Some(pid))
    }

    /// Read up to a newline, keeping the identity of the first segment's
    /// sender and refusing a line whose pieces came from different senders.
    fn receive_request(&mut self) -> io::Result<Option<ReceivedRequest>> {
        let mut line = Vec::new();
        let mut sender: Option<Result<(i32, OwnedFd), Refusal>> = None;
        loop {
            let segment = sys::receive_segment(self.stream.as_raw_fd(), MAX_LINE)?;
            if segment.bytes.is_empty() {
                return Ok(None);
            }
            let identity = segment_identity(&segment);
            sender = Some(match (sender, identity) {
                (None, identity) => identity,
                (Some(Ok((first_pid, first_fd))), Ok((pid, _))) if pid == first_pid => {
                    Ok((first_pid, first_fd))
                }
                (Some(Ok(_)), Ok((pid, _))) => Err(Refusal::new(
                    RefusalCode::NoSenderIdentity,
                    format!(
                        "the request arrived in pieces from different senders (also pid {pid})"
                    ),
                )),
                (Some(Err(refusal)), _) | (Some(Ok(_)), Err(refusal)) => Err(refusal),
            });
            line.extend_from_slice(&segment.bytes);
            if let Some(end) = line.iter().position(|byte| *byte == b'\n') {
                let trailing = line.len() - end - 1;
                line.truncate(end);
                let sender = sender.unwrap_or_else(|| unreachable!("set above"));
                // One outstanding request at a time: bytes after the
                // newline would be judged by this sender's identity.
                let sender = if trailing > 0 {
                    Err(Refusal::new(
                        RefusalCode::Malformed,
                        "more than one request in flight",
                    ))
                } else {
                    sender
                };
                return Ok(Some(ReceivedRequest { line, sender }));
            }
            if line.len() >= MAX_LINE {
                return Ok(Some(ReceivedRequest {
                    line: Vec::new(),
                    sender: Err(Refusal::new(
                        RefusalCode::Malformed,
                        "the request line is too long",
                    )),
                }));
            }
        }
    }

    fn write_line(&mut self, line: &str) -> io::Result<()> {
        let mut bytes = Vec::with_capacity(line.len() + 1);
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
        // MSG_NOSIGNAL: a client that left must not kill the broker.
        let mut written = 0;
        while written < bytes.len() {
            // SAFETY: the slice is valid for its length.
            let rc = unsafe {
                libc::send(
                    self.stream.as_raw_fd(),
                    bytes[written..].as_ptr().cast(),
                    bytes.len() - written,
                    libc::MSG_NOSIGNAL,
                )
            };
            if rc < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            written += rc as usize;
        }
        self.stream.flush()
    }
}

/// The sender identity of one received segment.
fn segment_identity(segment: &sys::ReceivedSegment) -> Result<(i32, OwnedFd), Refusal> {
    if segment.control_truncated {
        return Err(Refusal::new(
            RefusalCode::NoSenderIdentity,
            "the kernel truncated the sender identity",
        ));
    }
    let Some(cred) = segment.credentials else {
        return Err(Refusal::new(
            RefusalCode::NoSenderIdentity,
            "the request carries no SCM_CREDENTIALS",
        ));
    };
    match &segment.pidfd {
        Some(Ok(pidfd)) => {
            let pidfd = pidfd.try_clone().map_err(|error| {
                Refusal::new(RefusalCode::InspectionFailed, format!("dup pidfd: {error}"))
            })?;
            // The pidfd is authoritative; the credential pid must agree.
            match sys::pidfd_pid(pidfd.as_fd()) {
                Ok(Some(pid)) if pid == cred.pid => Ok((pid, pidfd)),
                Ok(Some(-1)) => Err(Refusal::new(
                    RefusalCode::PeerExited,
                    "the sender exited before it could be identified",
                )),
                Ok(other) => Err(Refusal::new(
                    RefusalCode::NoSenderIdentity,
                    format!(
                        "the sender's pidfd names pid {other:?}, its credentials pid {}",
                        cred.pid
                    ),
                )),
                Err(error) => Err(Refusal::new(
                    RefusalCode::InspectionFailed,
                    format!("cannot read the sender's pidfd: {error}"),
                )),
            }
        }
        Some(Err(errno)) => Err(if *errno == libc::ESRCH {
            Refusal::new(
                RefusalCode::PeerExited,
                "the sender exited before it could be identified",
            )
        } else {
            Refusal::new(
                RefusalCode::NoSenderIdentity,
                format!("the kernel could not give a pidfd for the sender (errno {errno})"),
            )
        }),
        None => Err(Refusal::new(
            RefusalCode::NoSenderIdentity,
            "the request carries no SCM_PIDFD",
        )),
    }
}

/// A client connection that has read the greeting.
pub struct Client {
    stream: UnixStream,
    reader: io::BufReader<UnixStream>,
}

impl Client {
    /// Connect to the broker at `socket` and read its greeting.
    pub fn connect(socket: &Path) -> io::Result<Self> {
        let stream = UnixStream::connect(socket)?;
        let mut client = Self {
            reader: io::BufReader::new(stream.try_clone()?),
            stream,
        };
        let greeting = client.read_line()?;
        if greeting != GREETING {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the custodian sent no greeting",
            ));
        }
        Ok(client)
    }

    /// Wrap an already-connected socket whose greeting was read (one
    /// inherited across `execve`).
    pub fn from_greeted_stream(stream: UnixStream) -> io::Result<Self> {
        Ok(Self {
            reader: io::BufReader::new(stream.try_clone()?),
            stream,
        })
    }

    /// The socket.
    pub fn stream(&self) -> &UnixStream {
        &self.stream
    }

    /// Send `request` and read the response.
    pub fn request(&mut self, request: &Request) -> io::Result<Response> {
        self.send(request)?;
        self.receive()
    }

    /// Send `request` without waiting for the response.
    pub fn send(&mut self, request: &Request) -> io::Result<()> {
        let mut line = request.encode();
        line.push('\n');
        self.stream.write_all(line.as_bytes())
    }

    /// Read one response.
    pub fn receive(&mut self) -> io::Result<Response> {
        let line = self.read_line()?;
        Response::parse(&line).map_err(|reason| io::Error::new(io::ErrorKind::InvalidData, reason))
    }

    fn read_line(&mut self) -> io::Result<String> {
        use std::io::{BufRead as _, Read as _};
        let mut line = String::new();
        let read = (&mut self.reader).take(MAX_LINE as u64).read_line(&mut line)?;
        if read == 0 || !line.ends_with('\n') {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the custodian closed the connection",
            ));
        }
        line.pop();
        Ok(line)
    }
}
