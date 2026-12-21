// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recorder's side of the takeover transport: the takeover socket every
//! relay of the session connects to, the registry of running commands, and
//! the two-phase takeover itself ([`TakeoverServer::take_over`]).
//!
//! Each keeper's connection is read by a thread of its own; a takeover is
//! driven from the caller's thread (the live monitor's), which writes the
//! requests and waits for the answers the reader routes to it.
//!
//! **The connection is a watchdog.** A keeper sits in the harness's process
//! group as its sentinel ([`crate::keeper`]); a harness that `SIGKILL`s that
//! group (Codex after every call, and at a timeout or cancel) kills the
//! keeper with it, and the keeper can no longer pass the kill on to the
//! command's own group. The connection then ends without the keeper's
//! goodbye, and the server kills the command's group in its place — unless
//! the command was taken over, when it is the session's to own.
//!
//! Registrations are checked: the peer that says hello must be the relay it
//! names, the keeper its child and the command the keeper's child, so the
//! watchdog only ever signals a process group a relay of this session
//! started.

use std::collections::HashMap;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use tracing::{debug, info, warn};

use crate::protocol::{
    DetachedIo, FrameReader, KeeperMessage, PROTOCOL_VERSION, RecorderMessage, send,
};

/// How long a takeover waits for the keeper to detach the command.
const DETACH_REPLY_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a takeover waits for the keeper to confirm its commit (past it
/// the takeover counts as done: the keeper was told to commit, and a command
/// that may have left the agent must be owned).
const COMMIT_REPLY_TIMEOUT: Duration = Duration::from_secs(12);

/// The most relays connected at once. An agent runs a handful of commands
/// concurrently; the bound stops anything that can reach the socket from
/// making the recorder spawn threads without limit.
const MAX_LINKS: usize = 256;

/// The command's I/O a keeper handed over, before the takeover is committed.
#[derive(Debug)]
pub struct Detachment {
    /// The command's pid (its process group and session).
    pub command_pid: u32,
    /// The keeper's pid (the command's parent).
    pub keeper_pid: u32,
    /// What `fds` are.
    pub io: DetachedIo,
    /// The command's I/O ([`DetachedIo`] order).
    pub fds: Vec<OwnedFd>,
    /// The last output relayed to the agent's standard output.
    pub tail: Vec<u8>,
}

/// Why a takeover did not happen. Nothing reached the agent: the command is
/// still its foreground command, relayed as before.
#[derive(Debug, thiserror::Error)]
pub enum TakeoverRefused {
    /// No relay of this session runs a command with this pid.
    #[error("no relayed command with pid {0} is registered")]
    NotRegistered(u32),
    /// Another takeover of the same command is in progress.
    #[error("a takeover of pid {0} is already in progress")]
    InProgress(u32),
    /// The keeper refused (the command ended, its relay is gone, the agent is
    /// not reading its output).
    #[error("the keeper refused: {0}")]
    Refused(String),
    /// The caller's preparation failed; the keeper was told to resume.
    #[error("the takeover could not be prepared: {0}")]
    Prepare(String),
    /// The keeper did not answer, or its connection failed.
    #[error("the keeper did not complete the detach: {0}")]
    Protocol(String),
}

/// An answer the reader thread routes to a waiting takeover.
enum Reply {
    Detached(Detachment),
    Refused(String),
    Committed,
    Closed,
}

/// One keeper's connection.
struct Link {
    /// The connection (read by its thread, written by takeovers).
    socket: OwnedFd,
    /// The relay's pid, from its hello.
    relay_pid: Mutex<Option<u32>>,
    /// `(keeper_pid, command_pid, command_start_time)`, once started and
    /// verified. The start time pins the command's identity, so a pid the
    /// kernel has since reused is never signalled.
    started: Mutex<Option<(u32, u32, u64)>>,
    /// Where the reader sends answers, while a takeover waits.
    waiter: Mutex<Option<mpsc::Sender<Reply>>>,
    /// Serializes takeovers of this command.
    busy: Mutex<()>,
    /// The command left the agent: the session owns it.
    committed: AtomicBool,
    /// The keeper said goodbye: it ended normally.
    goodbye: AtomicBool,
}

impl Link {
    fn reply(&self, reply: Reply) -> Result<(), Reply> {
        let waiter = self.waiter.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match waiter.as_ref() {
            Some(sender) => sender.send(reply).map_err(|error| error.0),
            None => Err(reply),
        }
    }

    fn command_pid(&self) -> Option<u32> {
        self.started
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .map(|(_, command, _)| command)
    }

    /// The command's identity: its pid and the start time recorded when it
    /// registered.
    fn command_identity(&self) -> Option<(u32, u64)> {
        self.started
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .map(|(_, command, start)| (command, start))
    }
}

/// State shared by the server, its accept thread and its readers.
struct Shared {
    path: PathBuf,
    stopping: AtomicBool,
    /// Running commands by pid.
    commands: Mutex<HashMap<u32, Arc<Link>>>,
    /// Every open connection (for shutdown).
    links: Mutex<Vec<Arc<Link>>>,
    readers: Mutex<Vec<JoinHandle<()>>>,
    /// The exits of taken-over commands their keepers reported, oldest
    /// first, until the owner takes them ([`TakeoverServer::take_exits`]).
    exits: Mutex<std::collections::VecDeque<TakenOverExit>>,
}

/// How a taken-over command ended, as its keeper (its parent, which reaps
/// it) reported it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TakenOverExit {
    /// The command's pid (the root of the tree the recorder took over).
    pub command_pid: u32,
    /// Its raw `waitpid` status.
    pub wait_status: i32,
}

