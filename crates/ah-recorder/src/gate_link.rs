// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The gate link: how the launcher's sudo and egress broker reports each
//! request it parks for a person, and how that request ended, to the session's
//! recorder, which records them as session events
//! (`specs/Sandboxing/Sudo-Broker.md` § Approval transport).
//!
//! The agent runs below the launcher and is the party asking for privilege,
//! so the link must be one it can never use. The recorder serves it once, on a
//! private socket ([`ah_proc_contain::private_socket`]) whose address it hands
//! only its PTY child, and only when that child is a launcher, in
//! [`GATE_LINK_SOCKET_ENV`]. The launcher's `main` connects first thing, while
//! it is the only thread and has started nothing, and removes the variable
//! ([`take_at_process_start`]), so nothing it starts inherits the address or
//! the connection (its descriptor is close-on-exec).
//!
//! The address is not secret from other processes of this user (Linux lists
//! abstract socket names in `/proc/net/unix`), so the recorder admits only
//! the launcher: a peer, as the kernel names it, that is its PTY child or a
//! child of it (on Unix the PTY child is the command supervisor, whose child
//! the launcher is). It refuses any other connection and keeps waiting, then
//! takes the launcher's and closes the socket, so a later one, the agent's
//! included, finds nothing to connect to.
//!
//! The launcher writes frames (a [`Request::GateParked`] or
//! [`Request::GateDecided`], length-prefixed SSZ) and never waits for an
//! answer: a slow recorder cannot stall a broker thread past the write
//! timeout, and a timed-out write closes the link rather than leaving it out
//! of step.
//!
//! A person's decision travels the other way on the same connection: the
//! recorder writes a [`GateDecision`] ([`GateLinkSender`]), and the
//! launcher's reader hands it to the broker ([`GateLinkWriter::on_decisions`]).
//! A decision may carry the fallback backend's transient credential, which
//! lives only in memory on this path: no log or `Debug` output shows it.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ssz::{Decode, Encode};
use tokio::sync::mpsc;
use tracing::warn;

use crate::ipc::{
    GateDecidedPayload, GateParkedPayload, GateReport, IpcCommand, MAX_REQUEST_BYTES, Request,
    gate_report_of,
};

/// The variable that hands the launcher the gate link's address.
pub const GATE_LINK_SOCKET_ENV: &str = "AH_GATE_LINK_SOCKET";

/// How long the recorder waits for its launcher to connect.
const LINK_WAIT: Duration = Duration::from_secs(120);

/// How long the launcher may block on one report before it closes the link.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// Where the launcher sits under the recorder's PTY child: the child itself
/// (the passthrough recorder spawns its command directly), or the child's
/// child (the full recorder's PTY child is the command supervisor, which
/// starts the launcher).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LauncherDepth {
    /// The launcher is the PTY child.
    PtyChild,
    /// The launcher is a child of the PTY child.
    UnderPtyChild,
}

/// Whether the peer the kernel names `peer` is the launcher of a recorder
/// whose PTY child is `pty_child`, at `depth`: exactly there, so neither the
/// supervisor nor anything the launcher starts.
fn admits(
    peer: Option<i32>,
    pty_child: u32,
    depth: LauncherDepth,
    parent_of: impl Fn(i32) -> Option<i32>,
) -> bool {
    let (Some(peer), Ok(child)) = (peer, i32::try_from(pty_child)) else {
        return false;
    };
    child > 0
        && match depth {
            LauncherDepth::PtyChild => peer == child,
            LauncherDepth::UnderPtyChild => peer != child && parent_of(peer) == Some(child),
        }
}

/// The scope at which a decision is persisted (the broker's `PolicyScope`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateScope {
    /// Valid only for the current session.
    Session,
    /// Persisted per user across sessions.
    User,
    /// Persisted per project.
    Project,
    /// Persisted organization-wide.
    Organization,
}

/// What a person decided about a parked request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateVerdict {
    /// Allow this request once.
    Allow,
    /// Refuse this request once.
    Deny,
    /// Allow it, and persist the approval at the scope.
    AllowPersist(GateScope),
    /// Refuse it, and persist the refusal at the scope.
    DenyPersist(GateScope),
}

