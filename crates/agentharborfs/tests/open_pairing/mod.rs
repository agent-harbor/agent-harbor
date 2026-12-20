// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shared suite's pairing check: once a case's processes are gone, no
//! open of a file the case made is still open in the filesystem
//! (`specs/AgentHarborFS/AgentHarborFS-FsKit-Adapter.md` § Open Records).
//!
//! On FSKit every open of a regular file is an open record holding one core
//! handle, retired by the `closeItem` that pairs with it. When a process
//! exits, the kernel closes its descriptors and FSKit calls `closeItem` for
//! each, so after a case a correct adapter holds no core handle under the
//! case's directory. A record that outlives its case is a core handle still
//! open there. On interpose the daemon holds a core handle for each FD-less
//! open (and briefly for each descriptor-passing open), closed by the
//! process's close or, when the process exits without one, by the daemon
//! when the process's connection ends; so the same holds there.
//!
//! The check asks the server that holds the case's opens for the core's open
//! file handles under the case's directory (the `handles.list` control
//! request, `AgentHarborFS-Control-Messages.md` § Operations) until there
//! are none. The interpose daemon answers the check's unbound connection, a
//! daemon-scoped caller, with the detail: each handle's id, owner PID, modes
//! and path. The FSKit extension answers every caller with counts only (it
//! treats no caller of its control RPC as daemon-scoped), so
//! on FSKit a failure gives the number of handles left, by mode, under the
//! case's directory; running the case on interpose gives the detail.
//! Closes can arrive after the case's processes have exited: FSKit
//! receives `closeItem` from the kernel asynchronously, and the interpose
//! daemon closes a departed process's handles when it reads the end of its
//! connection. So the check polls, with a growing interval, until the count
//! is zero or a deadline passes, and then fails with every handle still
//! open. Filtering by the case's directory keeps other processes that touch
//! a shared mount (other cases running in parallel, Spotlight, `fseventsd`)
//! out of the answer.
//!
//! Where it runs: the interpose transport on POSIX hosts (the daemon serves
//! that case alone, so the prefix is `/`) and both FSKit backstores (the
//! case's directory, relative to the mount root). FUSE and WinFsp do not run
//! it.
//!
//! No mocks: the check talks to the real daemon socket or the real FSKit
//! extension; the unit tests at the end cover only the decisions made on a
//! reply.

use agentharborfs_proto::{HandlesCountResponse, HandlesListResponse, Request, Response};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

/// How long the check waits for the case's opens to be closed after its
/// processes exited. A correct filesystem gets there in milliseconds; the
/// margin covers a loaded host and a brief open by an indexer.
pub const CLOSE_DEADLINE: Duration = Duration::from_secs(10);

/// The first and the longest interval between two queries.
const FIRST_POLL: Duration = Duration::from_millis(10);
const LONGEST_POLL: Duration = Duration::from_millis(250);

/// The variable the interpose transport sets to the daemon's socket.
pub const INTERPOSE_SOCKET_ENV: &str = "AGENTHARBORFS_INTERPOSE_SOCKET";

/// Where the check's query goes.
#[derive(Clone, Debug)]
pub enum Channel {
    /// The interpose daemon's control socket. A connection of the check's
    /// own, so every reply on it answers the check's request.
    DaemonSocket(PathBuf),
    /// The FSKit extension's control RPC: the `user.afs.rpc` extended
    /// attribute of the mount root. The extension keeps one response per
    /// caller identity (`AgentHarborFsVolume.swift`, `setXattr`), and calls
    /// without one run under the extension's own identity
    /// (`AgentHarborFS-FsKit-Adapter.md` § Caller Identity), so a reply read
    /// back can be another client's.
    FSKitMount(PathBuf),
}

/// The pairing check of one case.
#[derive(Clone, Debug)]
pub struct PairingCheck {
    channel: Channel,
    prefix: String,
    /// What the prefix names, for messages: on FSKit the case's directory
    /// as the case sees it, and the prefix.
    label: String,
}