/// The takeover socket of a recorded session.
pub struct TakeoverServer {
    shared: Arc<Shared>,
    wake: OwnedFd,
    accept: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for TakeoverServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TakeoverServer")
            .field("path", &self.shared.path)
            .finish_non_exhaustive()
    }
}

impl TakeoverServer {
    /// Listen on `path` (which must not exist) for the session's relays.
    ///
    /// # Errors
    ///
    /// Binding the socket, or starting the accept thread.
    pub fn bind(path: &Path) -> io::Result<Self> {
        let listener = UnixListener::bind(path)?;
        listener.set_nonblocking(true)?;
        let (wake_read, wake) = crate::stdio::pipe()?;
        let shared = Arc::new(Shared {
            path: path.to_path_buf(),
            stopping: AtomicBool::new(false),
            commands: Mutex::new(HashMap::new()),
            links: Mutex::new(Vec::new()),
            readers: Mutex::new(Vec::new()),
            exits: Mutex::new(std::collections::VecDeque::new()),
        });
        let accept = {
            let shared = Arc::clone(&shared);
            std::thread::Builder::new()
                .name("ah-takeover-accept".into())
                .spawn(move || accept_loop(&listener, &wake_read, &shared))?
        };
        info!(
            component = "ah-command-relay",
            operation = "takeover_server",
            socket = %path.display(),
            "the takeover socket is listening for the session's command relays"
        );
        Ok(Self {
            shared,
            wake,
            accept: Some(accept),
        })
    }