/// A person's decision on the request the broker parked as
/// `<gate>:<request_id>`, travelling from the recorder to the launcher.
#[derive(Clone, PartialEq, Eq)]
pub struct GateDecision {
    /// `sudo` or `egress`.
    pub gate: String,
    /// The broker's request id.
    pub request_id: u64,
    /// The decision.
    pub verdict: GateVerdict,
    /// The fallback backend's transient credential, when the decision arms
    /// it. Never logged or shown.
    pub credential: Option<String>,
}

impl std::fmt::Debug for GateDecision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GateDecision")
            .field("gate", &self.gate)
            .field("request_id", &self.request_id)
            .field("verdict", &self.verdict)
            .field(
                "credential",
                &self.credential.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// A [`GateDecision`] on the wire.
#[derive(ssz_derive::Encode, ssz_derive::Decode)]
struct DecisionFrame {
    gate: Vec<u8>,
    request_id: u64,
    /// 0 allow, 1 deny, 2 allow and persist, 3 deny and persist.
    verdict: u8,
    /// 0 session, 1 user, 2 project, 3 organization (persisting verdicts).
    scope: u8,
    has_credential: bool,
    credential: Vec<u8>,
}

impl GateDecision {
    fn frame(&self) -> Vec<u8> {
        let scope_byte = |scope: GateScope| match scope {
            GateScope::Session => 0,
            GateScope::User => 1,
            GateScope::Project => 2,
            GateScope::Organization => 3,
        };
        let (verdict, scope) = match self.verdict {
            GateVerdict::Allow => (0, 0),
            GateVerdict::Deny => (1, 0),
            GateVerdict::AllowPersist(scope) => (2, scope_byte(scope)),
            GateVerdict::DenyPersist(scope) => (3, scope_byte(scope)),
        };
        let bytes = DecisionFrame {
            gate: self.gate.clone().into_bytes(),
            request_id: self.request_id,
            verdict,
            scope,
            has_credential: self.credential.is_some(),
            credential: self.credential.clone().unwrap_or_default().into_bytes(),
        }
        .as_ssz_bytes();
        let mut frame = (bytes.len() as u32).to_le_bytes().to_vec();
        frame.extend(bytes);
        frame
    }

    fn from_frame(bytes: &[u8]) -> io::Result<Self> {
        let invalid = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_string());
        let frame = DecisionFrame::from_ssz_bytes(bytes)
            .map_err(|error| invalid(&format!("a decision frame: {error:?}")))?;
        let scope = match frame.scope {
            0 => GateScope::Session,
            1 => GateScope::User,
            2 => GateScope::Project,
            3 => GateScope::Organization,
            _ => return Err(invalid("a decision's scope")),
        };
        let verdict = match frame.verdict {
            0 => GateVerdict::Allow,
            1 => GateVerdict::Deny,
            2 => GateVerdict::AllowPersist(scope),
            3 => GateVerdict::DenyPersist(scope),
            _ => return Err(invalid("a decision's verdict")),
        };
        let text = |bytes: Vec<u8>| String::from_utf8(bytes).map_err(|_| invalid("UTF-8"));
        Ok(Self {
            gate: text(frame.gate)?,
            request_id: frame.request_id,
            verdict,
            credential: if frame.has_credential {
                Some(text(frame.credential)?)
            } else {
                None
            },
        })
    }
}

/// The recorder's end of the gate link for decisions: it writes each
/// [`GateDecision`] to the launcher once the launcher is admitted. Clone it
/// to hand it where decisions arrive.
#[derive(Clone, Default)]
pub struct GateLinkSender {
    stream: Arc<Mutex<Option<UnixStream>>>,
}

impl GateLinkSender {
    /// Write `decision` to the launcher. An error when no launcher holds the
    /// link (none admitted yet, or it closed), or the write failed (which
    /// closes the link for decisions).
    pub fn send(&self, decision: &GateDecision) -> io::Result<()> {
        let mut stream = self.stream.lock().unwrap_or_else(|poison| poison.into_inner());
        let Some(link) = stream.as_mut() else {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "no launcher holds this recording's gate link",
            ));
        };
        let frame = decision.frame();
        if frame.len() > MAX_REQUEST_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a decision too large to send",
            ));
        }
        let written = link.write_all(&frame);
        if written.is_err() {
            // A frame cut short would leave the launcher's reader out of step.
            let _ = link.shutdown(std::net::Shutdown::Write);
            *stream = None;
        }
        written
    }

    fn hold(&self, stream: Option<UnixStream>) {
        *self.stream.lock().unwrap_or_else(|poison| poison.into_inner()) = stream;
    }
}