/// The server's answer to the check's request: the detail, which only a
/// daemon-scoped caller gets, or counts.
#[derive(Debug, PartialEq)]
pub enum Reply {
    Detail(HandlesListResponse),
    Count(HandlesCountResponse),
}

impl Reply {
    /// How many open file handles lie under the prefix.
    pub fn total(&self) -> u64 {
        match self {
            Reply::Detail(reply) => reply.total,
            Reply::Count(reply) => reply.total,
        }
    }
}

/// What one query saw.
#[derive(Debug, PartialEq)]
pub enum Observation {
    /// The reply to this check's request.
    Reply(Reply),
    /// A reply that is not to this check's request: another request's
    /// reply in a shared response slot. Described for the failure message.
    Foreign(String),
}

/// Whether a reply shows the case's opens all closed.
#[derive(Debug, PartialEq)]
pub enum Verdict {
    Closed,
    /// Opens remain; the text lists them.
    Open(String),
}

impl PairingCheck {
    /// The check of a case on the interpose transport whose commands run
    /// with `env` (the transport's environment, which names the daemon's
    /// socket). The daemon serves this case alone, so every open file
    /// handle it holds is the case's: the prefix is `/`.
    pub fn interpose(env: &HashMap<String, String>) -> Result<Self, String> {
        let socket = env.get(INTERPOSE_SOCKET_ENV).ok_or_else(|| {
            format!("the interpose transport's environment names no {INTERPOSE_SOCKET_ENV}")
        })?;
        Ok(Self {
            channel: Channel::DaemonSocket(PathBuf::from(socket)),
            prefix: "/".to_string(),
            label: "/ (the case's daemon)".to_string(),
        })
    }

    /// The check of a case whose directory is `case_dir` on the FSKit mount
    /// at `mount_root`.
    pub fn fskit(mount_root: &Path, case_dir: &Path) -> Result<Self, String> {
        let prefix = mount_relative_prefix(mount_root, case_dir)?;
        Ok(Self {
            channel: Channel::FSKitMount(mount_root.to_path_buf()),
            label: format!("{} (mount path {prefix})", case_dir.display()),
            prefix,
        })
    }

    /// The path prefix the check asks about.
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// What the prefix names, as messages give it.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// One query.
    pub fn observe(&self) -> Result<Observation, String> {
        let request = Request::handles_list(self.prefix.clone());
        match &self.channel {
            Channel::DaemonSocket(socket) => {
                classify_private_reply(&self.prefix, daemon_request(socket, request)?)
            }
            Channel::FSKitMount(mount_root) => {
                classify_shared_reply(&self.prefix, fskit_request(mount_root, &request)?)
            }
        }
    }

    /// The reply to this check's own request, waiting past replies that are
    /// not (see [`Channel::FSKitMount`]) until `deadline` has passed.
    pub async fn reply(&self, deadline: Duration) -> Result<Reply, String> {
        let start = Instant::now();
        let mut interval = FIRST_POLL;
        loop {
            match self.observe()? {
                Observation::Reply(reply) => return Ok(reply),
                Observation::Foreign(what) if start.elapsed() >= deadline => {
                    return Err(format!(
                        "no reply to handles.list {} within {deadline:?}; the last answer \
                         read back was {what}",
                        self.prefix
                    ));
                }
                Observation::Foreign(_) => {}
            }
            tokio::time::sleep(interval).await;
            interval = (interval * 2).min(LONGEST_POLL);
        }
    }