    /// The socket's path (what the agent's environment names).
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.shared.path
    }

    /// The pids of the relayed commands running now.
    #[must_use]
    pub fn registered(&self) -> Vec<u32> {
        let mut pids: Vec<u32> = lock(&self.shared.commands).keys().copied().collect();
        pids.sort_unstable();
        pids
    }

    /// The exits of taken-over commands reported since the last call, oldest
    /// first: each command's keeper reaps it and sends its wait status, which
    /// nobody else has (the recorder's background manager does not reap the
    /// tree it owns). At most [`MAX_LINKS`] are kept between calls; the
    /// oldest go first.
    #[must_use]
    pub fn take_exits(&self) -> Vec<TakenOverExit> {
        lock(&self.shared.exits).drain(..).collect()
    }

    /// Take the command `command_pid` over.
    ///
    /// Phase one asks its keeper to stop relaying and hand the command's I/O
    /// over; `prepare` then builds what the caller keeps of it and renders the
    /// block, returning `(kept, block, exit_code)`. Phase two commits: the
    /// keeper detaches the command from the agent and the relay returns the
    /// block with `exit_code`. Returns `kept` once the keeper confirmed the
    /// commit — or did not answer it, since a command that may have left the
    /// agent must be owned.
    ///
    /// # Errors
    ///
    /// [`TakeoverRefused`]: nothing reached the agent.
    pub fn take_over<T>(
        &self,
        command_pid: u32,
        prepare: impl FnOnce(Detachment) -> Result<(T, String, i32), String>,
    ) -> Result<T, TakeoverRefused> {
        let link = lock(&self.shared.commands)
            .get(&command_pid)
            .cloned()
            .ok_or(TakeoverRefused::NotRegistered(command_pid))?;
        let _busy = link.busy.try_lock().map_err(|_| TakeoverRefused::InProgress(command_pid))?;
        let (sender, replies) = mpsc::channel();
        *link.waiter.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sender);
        let result = run_takeover(&link, command_pid, &replies, prepare);
        *link.waiter.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        result
    }
}

/// The two phases of [`TakeoverServer::take_over`].
fn run_takeover<T>(
    link: &Link,
    command_pid: u32,
    replies: &mpsc::Receiver<Reply>,
    prepare: impl FnOnce(Detachment) -> Result<(T, String, i32), String>,
) -> Result<T, TakeoverRefused> {
    let socket = link.socket.as_raw_fd();
    send(socket, &RecorderMessage::Detach, &[])
        .map_err(|error| TakeoverRefused::Protocol(error.to_string()))?;
    let detachment = match replies.recv_timeout(DETACH_REPLY_TIMEOUT) {
        Ok(Reply::Detached(detachment)) => detachment,
        Ok(Reply::Refused(reason)) => return Err(TakeoverRefused::Refused(reason)),
        Ok(Reply::Committed) => {
            return Err(TakeoverRefused::Protocol(
                "a commit nobody asked for".into(),
            ));
        }
        Ok(Reply::Closed) | Err(mpsc::RecvTimeoutError::Disconnected) => {
            return Err(TakeoverRefused::Protocol(
                "the keeper's connection closed".into(),
            ));
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            let _ = send(socket, &RecorderMessage::Abort, &[]);
            return Err(TakeoverRefused::Protocol(format!(
                "no detach within {DETACH_REPLY_TIMEOUT:?}"
            )));
        }
    };
    let (kept, block, exit_code) = match prepare(detachment) {
        Ok(prepared) => prepared,
        Err(reason) => {
            let _ = send(socket, &RecorderMessage::Abort, &[]);
            return Err(TakeoverRefused::Prepare(reason));
        }
    };
    if let Err(error) = send(socket, &RecorderMessage::Commit { block, exit_code }, &[]) {
        // The commit never left: the keeper resumes relaying when its
        // detach expires (or the connection's end tells it).
        return Err(TakeoverRefused::Protocol(error.to_string()));
    }
    match replies.recv_timeout(COMMIT_REPLY_TIMEOUT) {
        Ok(Reply::Refused(reason)) => Err(TakeoverRefused::Refused(reason)),
        Ok(Reply::Committed) => {
            info!(
                component = "ah-command-relay",
                operation = "take_over",
                pid = command_pid,
                "the command left the agent's tool call; the session owns it"
            );
            Ok(kept)
        }
        Ok(_) | Err(_) => {
            warn!(
                component = "ah-command-relay",
                operation = "take_over",
                pid = command_pid,
                "the keeper did not confirm the commit it was sent; owning the command anyway"
            );
            link.committed.store(true, Ordering::SeqCst);
            Ok(kept)
        }
    }
}