/// The decisions sender of each gate link this process serves, by the
/// session it records: the session's control link delivers each decision to
/// its own session's launcher ([`deliver`]).
static SERVED: Mutex<Vec<(String, GateLinkSender)>> = Mutex::new(Vec::new());

/// Hand `decision` to the launcher of the gate link this process serves for
/// `session_id`. An error when it serves none for that session, or no
/// launcher holds it.
pub fn deliver(session_id: &str, decision: &GateDecision) -> io::Result<()> {
    let sender = SERVED
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .iter()
        .rev()
        .find(|(session, _)| session == session_id)
        .map(|(_, sender)| sender.clone());
    match sender {
        Some(sender) => sender.send(decision),
        None => Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "this process serves no gate link for that session",
        )),
    }
}

/// The byte the recorder answers the launcher it admitted with: a launcher
/// that does not read it was refused (a Unix connection succeeds as soon as
/// it is queued, before the recorder looks at it).
const ADMITTED: u8 = 1;

/// How long the launcher waits to be admitted.
const ADMISSION_WAIT: Duration = Duration::from_secs(10);

/// Serve the gate link once, on a thread of its own: the launcher's
/// connection (a peer [`admits`] at `depth` under the PTY child whose pid
/// `pty_child` holds once it is spawned) is admitted with one byte, and each
/// gate report on it reaches the recorder through `commands` as an
/// [`IpcCommand::Gate`]. No connection is looked at before the PTY child is
/// known (they wait, in order, in the socket's queue); any other is refused.
/// The socket closes once the launcher is admitted (or the wait ends).
/// Returns its address, for [`GATE_LINK_SOCKET_ENV`] in the launcher's
/// environment only, and the sender of decisions to that launcher.
pub fn serve(
    session_id: &str,
    commands: mpsc::UnboundedSender<IpcCommand>,
    pty_child: Arc<AtomicU32>,
    depth: LauncherDepth,
) -> io::Result<(PathBuf, GateLinkSender)> {
    let sender = GateLinkSender::default();
    let down = sender.clone();
    use ah_proc_contain::private_socket::{parent_pid, peer_is_this_user, peer_pid};
    let (listener, address, directory) =
        ah_proc_contain::private_socket::bind("agent-harbor-gate")?;
    listener.set_nonblocking(true)?;
    {
        let mut served = SERVED.lock().unwrap_or_else(|poison| poison.into_inner());
        served.retain(|(session, _)| session != session_id);
        served.push((session_id.to_string(), sender.clone()));
    }
    std::thread::Builder::new().name("gate-link".into()).spawn(move || {
        let deadline = Instant::now() + LINK_WAIT;
        let stream = loop {
            if Instant::now() >= deadline {
                return;
            }
            let child = pty_child.load(Ordering::SeqCst);
            if child == 0 {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            match listener.accept() {
                Ok((stream, _))
                    if peer_is_this_user(&stream)
                        && admits(peer_pid(&stream), child, depth, parent_pid) =>
                {
                    break stream;
                }
                Ok((stream, _)) => {
                    warn!(
                        peer = ?peer_pid(&stream),
                        "refused a gate link connection that is not the launcher's"
                    );
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                // A transient failure (an interrupted call, an aborted
                // connection, no descriptor free) leaves the socket open.
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        // Taken: nothing else may connect.
        drop(listener);
        drop(directory);
        if stream.set_nonblocking(false).is_err() {
            return;
        }
        // Hold the write half before admitting the launcher, so a decision
        // that follows the admission finds it.
        let writer = stream.try_clone().ok();
        if let Some(writer) = &writer {
            let _ = writer.set_write_timeout(Some(WRITE_TIMEOUT));
        }
        down.hold(writer);
        if (&stream).write_all(&[ADMITTED]).is_ok() {
            carry(stream, &commands);
        }
        // The launcher closed the link: no decision can reach it.
        down.hold(None);
    })?;
    Ok((address, sender))
}

/// Carry each gate report on the link to the recorder until the launcher
/// closes it; anything else on the link ends it.
fn carry(mut stream: UnixStream, commands: &mpsc::UnboundedSender<IpcCommand>) {
    loop {
        let request = match read_frame(&mut stream) {
            Ok(Some(request)) => request,
            Ok(None) => return,
            Err(error) => {
                warn!(%error, "the gate link failed");
                return;
            }
        };
        let Some(report) = gate_report_of(request) else {
            warn!("the gate link carried something other than a gate report; closing it");
            return;
        };
        // The link does not wait for the recorder's answer.
        let (response_tx, _) = tokio::sync::oneshot::channel();
        if commands
            .send(IpcCommand::Gate {
                report,
                response_tx,
            })
            .is_err()
        {
            return;
        }
    }
}

/// One length-prefixed request, bounded by [`MAX_REQUEST_BYTES`]; `None` when
/// the stream ends before a frame starts.
fn read_frame(stream: &mut impl Read) -> io::Result<Option<Request>> {
    let Some(bytes) = read_bytes(stream)? else {
        return Ok(None);
    };
    Request::from_ssz_bytes(&bytes)
        .map(Some)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, format!("{error:?}")))
}

/// One length-prefixed frame's bytes, bounded by [`MAX_REQUEST_BYTES`];
/// `None` when the stream ends before a frame starts.
fn read_bytes(stream: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    let mut read = 0;
    while read < len.len() {
        match stream.read(&mut len[read..]) {
            Ok(0) if read == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => read += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_REQUEST_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("a gate link frame of {len} bytes exceeds {MAX_REQUEST_BYTES}"),
        ));
    }
    let mut bytes = vec![0u8; len];
    stream.read_exact(&mut bytes)?;
    Ok(Some(bytes))
}

/// What this process was handed in [`GATE_LINK_SOCKET_ENV`].
enum Taken {
    Linked(UnixStream),
    Failed(String),
}

static TAKEN: Mutex<Option<Taken>> = Mutex::new(None);

/// Connect to the gate link this process was handed, if any, and remove the
/// variable that named it. Call it first thing in `main`, while the process
/// has one thread and has started nothing: nothing it starts afterwards may
/// inherit the address or the connection. [`take_link`] hands it on.
pub fn take_at_process_start() {
    let Some(address) = std::env::var_os(GATE_LINK_SOCKET_ENV) else {
        return;
    };
    // SAFETY: the caller is `main` before any thread exists.
    unsafe { std::env::remove_var(GATE_LINK_SOCKET_ENV) };
    let taken = take_from(Path::new(&address));
    *TAKEN.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(taken);
}

fn take_from(address: &Path) -> Taken {
    match admitted(address) {
        Ok(stream) => Taken::Linked(stream),
        Err(error) => Taken::Failed(format!(
            "taking the gate link this launch was handed: {error}"
        )),
    }
}

/// Connect to the gate link at `address` and wait to be admitted.
fn admitted(address: &Path) -> io::Result<UnixStream> {
    let mut stream = ah_proc_contain::private_socket::connect(address)?;
    stream.set_read_timeout(Some(ADMISSION_WAIT))?;
    let mut answer = [0u8; 1];
    match stream.read(&mut answer) {
        Ok(1) if answer[0] == ADMITTED => {
            stream.set_read_timeout(None)?;
            Ok(stream)
        }
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the recorder refused this process the gate link",
        )),
        Err(error) => Err(error),
    }
}