    /// Wait until no open file handle remains under the prefix, for at most
    /// `deadline`; on failure, the handles still open.
    pub async fn await_all_closed(&self, deadline: Duration) -> Result<(), String> {
        let start = Instant::now();
        let mut interval = FIRST_POLL;
        loop {
            let last = match self.observe()? {
                Observation::Reply(reply) => match verdict(&reply) {
                    Verdict::Closed => return Ok(()),
                    Verdict::Open(open) => open,
                },
                Observation::Foreign(what) => {
                    format!("no reply to this check's request; the last answer was {what}")
                }
            };
            if start.elapsed() >= deadline {
                return Err(format!(
                    "after waiting {deadline:?} for them to be closed, opens under {} were \
                     still open: {last}",
                    self.label
                ));
            }
            tokio::time::sleep(interval).await;
            interval = (interval * 2).min(LONGEST_POLL);
        }
    }
}

/// `case_dir` as a path from the root of the mount at `mount_root`: `/` for
/// the root itself, else `/` and the components below it joined by `/`.
pub fn mount_relative_prefix(mount_root: &Path, case_dir: &Path) -> Result<String, String> {
    let below = case_dir.strip_prefix(mount_root).map_err(|_| {
        format!(
            "the case directory {} is not on the mount {}",
            case_dir.display(),
            mount_root.display()
        )
    })?;
    let mut prefix = String::new();
    for component in below.components() {
        match component {
            Component::Normal(name) => {
                let name =
                    name.to_str().ok_or_else(|| format!("{} is not UTF-8", case_dir.display()))?;
                prefix.push('/');
                prefix.push_str(name);
            }
            Component::CurDir => {}
            other => {
                return Err(format!(
                    "the case directory {} has a {other:?} component below the mount",
                    case_dir.display()
                ));
            }
        }
    }
    if prefix.is_empty() {
        prefix.push('/');
    }
    Ok(prefix)
}

/// A reply on the check's own connection to the interpose daemon, a
/// daemon-scoped caller: anything but the detail reply to its request is a
/// failure of the server (an error, such as a server that predates the
/// request, a count reply, which only a caller that is not daemon-scoped
/// gets, or a reply to some other request).
pub fn classify_private_reply(prefix: &str, response: Response) -> Result<Observation, String> {
    match response {
        Response::HandlesList(reply) if reply.path_prefix == prefix.as_bytes() => {
            Ok(Observation::Reply(Reply::Detail(reply)))
        }
        Response::Error(err) => Err(format!(
            "the server refused handles.list {prefix}: {} (code {:?})",
            String::from_utf8_lossy(&err.error),
            err.code
        )),
        other => Err(format!(
            "the server answered handles.list {prefix} on a daemon-scoped connection with {}",
            describe_response(&other)
        )),
    }
}

/// A reply from the FSKit extension's response slot, which other clients
/// may share: only a count reply that echoes this check's prefix is its
/// reply. A detail reply is a failure whatever its prefix: the extension
/// must give no caller the owners and paths of other processes' opens.
/// Anything else, an error included, may be another client's, so it is not
/// taken as an answer; if it was this check's own (a server that does not
/// answer the request), the check runs out its deadline and reports it.
pub fn classify_shared_reply(prefix: &str, response: Response) -> Result<Observation, String> {
    match response {
        Response::HandlesCount(reply) if reply.path_prefix == prefix.as_bytes() => {
            Ok(Observation::Reply(Reply::Count(reply)))
        }
        Response::HandlesList(reply) => Err(format!(
            "the FSKit extension answered handles.list {} with per-handle detail (owners and \
             paths), which it must give no caller",
            String::from_utf8_lossy(&reply.path_prefix)
        )),
        other => Ok(Observation::Foreign(describe_response(&other))),
    }
}

/// Whether `reply` shows every open closed, and if not, what remains.
pub fn verdict(reply: &Reply) -> Verdict {
    match reply {
        Reply::Detail(reply) => detail_verdict(reply),
        Reply::Count(reply) => count_verdict(reply),
    }
}