impl Drop for TakeoverServer {
    fn drop(&mut self) {
        self.shared.stopping.store(true, Ordering::SeqCst);
        // SAFETY: a one-byte write to the wake pipe.
        unsafe { libc::write(self.wake.as_raw_fd(), b"x".as_ptr().cast(), 1) };
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
        for link in lock(&self.shared.links).iter() {
            // SAFETY: shutting a connection down so its reader returns.
            unsafe { libc::shutdown(link.socket.as_raw_fd(), libc::SHUT_RDWR) };
        }
        let readers: Vec<JoinHandle<()>> = lock(&self.shared.readers).drain(..).collect();
        for reader in readers {
            let _ = reader.join();
        }
        let _ = std::fs::remove_file(&self.shared.path);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Accept connections until the server stops.
fn accept_loop(listener: &UnixListener, wake: &OwnedFd, shared: &Arc<Shared>) {
    loop {
        let mut fds = [
            libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: polling two live pollfds.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if shared.stopping.load(Ordering::SeqCst) {
            return;
        }
        if ready <= 0 || fds[0].revents == 0 {
            continue;
        }
        let connected = {
            let mut links = lock(&shared.links);
            links.retain(|link| Arc::strong_count(link) > 1);
            links.len()
        };
        let stream = match listener.accept() {
            Ok((stream, _)) if connected >= MAX_LINKS => {
                warn!(
                    component = "ah-command-relay",
                    operation = "takeover_server",
                    connected,
                    "refusing a relay's connection: already at the connection limit"
                );
                drop(stream);
                continue;
            }
            Ok((stream, _)) => stream,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
            Err(error) => {
                warn!(
                    component = "ah-command-relay",
                    operation = "takeover_server",
                    "accepting a relay's connection failed: {error}"
                );
                continue;
            }
        };
        if stream.set_nonblocking(false).is_err() {
            continue;
        }
        let socket: OwnedFd = stream.into();
        crate::protocol::set_cloexec(socket.as_raw_fd());
        crate::protocol::no_sigpipe(socket.as_raw_fd());
        let link = Arc::new(Link {
            socket,
            relay_pid: Mutex::new(None),
            started: Mutex::new(None),
            waiter: Mutex::new(None),
            busy: Mutex::new(()),
            committed: AtomicBool::new(false),
            goodbye: AtomicBool::new(false),
        });
        {
            let mut links = lock(&shared.links);
            links.retain(|link| Arc::strong_count(link) > 1);
            links.push(Arc::clone(&link));
        }
        let reader = {
            let shared = Arc::clone(shared);
            std::thread::Builder::new()
                .name("ah-takeover-keeper".into())
                .spawn(move || read_link(&link, &shared))
        };
        match reader {
            Ok(reader) => {
                let mut readers = lock(&shared.readers);
                readers.retain(|reader| !reader.is_finished());
                readers.push(reader);
            }
            Err(error) => warn!(
                component = "ah-command-relay",
                operation = "takeover_server",
                "could not start a relay connection's reader: {error}"
            ),
        }
    }
}

/// Read one keeper's messages until its connection ends.
fn read_link(link: &Arc<Link>, shared: &Arc<Shared>) {
    let socket = link.socket.as_raw_fd();
    let mut reader = FrameReader::new();
    let peer = peer_pid(socket);
    loop {
        let message = loop {
            match reader.next_message::<KeeperMessage>() {
                Ok(Some(message)) => break Some(message),
                Ok(None) => {}
                Err(error) => {
                    debug!(
                        component = "ah-command-relay",
                        operation = "takeover_server",
                        "a relay connection sent a malformed message: {error}"
                    );
                    break None;
                }
            }
            if reader.is_closed() {
                break None;
            }
            match reader.fill(socket) {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break None,
            }
        };
        let Some(message) = message else {
            break;
        };
        if !handle(link, shared, message, &mut reader, peer) {
            break;
        }
    }
    link_ended(link, shared);
}

/// Act on one keeper message; `false` ends the connection.
fn handle(
    link: &Arc<Link>,
    shared: &Arc<Shared>,
    message: KeeperMessage,
    reader: &mut FrameReader,
    peer: Option<u32>,
) -> bool {
    let socket = link.socket.as_raw_fd();
    match message {
        KeeperMessage::Hello { version, relay_pid } => {
            reader.discard_fds();
            // SAFETY: getuid has no preconditions.
            let own_uid = unsafe { libc::getuid() };
            let accepted = version == PROTOCOL_VERSION
                && !shared.stopping.load(Ordering::SeqCst)
                && !reader.abused()
                && peer_uid(socket).is_none_or(|uid| uid == own_uid)
                && peer.is_none_or(|peer| peer == relay_pid);
            if accepted {
                *lock(&link.relay_pid) = Some(relay_pid);
            } else {
                debug!(
                    component = "ah-command-relay",
                    operation = "takeover_server",
                    relay_pid,
                    ?peer,
                    version,
                    "refusing a relay's hello"
                );
            }
            send(socket, &RecorderMessage::HelloAck { accepted }, &[]).is_ok() && accepted
        }
        KeeperMessage::Started {
            keeper_pid,
            command_pid,
            terminal,
            session_holder,
        } => {
            reader.discard_fds();
            let relay = *lock(&link.relay_pid);
            // The command is the keeper's child, or the child of its session
            // holder, which is the keeper's child (a command with a
            // controlling terminal, `crate::session_holder`).
            let command_parent = match session_holder {
                Some(holder) if parent_of(holder) == Some(keeper_pid) => Some(holder),
                Some(_) => None,
                None => Some(keeper_pid),
            };
            // The start time is read before the parent check: a pid whose
            // parent is still the keeper (or its unreaped holder, which forks
            // no other child) after the read was not reused before it.
            let start = ah_proc_contain::walk::start_time(command_pid as i32).unwrap_or(0);
            let verified = relay.is_some()
                && parent_of(keeper_pid) == relay
                && command_parent.is_some()
                && parent_of(command_pid) == command_parent;
            if !verified && command_parent.is_some() && parent_of(command_pid).is_none() {
                // A command that ended before its registration was read (its
                // holder reaps it at once): there is nothing to take over.
                debug!(
                    component = "ah-command-relay",
                    operation = "takeover_server",
                    keeper_pid,
                    command_pid,
                    "a relayed command ended before it was registered"
                );
                return false;
            }
            if !verified {
                warn!(
                    component = "ah-command-relay",
                    operation = "takeover_server",
                    keeper_pid,
                    command_pid,
                    "a relay registered a command that is not its keeper's child; ignoring it"
                );
                return false;
            }
            // Pinned above, while the command was its keeper's (or its
            // unreaped holder's) child.
            *lock(&link.started) = Some((keeper_pid, command_pid, start));
            lock(&shared.commands).insert(command_pid, Arc::clone(link));
            debug!(
                component = "ah-command-relay",
                operation = "takeover_server",
                keeper_pid,
                command_pid,
                terminal,
                ?session_holder,
                "a relayed command started"
            );
            true
        }
        KeeperMessage::Detached { io, tail } => {
            let fds = reader.take_fds(io.fd_count());
            let Some((keeper_pid, command_pid, _)) = *lock(&link.started) else {
                return false;
            };
            if fds.len() != io.fd_count() {
                let _ = send(socket, &RecorderMessage::Abort, &[]);
                let _ = link.reply(Reply::Refused(format!(
                    "the keeper sent {} of {} descriptors",
                    fds.len(),
                    io.fd_count()
                )));
                return true;
            }
            let detachment = Detachment {
                command_pid,
                keeper_pid,
                io,
                fds,
                tail,
            };
            if link.reply(Reply::Detached(detachment)).is_err() {
                // Nobody waits any more (the takeover gave up): resume.
                let _ = send(socket, &RecorderMessage::Abort, &[]);
            }
            true
        }
        KeeperMessage::Refused { reason } => {
            reader.discard_fds();
            let _ = link.reply(Reply::Refused(reason));
            true
        }
        KeeperMessage::Committed { relay_released } => {
            reader.discard_fds();
            link.committed.store(true, Ordering::SeqCst);
            // The session owns it now: it is no relayed command any more.
            forget(link, shared);
            if !relay_released {
                warn!(
                    component = "ah-command-relay",
                    operation = "take_over",
                    pid = link.command_pid(),
                    "the relay did not confirm it returned the block"
                );
            }
            let _ = link.reply(Reply::Committed);
            true
        }
        KeeperMessage::Exited { wait_status } => {
            reader.discard_fds();
            debug!(
                component = "ah-command-relay",
                operation = "takeover_server",
                pid = link.command_pid(),
                wait_status,
                "a taken-over command exited"
            );
            // Only a command the session owns: the keeper reports an exit
            // to the recorder only after a takeover was committed.
            if let (true, Some(command_pid)) =
                (link.committed.load(Ordering::SeqCst), link.command_pid())
            {
                let mut exits = lock(&shared.exits);
                if exits.len() >= MAX_LINKS {
                    exits.pop_front();
                }
                exits.push_back(TakenOverExit {
                    command_pid,
                    wait_status,
                });
            }
            true
        }
        KeeperMessage::Goodbye => {
            reader.discard_fds();
            link.goodbye.store(true, Ordering::SeqCst);
            forget(link, shared);
            true
        }
    }
}

/// Take `link`'s command out of the registry (if it is still the one
/// registered under its pid).
fn forget(link: &Arc<Link>, shared: &Arc<Shared>) {
    let Some(command_pid) = link.command_pid() else {
        return;
    };
    let mut commands = lock(&shared.commands);
    if commands.get(&command_pid).is_some_and(|known| Arc::ptr_eq(known, link)) {
        commands.remove(&command_pid);
    }
}

/// A keeper's connection ended: forget its command, and — the keeper killed
/// before its command was taken over or its group emptied — kill the
/// command's group in its place.
fn link_ended(link: &Arc<Link>, shared: &Arc<Shared>) {
    let _ = link.reply(Reply::Closed);
    if link.command_pid().is_none() {
        return;
    }
    forget(link, shared);
    if link.goodbye.load(Ordering::SeqCst)
        || link.committed.load(Ordering::SeqCst)
        || shared.stopping.load(Ordering::SeqCst)
    {
        return;
    }
    // Identity-pinned: the command's start time is compared with the one
    // recorded when it registered, so a pid the kernel has reused since is
    // never signalled. (`ah_proc_contain::walk`, the same check the rest of
    // the codebase makes before signalling by pid.)
    let Some((pid, registered_start)) = link.command_identity() else {
        return;
    };
    let current_start = ah_proc_contain::walk::start_time(pid as i32);
    if current_start != Some(registered_start) {
        debug!(
            component = "ah-command-relay",
            operation = "takeover_server",
            pid,
            ?current_start,
            registered_start,
            "not killing a command whose keeper ended: the pid no longer names that process"
        );
        return;
    }
    // SAFETY: kill(2) on the command's process group (verified at
    // registration to be a relay's command, its own group's leader, and
    // confirmed just now to still be that same process).
    let killed = unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) } == 0;
    info!(
        component = "ah-command-relay",
        operation = "takeover_server",
        pid,
        killed,
        "a command's keeper ended without finishing (killed with the harness's process group); \
         killing what is left of the command's group in its place"
    );
}

/// The pid of the process at the other end of a Unix socket.
fn peer_pid(socket: RawFd) -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        let mut pid: libc::pid_t = 0;
        let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
        // SAFETY: LOCAL_PEERPID into a pid_t-sized buffer.
        let ok = unsafe {
            libc::getsockopt(
                socket,
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&mut pid as *mut libc::pid_t).cast(),
                &mut len,
            )
        } == 0;
        ok.then_some(pid as u32)
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        // SAFETY: SO_PEERCRED into a ucred-sized buffer.
        unsafe {
            let mut cred: libc::ucred = std::mem::zeroed();
            let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
            let ok = libc::getsockopt(
                socket,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast(),
                &mut len,
            ) == 0;
            ok.then_some(cred.pid as u32)
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
    {
        let _ = socket;
        None
    }
}