/// The gate link [`take_at_process_start`] connected to, once: `Ok(None)`
/// when this process was handed none (no recorder, a recorder that runs no
/// launcher, or a nested launch), and an error when it was handed one it
/// could not connect to, so a launch never starts its agent with the link
/// still open for another to take.
pub fn take_link() -> Result<Option<GateLinkWriter>, String> {
    match TAKEN.lock().unwrap_or_else(|poison| poison.into_inner()).take() {
        None => Ok(None),
        Some(Taken::Linked(stream)) => Ok(Some(GateLinkWriter::new(stream))),
        Some(Taken::Failed(reason)) => Err(reason),
    }
}

/// The launcher's end of the gate link: it writes each report and never waits
/// for an answer. A write that fails or times out closes it for good: the
/// link cannot be opened again, and a half-written frame would leave it out
/// of step.
pub struct GateLinkWriter {
    stream: Mutex<Option<UnixStream>>,
}

impl GateLinkWriter {
    /// Connect to the gate link at `address` ([`serve`]). A launcher takes
    /// its link with [`take_at_process_start`]; this is that connection, for
    /// a caller that holds the address itself.
    pub fn connect(address: &Path) -> io::Result<Self> {
        admitted(address).map(Self::new)
    }

    fn new(stream: UnixStream) -> Self {
        let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
        Self {
            stream: Mutex::new(Some(stream)),
        }
    }