/// The detail: every handle left with its id, modes, owner and path.
fn detail_verdict(reply: &HandlesListResponse) -> Verdict {
    if reply.total == 0 {
        return Verdict::Closed;
    }
    let mut text = format!("{} open file handle(s):", reply.total);
    for h in &reply.handles {
        let modes = match (h.read, h.write) {
            (true, true) => "read-write",
            (true, false) => "read-only",
            (false, true) => "write-only",
            (false, false) => "no modes",
        };
        text.push_str(&format!(
            "\n  handle {} {} owner pid {}: {}",
            h.handle,
            modes,
            h.owner,
            String::from_utf8_lossy(&h.path)
        ));
    }
    let unlisted = reply.total.saturating_sub(reply.handles.len() as u64);
    if unlisted > 0 {
        text.push_str(&format!(
            "\n  and {unlisted} more not listed (the reply has a size limit)"
        ));
    }
    Verdict::Open(text)
}

/// Counts: how many handles are left and in which modes. Where they are
/// open is not reported to this caller.
fn count_verdict(reply: &HandlesCountResponse) -> Verdict {
    if reply.total == 0 {
        return Verdict::Closed;
    }
    Verdict::Open(format!(
        "{} open file handle(s), {} open for reading and {} for writing. This channel \
         reports counts only; each handle's id, owner and path are reported to a \
         daemon-scoped caller, which the check is on the interpose transport, so run the case \
         there for the detail",
        reply.total, reply.read, reply.write
    ))
}

fn describe_response(response: &Response) -> String {
    match response {
        Response::Error(err) => format!(
            "an error: {} (code {:?})",
            String::from_utf8_lossy(&err.error),
            err.code
        ),
        Response::HandlesList(reply) => format!(
            "the handles.list detail reply for {}",
            String::from_utf8_lossy(&reply.path_prefix)
        ),
        Response::HandlesCount(reply) => format!(
            "the handles.list count reply for {}",
            String::from_utf8_lossy(&reply.path_prefix)
        ),
        other => {
            let debug = format!("{other:?}");
            let variant = debug.split(['(', ' ', '{']).next().unwrap_or("");
            format!("a {variant} reply")
        }
    }
}

/// `request` on a new connection to the interpose daemon at `socket`.
#[cfg(unix)]
fn daemon_request(socket: &Path, request: Request) -> Result<Response, String> {
    use agentharborfs_client::{AgentHarborFsClient, ClientConfig, ProcessConfig};
    let process = ProcessConfig::current_process()
        .map_err(|e| format!("describing this process to the daemon: {e:#}"))?;
    // A daemon that stops answering fails the query once the check's whole
    // deadline has passed, rather than blocking the case forever.
    let config = ClientConfig::builder("agentharborfs-shared-fs-tests", env!("CARGO_PKG_VERSION"))
        .feature("handshake")
        .process(process)
        .read_timeout(CLOSE_DEADLINE)
        .write_timeout(CLOSE_DEADLINE)
        .build()
        .map_err(|e| format!("building the control client's configuration: {e:#}"))?;
    let mut client = AgentHarborFsClient::connect(socket, &config)
        .map_err(|e| format!("connecting to the daemon at {}: {e:#}", socket.display()))?;
    client
        .send_request(request)
        .map_err(|e| format!("handles.list on the daemon at {}: {e:#}", socket.display()))
}

/// The check does not run on the Windows interpose transport.
#[cfg(not(unix))]
fn daemon_request(socket: &Path, _request: Request) -> Result<Response, String> {
    Err(format!(
        "the pairing check reaches the interpose daemon only on POSIX hosts (socket {})",
        socket.display()
    ))
}