/// The uid of the process at the other end of a Unix socket.
fn peer_uid(socket: RawFd) -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        // `struct xucred { u_int cr_version; uid_t cr_uid; short cr_ngroups;
        //  gid_t cr_groups[NGROUPS]; }` (<sys/ucred.h>).
        #[repr(C)]
        struct XUCred {
            cr_version: libc::c_uint,
            cr_uid: libc::uid_t,
            cr_ngroups: libc::c_short,
            cr_groups: [libc::gid_t; 16],
        }
        // SAFETY: LOCAL_PEERCRED into an xucred-sized buffer.
        unsafe {
            let mut cred: XUCred = std::mem::zeroed();
            let mut len = std::mem::size_of::<XUCred>() as libc::socklen_t;
            let ok = libc::getsockopt(
                socket,
                libc::SOL_LOCAL,
                libc::LOCAL_PEERCRED,
                (&mut cred as *mut XUCred).cast(),
                &mut len,
            ) == 0;
            ok.then_some(cred.cr_uid)
        }
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        // SAFETY: SO_PEERCRED into a ucred-sized buffer.
        unsafe {
            let mut cred: libc::ucred = std::mem::zeroed();
            let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
            let ok = libc::getsockopt(
                socket,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast(),
                &mut len,
            ) == 0;
            ok.then_some(cred.uid)
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
    {
        let _ = socket;
        None
    }
}