    /// Write `report`; a failure is logged and closes the link.
    pub fn report(&self, report: GateReport) {
        let mut stream = self.stream.lock().unwrap_or_else(|poison| poison.into_inner());
        let Some(link) = stream.as_mut() else {
            return;
        };
        if let Err(error) = link.write_all(&frame(report)) {
            warn!(%error, "the gate link closed; later gate reports are not sent");
            let _ = link.shutdown(std::net::Shutdown::Both);
            *stream = None;
        }
    }

    /// Hand each [`GateDecision`] the recorder writes to `handle`, on a
    /// thread of its own, until the link closes. An error when the link is
    /// closed already.
    pub fn on_decisions(
        &self,
        mut handle: impl FnMut(GateDecision) + Send + 'static,
    ) -> io::Result<()> {
        let stream = self.stream.lock().unwrap_or_else(|poison| poison.into_inner());
        let Some(link) = stream.as_ref() else {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "the gate link is closed",
            ));
        };
        let mut reader = link.try_clone()?;
        reader.set_read_timeout(None)?;
        std::thread::Builder::new().name("gate-decisions".into()).spawn(move || {
            loop {
                match read_bytes(&mut reader) {
                    Ok(Some(bytes)) => match GateDecision::from_frame(&bytes) {
                        Ok(decision) => handle(decision),
                        Err(error) => {
                            warn!(%error, "the gate link carried an unreadable decision");
                            break;
                        }
                    },
                    Ok(None) => break,
                    Err(error) => {
                        warn!(%error, "reading the gate link's decisions failed");
                        break;
                    }
                }
            }
            // No later decision is read: the recorder's next write fails
            // rather than vanishing.
            let _ = reader.shutdown(std::net::Shutdown::Read);
        })?;
        Ok(())
    }

    /// Whether the link is still open for reports.
    pub fn is_open(&self) -> bool {
        self.stream.lock().unwrap_or_else(|poison| poison.into_inner()).is_some()
    }
}