/// `request` through the FSKit control RPC of the mount at `mount_root`:
/// set the framed request as its `user.afs.rpc` extended attribute, then
/// read the framed response back from it
/// (`AgentHarborFS-Control-Messages.md` § Transports by Platform).
#[cfg(target_os = "macos")]
fn fskit_request(mount_root: &Path, request: &Request) -> Result<Response, String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let path = CString::new(mount_root.as_os_str().as_bytes())
        .map_err(|_| format!("{} contains a NUL byte", mount_root.display()))?;
    let name = c"user.afs.rpc";
    let framed = agentharborfs_proto::framing::frame_request(request);
    let os_error = |what: &str| {
        format!(
            "{what} of user.afs.rpc on {}: {}",
            mount_root.display(),
            std::io::Error::last_os_error()
        )
    };
    // SAFETY: both strings are NUL-terminated and outlive the call; the
    // value pointer and length describe `framed`.
    let rc = unsafe {
        libc::setxattr(
            path.as_ptr(),
            name.as_ptr(),
            framed.as_ptr().cast(),
            framed.len(),
            0,
            0,
        )
    };
    if rc != 0 {
        return Err(os_error("setxattr"));
    }
    // The response can change between the size query and the read (another
    // client's request replacing a shared slot), so read into a buffer the
    // extension's largest response fits and let a short read tell the size.
    let mut buffer = vec![0u8; 8192];
    // SAFETY: as above; the buffer pointer and length describe `buffer`.
    let read = unsafe {
        libc::getxattr(
            path.as_ptr(),
            name.as_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            0,
            0,
        )
    };
    if read < 0 {
        return Err(os_error("getxattr"));
    }
    buffer.truncate(read as usize);
    agentharborfs_proto::framing::unframe_response(&buffer)
        .map_err(|e| format!("the response read back from {}: {e}", mount_root.display()))
}