/// The parent of `pid`, if it can be read.
#[must_use]
pub fn parent_of(pid: u32) -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: PROC_PIDTBSDINFO into a proc_bsdinfo-sized buffer.
        unsafe {
            let mut info: libc::proc_bsdinfo = std::mem::zeroed();
            let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
            let used = libc::proc_pidinfo(
                pid as libc::c_int,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                size,
            );
            (used == size).then_some(info.pbi_ppid)
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        // /proc/<pid>/stat: "pid (comm) state ppid …"; comm may hold spaces
        // and parentheses, so the fields are read after its last ')'.
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let after = &stat[stat.rfind(')')? + 1..];
        after.split_whitespace().nth(1)?.parse().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A relay's hello is answered; a hello naming another process than the
    /// peer, or another protocol version, is refused; a command that is not
    /// the keeper's child is never registered.
    #[test]
    fn hellos_and_registrations_are_checked() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("takeover.sock");
        let server = TakeoverServer::bind(&path).expect("bind");
        let ask = |relay_pid: u32, version: u32| -> bool {
            let stream = std::os::unix::net::UnixStream::connect(&path).expect("connect");
            let fd: OwnedFd = stream.into();
            send(
                fd.as_raw_fd(),
                &KeeperMessage::Hello { version, relay_pid },
                &[],
            )
            .expect("hello");
            let mut reader = FrameReader::new();
            matches!(
                reader.recv::<RecorderMessage>(fd.as_raw_fd(), Duration::from_secs(5)),
                Ok(RecorderMessage::HelloAck { accepted: true })
            )
        };
        let me = std::process::id();
        assert!(
            ask(me, PROTOCOL_VERSION),
            "the peer's own hello is accepted"
        );
        assert!(
            !ask(me + 1, PROTOCOL_VERSION),
            "a hello for another pid is refused"
        );
        assert!(
            !ask(me, PROTOCOL_VERSION + 1),
            "another protocol is refused"
        );

        // A registration of a process that is not the keeper's child.
        let stream = std::os::unix::net::UnixStream::connect(&path).expect("connect");
        let fd: OwnedFd = stream.into();
        send(
            fd.as_raw_fd(),
            &KeeperMessage::Hello {
                version: PROTOCOL_VERSION,
                relay_pid: me,
            },
            &[],
        )
        .expect("hello");
        let mut reader = FrameReader::new();
        let _ = reader.recv::<RecorderMessage>(fd.as_raw_fd(), Duration::from_secs(5));
        send(
            fd.as_raw_fd(),
            &KeeperMessage::Started {
                keeper_pid: me,
                command_pid: 1,
                terminal: false,
                session_holder: None,
            },
            &[],
        )
        .expect("started");
        std::thread::sleep(Duration::from_millis(200));
        assert!(server.registered().is_empty(), "{:?}", server.registered());
        assert!(matches!(
            server.take_over::<()>(1, |_| Err("unreachable".into())),
            Err(TakeoverRefused::NotRegistered(1))
        ));
        assert_eq!(parent_of(me), Some(std::os::unix::process::parent_id()));
    }
}