impl Drop for GateLinkWriter {
    /// Close the link both ways, so the recorder sees it end and the
    /// decision reader stops, whatever clones of the socket remain.
    fn drop(&mut self) {
        let stream = self.stream.get_mut().unwrap_or_else(|poison| poison.into_inner());
        if let Some(link) = stream.take() {
            let _ = link.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// `report` as one length-prefixed frame.
fn frame(report: GateReport) -> Vec<u8> {
    let request = match report {
        GateReport::Parked {
            gate,
            request_id,
            summary,
        } => Request::GateParked(GateParkedPayload {
            gate: gate.into_bytes(),
            request_id,
            summary: summary.into_bytes(),
        }),
        GateReport::Decided {
            gate,
            request_id,
            outcome,
        } => Request::GateDecided(GateDecidedPayload {
            gate: gate.into_bytes(),
            request_id,
            outcome: outcome.into_bytes(),
        }),
    };
    let bytes = request.as_ssz_bytes();
    let mut frame = (bytes.len() as u32).to_le_bytes().to_vec();
    frame.extend(bytes);
    frame
}

#[cfg(test)]
mod tests {
    use super::*;

    /// This test process as the PTY child, so its own connections are the
    /// launcher's.
    fn this_process() -> Arc<AtomicU32> {
        Arc::new(AtomicU32::new(std::process::id()))
    }

    fn parked(id: u64) -> GateReport {
        GateReport::Parked {
            gate: "sudo".to_string(),
            request_id: id,
            summary: "systemctl restart docker".to_string(),
        }
    }

    fn next_report(commands: &mut mpsc::UnboundedReceiver<IpcCommand>) -> Option<GateReport> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match commands.try_recv() {
                Ok(IpcCommand::Gate { report, .. }) => return Some(report),
                Ok(other) => panic!("unexpected {other:?}"),
                Err(mpsc::error::TryRecvError::Empty) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => return None,
            }
        }
    }

    /// The launcher's reports reach the recorder in order, and the link is
    /// served once: once taken, nothing else can connect, the agent included
    /// (`specs/Sandboxing/Sudo-Broker.md` § Approval transport).
    #[test]
    fn the_gate_link_is_served_once_and_carries_the_reports() {
        let (tx, mut commands) = mpsc::unbounded_channel();
        let (address, _) =
            serve("s-1", tx, this_process(), LauncherDepth::PtyChild).expect("serve");
        let Taken::Linked(stream) = take_from(&address) else {
            panic!("the launcher connects");
        };
        let link = GateLinkWriter::new(stream);
        let decided = GateReport::Decided {
            gate: "sudo".to_string(),
            request_id: 7,
            outcome: "denied".to_string(),
        };
        link.report(parked(7));
        link.report(decided.clone());
        assert_eq!(next_report(&mut commands), Some(parked(7)));
        assert_eq!(next_report(&mut commands), Some(decided));

        // The socket closed once taken.
        let deadline = Instant::now() + Duration::from_secs(10);
        while ah_proc_contain::private_socket::connect(&address).is_ok() {
            assert!(
                Instant::now() < deadline,
                "a second connection was accepted"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(matches!(take_from(&address), Taken::Failed(_)));
    }

    /// Only the launcher takes the link, at its depth under the PTY child: a
    /// connection from any other process of this user (another session's
    /// agent, which can read the socket's name; the supervisor; the agent
    /// below the launcher) is refused, and the socket stays open for the
    /// launcher. A connection made before the PTY child is known waits.
    #[test]
    fn only_the_launcher_takes_the_link() {
        use LauncherDepth::{PtyChild, UnderPtyChild};
        let parents = |pid: i32| match pid {
            200 => Some(100),
            300 => Some(200),
            _ => Some(1),
        };
        assert!(
            admits(Some(100), 100, PtyChild, parents),
            "passthrough: the child"
        );
        assert!(
            !admits(Some(200), 100, PtyChild, parents),
            "passthrough: the agent below"
        );
        assert!(
            admits(Some(200), 100, UnderPtyChild, parents),
            "under the supervisor"
        );
        assert!(
            !admits(Some(100), 100, UnderPtyChild, parents),
            "the supervisor itself"
        );
        assert!(
            !admits(Some(300), 100, UnderPtyChild, parents),
            "the agent below"
        );
        assert!(
            !admits(Some(400), 100, UnderPtyChild, parents),
            "another process"
        );
        assert!(!admits(Some(100), 0, PtyChild, parents), "no child yet");
        assert!(!admits(None, 100, PtyChild, parents), "an unnamed peer");

        // Refused: the PTY child is another process, so this one is told no.
        let (tx, _commands) = mpsc::unbounded_channel();
        let other = Arc::new(AtomicU32::new(1));
        let (address, _) = serve("s-1", tx, other, PtyChild).expect("serve");
        let refused = GateLinkWriter::connect(&address).err().expect("refused");
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied, "{refused}");

        // Early: a connection before the child is known is admitted once it is.
        let (tx, mut commands) = mpsc::unbounded_channel();
        let child = Arc::new(AtomicU32::new(0));
        let (address, _) = serve("s-1", tx, Arc::clone(&child), PtyChild).expect("serve");
        let early = std::thread::spawn(move || GateLinkWriter::connect(&address));
        std::thread::sleep(Duration::from_millis(100));
        child.store(std::process::id(), Ordering::SeqCst);
        let link = early.join().expect("join").expect("admitted once the child is known");
        link.report(parked(2));
        assert_eq!(next_report(&mut commands), Some(parked(2)));
    }

    /// A person's decision travels back on the link: the recorder writes it,
    /// and the launcher's reader hands it on, credential included; its
    /// `Debug` never shows the credential. Before a launcher is admitted, and
    /// after it closes the link, a decision has nowhere to go.
    #[test]
    fn a_decision_travels_back_to_the_launcher() {
        let (tx, _commands) = mpsc::unbounded_channel();
        let (address, sender) =
            serve("s-1", tx, this_process(), LauncherDepth::PtyChild).expect("serve");
        let decision = GateDecision {
            gate: "sudo".to_string(),
            request_id: 7,
            verdict: GateVerdict::AllowPersist(GateScope::Project),
            credential: Some("hunter2".to_string()),
        };
        assert!(!format!("{decision:?}").contains("hunter2"));

        let link = GateLinkWriter::connect(&address).expect("admitted");
        let (got_tx, got) = std::sync::mpsc::channel();
        link.on_decisions(move |decision| {
            let _ = got_tx.send(decision);
        })
        .expect("reader");
        // The recorder holds its end before it admits the launcher.
        deliver("s-1", &decision).expect("deliver to the session's launcher");
        let denied = GateDecision {
            gate: "egress".to_string(),
            request_id: 2,
            verdict: GateVerdict::Deny,
            credential: None,
        };
        sender.send(&denied).expect("send");
        let wait = Duration::from_secs(10);
        assert!(
            got.recv_timeout(wait).expect("first") == decision,
            "the first decision"
        );
        assert_eq!(got.recv_timeout(wait).expect("second"), denied);

        drop(link);
        let deadline = Instant::now() + Duration::from_secs(10);
        while sender.send(&denied).is_ok() {
            assert!(
                Instant::now() < deadline,
                "the link stayed open for decisions"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let (tx, _commands) = mpsc::unbounded_channel();
        let (_, unlinked) =
            serve("s-2", tx, this_process(), LauncherDepth::PtyChild).expect("serve");
        assert_eq!(
            unlinked.send(&denied).expect_err("no launcher").kind(),
            io::ErrorKind::NotConnected
        );
        // A decision goes to its own session's link only.
        assert_eq!(
            deliver("s-2", &denied).expect_err("s-2 has no launcher").kind(),
            io::ErrorKind::NotConnected
        );
        assert_eq!(
            deliver("s-unknown", &denied).expect_err("no such link").kind(),
            io::ErrorKind::NotConnected
        );
    }

    /// The launcher's end is close-on-exec, so a launcher that `exec`s its
    /// agent closes it, and the recorder's link ends.
    #[test]
    fn the_launchers_end_closes_on_exec() {
        use std::os::fd::AsRawFd;
        let (tx, _commands) = mpsc::unbounded_channel();
        let (address, _) =
            serve("s-1", tx, this_process(), LauncherDepth::PtyChild).expect("serve");
        let Taken::Linked(stream) = take_from(&address) else {
            panic!("the launcher connects");
        };
        // SAFETY: F_GETFD on a descriptor this test owns.
        let flags = unsafe { libc::fcntl(stream.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0 && flags & libc::FD_CLOEXEC != 0, "flags {flags}");
    }

    /// Anything but a gate report on the link ends it: later frames are not
    /// carried.
    #[test]
    fn anything_but_a_gate_report_ends_the_link() {
        let (tx, mut commands) = mpsc::unbounded_channel();
        let (address, _) =
            serve("s-1", tx, this_process(), LauncherDepth::PtyChild).expect("serve");
        let Taken::Linked(mut stream) = take_from(&address) else {
            panic!("the launcher connects");
        };
        let other = Request::Activity(true).as_ssz_bytes();
        let mut bytes = (other.len() as u32).to_le_bytes().to_vec();
        bytes.extend(other);
        bytes.extend(frame(parked(9)));
        stream.write_all(&bytes).expect("write");
        assert_eq!(next_report(&mut commands), None, "nothing is carried");
    }

    /// A launch handed no link has none; one handed a link it cannot reach is
    /// an error, so it does not start its agent; a closed link stops
    /// reporting without failing the broker.
    #[test]
    fn a_link_that_cannot_be_reached_is_an_error_and_a_closed_one_stops_reporting() {
        assert!(matches!(take_link(), Ok(None)));
        assert!(matches!(
            take_from(Path::new("/nonexistent/gate.sock")),
            Taken::Failed(_)
        ));

        let (tx, commands) = mpsc::unbounded_channel();
        let (address, _) =
            serve("s-1", tx, this_process(), LauncherDepth::PtyChild).expect("serve");
        let Taken::Linked(stream) = take_from(&address) else {
            panic!("the launcher connects");
        };
        let link = GateLinkWriter::new(stream);
        drop(commands);
        // The recorder's end goes away once the link's first frame finds no
        // recorder; writes then fail and close the launcher's end.
        let deadline = Instant::now() + Duration::from_secs(10);
        while link.is_open() {
            assert!(Instant::now() < deadline, "the link stays open");
            link.report(parked(1));
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