#[cfg(not(target_os = "macos"))]
fn fskit_request(mount_root: &Path, _request: &Request) -> Result<Response, String> {
    Err(format!(
        "FSKit control requests need macOS (mount {})",
        mount_root.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentharborfs_proto::OpenFileHandleEntry;

    fn detail(prefix: &str, total: u64, paths: &[&str]) -> HandlesListResponse {
        HandlesListResponse {
            path_prefix: prefix.as_bytes().to_vec(),
            total,
            handles: paths
                .iter()
                .enumerate()
                .map(|(i, p)| OpenFileHandleEntry {
                    handle: i as u64 + 7,
                    owner: 4242,
                    read: true,
                    write: i == 0,
                    path: p.as_bytes().to_vec(),
                })
                .collect(),
        }
    }

    fn count(prefix: &str, total: u64, read: u64, write: u64) -> HandlesCountResponse {
        HandlesCountResponse {
            path_prefix: prefix.as_bytes().to_vec(),
            total,
            read,
            write,
        }
    }

    #[test]
    fn no_handles_is_closed() {
        assert_eq!(
            verdict(&Reply::Detail(detail("/c", 0, &[]))),
            Verdict::Closed
        );
        assert_eq!(
            verdict(&Reply::Count(count("/c", 0, 0, 0))),
            Verdict::Closed
        );
    }

    /// A reply with handles is never taken as closed, and the failure names
    /// every handle with its path, modes and owner. (A check that always
    /// passes fails this test, and the transport-level self-test
    /// `test_pairing_check_sees_held_open`.)
    #[test]
    fn a_reply_with_handles_is_open_and_lists_them() {
        let Verdict::Open(text) = verdict(&Reply::Detail(detail("/c", 2, &["/c/a", "/c/sub/b"])))
        else {
            panic!("a reply with two handles must not be closed");
        };
        assert!(text.starts_with("2 open file handle(s):"), "{text}");
        assert!(
            text.contains("handle 7 read-write owner pid 4242: /c/a"),
            "{text}"
        );
        assert!(
            text.contains("handle 8 read-only owner pid 4242: /c/sub/b"),
            "{text}"
        );
        assert!(!text.contains("more not listed"), "{text}");
    }

    /// On FSKit the reply is counts: a count above zero is never taken as
    /// closed, and the failure gives the count by mode and says where the
    /// detail is reported. (A check that always passes fails this test.)
    #[test]
    fn a_count_above_zero_is_open_and_gives_the_count() {
        let Verdict::Open(text) = verdict(&Reply::Count(count("/c", 3, 2, 1))) else {
            panic!("a count of three must not be closed");
        };
        assert!(
            text.starts_with("3 open file handle(s), 2 open for reading and 1 for writing."),
            "{text}"
        );
        assert!(text.contains("interpose"), "{text}");
    }

    #[test]
    fn handles_beyond_the_listed_ones_are_counted() {
        let Verdict::Open(text) = verdict(&Reply::Detail(detail("/c", 5, &["/c/a"]))) else {
            panic!("open");
        };
        assert!(text.contains("and 4 more not listed"), "{text}");
        // Even a reply that lists none, because none fit, is open.
        assert!(matches!(
            verdict(&Reply::Detail(detail("/c", 3, &[]))),
            Verdict::Open(_)
        ));
    }

    #[test]
    fn only_a_count_reply_echoing_the_prefix_is_the_checks_on_a_shared_slot() {
        assert_eq!(
            classify_shared_reply("/c", Response::HandlesCount(count("/c", 0, 0, 0))),
            Ok(Observation::Reply(Reply::Count(count("/c", 0, 0, 0))))
        );
        // Another case's reply, an error and another request's reply are
        // not answers: none of them can make the check pass.
        assert!(matches!(
            classify_shared_reply("/c", Response::HandlesCount(count("/d", 0, 0, 0))),
            Ok(Observation::Foreign(_))
        ));
        assert!(matches!(
            classify_shared_reply("/c", Response::error("nope".into(), Some(95))),
            Ok(Observation::Foreign(_))
        ));
        assert!(matches!(
            classify_shared_reply("/c", Response::snapshot_delete(b"s".to_vec(), 0)),
            Ok(Observation::Foreign(_))
        ));
    }

    /// The FSKit extension must give no caller the detail; a detail reply
    /// there fails the check, whoever's it was.
    #[test]
    fn a_detail_reply_on_the_shared_slot_is_a_failure() {
        for prefix in ["/c", "/d"] {
            let refused =
                classify_shared_reply("/c", Response::HandlesList(detail(prefix, 0, &[])))
                    .unwrap_err();
            assert!(refused.contains("per-handle detail"), "{refused}");
        }
    }

    #[test]
    fn on_a_private_connection_anything_but_the_detail_reply_is_a_failure() {
        assert_eq!(
            classify_private_reply("/", Response::HandlesList(detail("/", 1, &["/x"]))),
            Ok(Observation::Reply(Reply::Detail(detail("/", 1, &["/x"]))))
        );
        let refused =
            classify_private_reply("/", Response::error("unsupported request".into(), Some(3)))
                .unwrap_err();
        assert!(refused.contains("unsupported request"), "{refused}");
        assert!(classify_private_reply("/", Response::HandlesList(detail("/x", 0, &[]))).is_err());
        assert!(classify_private_reply("/", Response::HandlesCount(count("/", 0, 0, 0))).is_err());
    }

    #[test]
    fn the_prefix_is_the_case_directory_from_the_mount_root() {
        let root = Path::new("/Users/u/.cache/agent-harbor/fskit_mount");
        assert_eq!(mount_relative_prefix(root, root).unwrap(), "/");
        assert_eq!(
            mount_relative_prefix(root, &root.join("test_12_3")).unwrap(),
            "/test_12_3"
        );
        assert_eq!(
            mount_relative_prefix(root, &root.join("a").join("b")).unwrap(),
            "/a/b"
        );
        assert!(mount_relative_prefix(root, Path::new("/elsewhere")).is_err());
    }

    /// On FSKit a failure names the case's directory, and the prefix.
    #[test]
    fn the_fskit_check_is_labelled_with_the_case_directory() {
        let root = Path::new("/Users/u/.cache/agent-harbor/fskit_mount");
        let check = PairingCheck::fskit(root, &root.join("test_12_3")).unwrap();
        assert_eq!(check.prefix(), "/test_12_3");
        assert_eq!(
            check.label(),
            "/Users/u/.cache/agent-harbor/fskit_mount/test_12_3 (mount path /test_12_3)"
        );
    }
}
