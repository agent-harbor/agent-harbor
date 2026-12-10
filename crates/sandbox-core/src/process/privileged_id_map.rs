// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The privileged id mapping: the root snapshots daemon
//! (`ah-fs-snapshots-daemon`) writes the maps of the sandbox's user
//! namespace, so the sandbox can drop the caller's supplementary groups.
//!
//! A process may write a user namespace's `gid_map` without `CAP_SETGID`
//! over the namespace's parent only after it wrote `deny` to the namespace's
//! `setgroups`, and then no process in the namespace can ever change its
//! supplementary groups (user_namespaces(7), "The /proc/\[pid\]/setgroups
//! file": <https://man7.org/linux/man-pages/man7/user_namespaces.7.html>). A
//! launcher that maps the namespace itself therefore leaves its workload every
//! group of the caller (`docker`, `wheel`, `agent-harbor`, ...): inside they
//! show as the overflow gid, and the kernel still grants what they grant. The
//! daemon may leave `setgroups` allowed. It maps only the caller's uid and its
//! primary gid, each alone (`ah_fs_snapshots_daemon`'s `user_namespace_map`
//! module has its rules), and the sandbox's first child then keeps that gid
//! as its only supplementary group before anything else runs in the
//! namespace (`ProcessManager::setup_namespaces_in_child_with_sync`); with
//! nothing else mapped, no process in the sandbox can take another group
//! back. No setuid helper is involved.
//!
//! The daemon is optional. Where it is not installed or not reachable (the
//! caller is not in its access group), where it predates this request, or
//! where it refuses (the caller is itself in a user namespace, say), the
//! launch maps the namespace as before, and the groups stay. What it then
//! does is the launch's [`SupplementaryGroupsPolicy`] ([`Fallback`]): it
//! refuses to start when one of the groups that stay is sensitive
//! ([`DEFAULT_SENSITIVE_GROUPS`]), unless the launch opted out, and
//! otherwise logs a warning that the groups stay ([`FALLBACK_WARNING`]).
//!
//! The daemon's protocol is a big-endian `u32` length and an SSZ union per
//! message, one request per connection. The request is written here by hand
//! rather than through `ah_fs_snapshots_daemon::client`, whose crate depends
//! on most of the workspace; `ah_fs_snapshots_daemon`'s
//! `request_ssz_map_sandbox_user_namespace_layout` test pins the same bytes.

use std::ffi::OsStr;
use std::io::{Read as _, Write as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tracing::warn;

/// What a launch logs when it maps the namespace without the daemon, before
/// the reason.
pub(crate) const FALLBACK_WARNING: &str = "The sandbox keeps the caller's supplementary groups: \
     its user namespace is mapped without the root snapshots daemon, with setgroups denied";

/// The supplementary groups a sandbox refuses to keep unless its launch
/// opts out ([`SupplementaryGroupsPolicy`]): on a typical host each lets its
/// members out of a sandbox or up to root (a container engine's or a
/// hypervisor's socket or device, `sudo`, raw disks, every log, Agent
/// Harbor's own daemons).
pub const DEFAULT_SENSITIVE_GROUPS: [&str; 12] = [
    "agent-harbor",
    "docker",
    "podman",
    "libvirt",
    "kvm",
    "wheel",
    "sudo",
    "adm",
    "disk",
    "systemd-journal",
    "lxd",
    "incus-admin",
];

/// Set to `1` or `true` in a launcher's environment, it opts the launch out
/// of refusing to keep sensitive groups, like
/// [`SupplementaryGroupsPolicy::keep_sensitive_groups`]; the launch says so
/// in its warning.
pub const KEEP_SENSITIVE_GROUPS_ENV: &str = "AH_SANDBOX_KEEP_SENSITIVE_GROUPS";

/// What a launch does with the caller's supplementary groups when its user
/// namespace is mapped without the root snapshots daemon, so that they stay
/// in the sandbox (the module documentation says why).
///
/// By default it refuses to start when one of them is sensitive (any of
/// [`DEFAULT_SENSITIVE_GROUPS`]) and otherwise starts with a warning. The
/// caller's primary gid is its identity, mapped in every sandbox, and never
/// counts.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SupplementaryGroupsPolicy {
    /// Group names or numeric gids.
    sensitive_groups: Vec<String>,
    /// Start a sandbox that keeps sensitive groups, with a warning that
    /// names them, rather than refuse.
    keep_sensitive_groups: bool,
}

impl Default for SupplementaryGroupsPolicy {
    fn default() -> Self {
        Self {
            sensitive_groups: DEFAULT_SENSITIVE_GROUPS
                .iter()
                .map(|&group| group.to_string())
                .collect(),
            keep_sensitive_groups: false,
        }
    }
}

impl SupplementaryGroupsPolicy {
    /// Replace the sensitive groups: names, resolved through the host's
    /// group database when the sandbox starts (a name the host does not
    /// know is no group the caller can hold), or numeric gids.
    pub fn with_sensitive_groups<I, S>(mut self, groups: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.sensitive_groups = groups.into_iter().map(Into::into).collect();
        self
    }

    /// Opt out (`true`) of refusing to start a sandbox that keeps sensitive
    /// groups: it starts, and the warning names them and the opt-out.
    pub fn keep_sensitive_groups(mut self, keep: bool) -> Self {
        self.keep_sensitive_groups = keep;
        self
    }

    /// The sensitive groups, as given.
    pub fn sensitive_groups(&self) -> &[String] {
        &self.sensitive_groups
    }

    /// Whether the launch opted out of refusing sensitive groups.
    pub fn keeps_sensitive_groups(&self) -> bool {
        self.keep_sensitive_groups
    }
}

/// Whether a [`KEEP_SENSITIVE_GROUPS_ENV`] value opts out.
pub(crate) fn opt_out_requested(value: Option<&OsStr>) -> bool {
    value
        .and_then(OsStr::to_str)
        .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
}

/// How a caller whose launch refused to keep its sensitive groups starts
/// one (the end of the refusal).
const REFUSAL_HINT: &str = "start the root snapshots daemon (ah-fs-snapshots-daemon), or \
     update it, and join its access group, so it maps the sandbox's user namespace; or leave \
     those groups; or opt out, which keeps them (SupplementaryGroupsPolicy::\
     keep_sensitive_groups, or AH_SANDBOX_KEEP_SENSITIVE_GROUPS=1)";

/// What a launch does when the caller's supplementary groups stay in its
/// sandbox (the daemon did not map its namespace), decided before it forks
/// from the launch's [`SupplementaryGroupsPolicy`] ([`Fallback::for_launch`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fallback {
    held: Held,
    keep_sensitive_groups: bool,
}

/// The caller's supplementary groups other than its primary gid.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Held {
    /// None: nothing stays.
    Nothing,
    /// Some, and these of them are sensitive (`docker (gid 996)`,
    /// `gid 61235`, ...).
    Groups { sensitive: Vec<String> },
    /// Unknown: the groups, or a sensitive group's gid, could not be read;
    /// the reason.
    Unknown(String),
}

impl Fallback {
    /// The fallback for a caller with primary `gid` and supplementary
    /// `groups` (`None`: unreadable), under `policy`. `opted_out_by_env` is
    /// the [`KEEP_SENSITIVE_GROUPS_ENV`] opt-out. Names are resolved through
    /// the host's group database.
    pub(crate) fn for_launch(
        policy: &SupplementaryGroupsPolicy,
        opted_out_by_env: bool,
        gid: u32,
        groups: Option<&[u32]>,
    ) -> Self {
        Self::resolved(policy, opted_out_by_env, gid, groups, |name| {
            nix::unistd::Group::from_name(name)
                .map(|group| group.map(|group| group.gid.as_raw()))
                .map_err(|e| e.to_string())
        })
    }

    /// [`Fallback::for_launch`], with `resolve` turning a group name into
    /// its gid (`Ok(None)`: no such group).
    fn resolved(
        policy: &SupplementaryGroupsPolicy,
        opted_out_by_env: bool,
        gid: u32,
        groups: Option<&[u32]>,
        resolve: impl Fn(&str) -> Result<Option<u32>, String>,
    ) -> Self {
        let keep_sensitive_groups = policy.keep_sensitive_groups || opted_out_by_env;
        let held = match groups {
            None => Held::Unknown("the caller's supplementary groups could not be read".into()),
            Some(groups) => {
                let others: Vec<u32> =
                    groups.iter().copied().filter(|&group| group != gid).collect();
                if others.is_empty() {
                    Held::Nothing
                } else {
                    sensitive_among(&others, &policy.sensitive_groups, resolve)
                }
            }
        };
        Self {
            held,
            keep_sensitive_groups,
        }
    }

    /// The caller's supplementary groups stay in the sandbox, for `reason`.
    /// `Err` (the launch must refuse to start) when a sensitive one stays,
    /// or one may, and the launch did not opt out; otherwise a warning says
    /// that they stay, and names the sensitive ones a launch that opted out
    /// keeps.
    pub(crate) fn groups_stay(&self, reason: &str) -> Result<(), String> {
        let sensitive = match &self.held {
            Held::Nothing => return Ok(()),
            Held::Groups { sensitive } if sensitive.is_empty() => {
                warn!(reason = %reason, "{FALLBACK_WARNING}");
                return Ok(());
            }
            Held::Groups { sensitive } => sensitive.join(", "),
            Held::Unknown(why) => format!("unknown: {why}"),
        };
        if !self.keep_sensitive_groups {
            return Err(format!(
                "refusing to start a sandbox that would keep the caller's sensitive \
                 supplementary groups ({sensitive}): its user namespace would be mapped without \
                 the root snapshots daemon ({reason}); {REFUSAL_HINT}"
            ));
        }
        warn!(
            reason = %reason,
            sensitive_groups = %sensitive,
            "{FALLBACK_WARNING}, the sensitive ones too: the launch opted out of refusing them \
             (keep_sensitive_groups)"
        );
        Ok(())
    }
}

/// The sensitive groups (`sensitive`, names or gids) among `others`, the
/// caller's supplementary groups but its primary gid.
fn sensitive_among(
    others: &[u32],
    sensitive: &[String],
    resolve: impl Fn(&str) -> Result<Option<u32>, String>,
) -> Held {
    let mut held = Vec::new();
    for entry in sensitive {
        let entry = entry.trim();
        let (gid, label) = match entry.parse::<u32>() {
            Ok(gid) => (gid, format!("gid {gid}")),
            Err(_) => match resolve(entry) {
                Ok(Some(gid)) => (gid, format!("{entry} (gid {gid})")),
                // Not a group of this host: nobody holds it.
                Ok(None) => continue,
                Err(e) => {
                    return Held::Unknown(format!("cannot resolve the group {entry:?}: {e}"));
                }
            },
        };
        if others.contains(&gid) && !held.contains(&label) {
            held.push(label);
        }
    }
    Held::Groups { sensitive: held }
}

/// `Request::MapSandboxUserNamespace`'s union selector.
const MAP_REQUEST_SELECTOR: u8 = 37;
/// `Response::Success`'s and `Response::Error`'s union selectors.
const RESPONSE_SUCCESS: u8 = 0;
const RESPONSE_ERROR: u8 = 4;
/// The longest answer read: an error message is short.
const MAX_RESPONSE: u32 = 64 * 1024;
/// How long a launch waits for the daemon before it maps without it.
const TIMEOUT: Duration = Duration::from_secs(5);

/// Whether and how a launch asks the daemon to map its user namespace,
/// decided before it forks ([`Plan::for_launch`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Plan {
    /// The caller holds no group but its primary gid, so a namespace mapped
    /// without the daemon keeps nothing more: the daemon is not asked.
    NothingToDrop,
    /// Ask the daemon at `socket` to map the caller's uid and primary gid to
    /// `inside_uid` and `inside_gid`.
    Ask {
        socket: PathBuf,
        inside_uid: u32,
        inside_gid: u32,
    },
    /// The maps the launch was asked for are not the daemon's to write
    /// ([`single_id_maps`]): the launch writes them itself.
    Unsupported,
}

/// What a launch does about the caller's supplementary groups when it maps
/// its user namespace, decided before it forks: whether it asks the daemon to
/// map the namespace ([`Plan`]), and what it does where the groups stay
/// ([`Fallback`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GroupsMapping {
    pub(crate) plan: Plan,
    pub(crate) fallback: Fallback,
}

/// What came of [`Plan::map`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The daemon wrote both maps, with `setgroups` allowed.
    Mapped,
    /// The daemon was not asked: there is nothing to drop.
    NotAsked,
    /// The daemon did not map the namespace, for this reason: the launch
    /// maps it itself and keeps the caller's groups.
    Refused(String),
}

impl Plan {
    /// The plan of a launch that maps its namespace with `uid_map` and
    /// `gid_map` (`None` for its defaults), for a caller with these `uid`,
    /// `gid` and supplementary `groups` (`None` when they could not be read:
    /// [`caller_groups`]). `socket` resolves the daemon's socket; it is
    /// called only when the daemon is to be asked.
    pub(crate) fn for_launch(
        uid_map: Option<&str>,
        gid_map: Option<&str>,
        uid: u32,
        gid: u32,
        groups: Option<&[u32]>,
        socket: impl FnOnce() -> PathBuf,
    ) -> Plan {
        // Groups that could not be read may hold anything: ask.
        if groups.is_some_and(|groups| groups.iter().all(|&group| group == gid)) {
            return Plan::NothingToDrop;
        }
        match single_id_maps(uid_map, gid_map, uid, gid) {
            Some((inside_uid, inside_gid)) => Plan::Ask {
                socket: socket(),
                inside_uid,
                inside_gid,
            },
            None => Plan::Unsupported,
        }
    }

    /// Ask the daemon to map the user namespace of `pid`, the sandbox's
    /// first child, for the caller `uid` / `gid`.
    pub(crate) fn map(&self, pid: u32, uid: u32, gid: u32) -> Outcome {
        match self {
            Plan::NothingToDrop => Outcome::NotAsked,
            Plan::Unsupported => Outcome::Refused(
                "the maps asked for are not the caller's own uid and primary gid, one id each, \
                 which is all the daemon maps"
                    .to_string(),
            ),
            Plan::Ask {
                socket,
                inside_uid,
                inside_gid,
            } => {
                let request = MapRequest {
                    pid,
                    uid,
                    gid,
                    inside_uid: *inside_uid,
                    inside_gid: *inside_gid,
                };
                match request_map(socket, &request) {
                    Ok(()) => Outcome::Mapped,
                    Err(reason) => Outcome::Refused(reason),
                }
            }
        }
    }
}

/// The supplementary groups of the calling process, which the sandbox's
/// first child inherits; `None` when they cannot be read.
pub(crate) fn caller_groups() -> Option<Vec<u32>> {
    nix::unistd::getgroups()
        .ok()
        .map(|groups| groups.into_iter().map(nix::unistd::Gid::as_raw).collect())
}

/// What a launch asks the daemon to map: the caller's `uid` and primary
/// `gid` (outside the namespace), to `inside_uid` and `inside_gid`, in the
/// user namespace of process `pid`, the sandbox's first child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MapRequest {
    pub(crate) pid: u32,
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    pub(crate) inside_uid: u32,
    pub(crate) inside_gid: u32,
}

impl MapRequest {
    /// The request as the daemon reads it: the length, then the SSZ union,
    /// i.e. the selector and the five fields as little-endian `u32`s, which
    /// are all fixed-size and so need no offsets
    /// (<https://github.com/ethereum/consensus-specs/blob/dev/ssz/simple-serialize.md>).
    pub(crate) fn frame(&self) -> Vec<u8> {
        let fields = [
            self.pid,
            self.uid,
            self.gid,
            self.inside_uid,
            self.inside_gid,
        ];
        let body_len = 1 + 4 * fields.len();
        let mut frame = Vec::with_capacity(4 + body_len);
        frame.extend_from_slice(&(body_len as u32).to_be_bytes());
        frame.push(MAP_REQUEST_SELECTOR);
        for field in fields {
            frame.extend_from_slice(&field.to_le_bytes());
        }
        frame
    }
}

/// The ids inside the namespace to which the daemon maps the caller's own
/// `uid` and `gid`, for the maps a launch was asked for: `(inside_uid,
/// inside_gid)`. No maps at all are the caller's ids to themselves (the
/// launch's default); a missing one of two is `0 <id> 1`, as the launch
/// writes it. `None` for maps the daemon does not write: another outside id,
/// a count above one, more than one line.
pub(crate) fn single_id_maps(
    uid_map: Option<&str>,
    gid_map: Option<&str>,
    uid: u32,
    gid: u32,
) -> Option<(u32, u32)> {
    if uid_map.is_none() && gid_map.is_none() {
        return Some((uid, gid));
    }
    let uid_default = format!("0 {uid} 1");
    let gid_default = format!("0 {gid} 1");
    Some((
        inside_id_of_a_single_line(uid_map.unwrap_or(&uid_default), uid)?,
        inside_id_of_a_single_line(gid_map.unwrap_or(&gid_default), gid)?,
    ))
}

/// The inside id of `map` when it is one line `<inside> <outside> 1`.
fn inside_id_of_a_single_line(map: &str, outside: u32) -> Option<u32> {
    let mut lines = map.lines().filter(|line| !line.trim().is_empty());
    let line = lines.next()?;
    if lines.next().is_some() {
        return None;
    }
    let fields: Vec<u32> =
        line.split_whitespace().map(|field| field.parse().ok()).collect::<Option<_>>()?;
    match fields[..] {
        [inside, mapped, 1] if mapped == outside => Some(inside),
        _ => None,
    }
}

/// Ask the daemon at `socket` to map `request`'s namespace. `Ok` once the
/// daemon wrote both maps; `Err` says why it did not, and then it wrote
/// nothing unless it failed between its two writes (and the launch's own
/// mapping then fails too).
pub(crate) fn request_map(socket: &Path, request: &MapRequest) -> Result<(), String> {
    validate_trusted_socket(socket)?;
    let mut stream = UnixStream::connect(socket)
        .map_err(|e| format!("cannot connect to the daemon at {}: {e}", socket.display()))?;
    stream
        .set_read_timeout(Some(TIMEOUT))
        .and_then(|()| stream.set_write_timeout(Some(TIMEOUT)))
        .map_err(|e| format!("cannot set the daemon socket's timeouts: {e}"))?;
    stream
        .write_all(&request.frame())
        .map_err(|e| format!("cannot send the request to the daemon: {e}"))?;
    let mut length = [0u8; 4];
    match stream.read_exact(&mut length) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            return Err(format!(
                "the daemon at {} closed the connection unanswered: it predates the request \
                 (update it)",
                socket.display()
            ));
        }
        Err(e) => return Err(format!("no answer from the daemon: {e}")),
    }
    let length = u32::from_be_bytes(length);
    if length == 0 || length > MAX_RESPONSE {
        return Err(format!("the daemon answered with a {length}-byte message"));
    }
    let mut body = vec![0u8; length as usize];
    stream
        .read_exact(&mut body)
        .map_err(|e| format!("cannot read the daemon's answer: {e}"))?;
    match body.split_first() {
        Some((&RESPONSE_SUCCESS, _)) => Ok(()),
        Some((&RESPONSE_ERROR, message)) => Err(String::from_utf8_lossy(message).into_owned()),
        _ => Err(format!(
            "the daemon gave an unexpected answer (selector {:?})",
            body.first()
        )),
    }
}

/// Refuse a socket another local user could have put in the daemon's
/// place, as every client of the daemon does
/// (`ah_fs_snapshots_daemon::client`): the socket and its directory must
/// belong to the caller or to root, the socket must not be writable by
/// others, and the directory not by its group or others. A false daemon
/// could only make the launch fail: the namespace it did not map, or mapped
/// with `setgroups` denied, makes the first child's setup abort.
fn validate_trusted_socket(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};

    let own_uid = nix::unistd::getuid().as_raw();
    let trusted = |uid: u32| uid == own_uid || uid == 0;
    let socket = std::fs::symlink_metadata(path)
        .map_err(|e| format!("no daemon socket at {}: {e}", path.display()))?;
    if !socket.file_type().is_socket() {
        return Err(format!("{} is not a socket", path.display()));
    }
    if !trusted(socket.uid()) || socket.mode() & 0o002 != 0 {
        return Err(format!(
            "the daemon socket {} is not trusted (owner uid {}, mode {:o})",
            path.display(),
            socket.uid(),
            socket.mode() & 0o7777
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| format!("the daemon socket {} has no directory", path.display()))?;
    let directory = std::fs::symlink_metadata(parent)
        .map_err(|e| format!("cannot inspect {}: {e}", parent.display()))?;
    if !directory.is_dir() || !trusted(directory.uid()) || directory.mode() & 0o022 != 0 {
        return Err(format!(
            "the daemon socket's directory {} is not trusted (owner uid {}, mode {:o})",
            parent.display(),
            directory.uid(),
            directory.mode() & 0o7777
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The frame is what the daemon decodes: its own encoding of the same
    /// request (`ah_fs_snapshots_daemon::types`), after the length.
    #[test]
    fn the_supplementary_groups_request_frame_is_the_daemons_encoding() {
        use ssz::Encode as _;

        let request = MapRequest {
            pid: 0x0403_0201,
            uid: 1000,
            gid: 100,
            inside_uid: 0,
            inside_gid: 0x0102_0304,
        };
        let daemon = ah_fs_snapshots_daemon::types::Request::MapSandboxUserNamespace(
            ah_fs_snapshots_daemon::types::SandboxUserNamespaceMapRequest {
                pid: request.pid,
                uid: request.uid,
                gid: request.gid,
                inside_uid: request.inside_uid,
                inside_gid: request.inside_gid,
            },
        )
        .as_ssz_bytes();
        let frame = request.frame();
        assert_eq!(frame[..4], (daemon.len() as u32).to_be_bytes());
        assert_eq!(frame[4..], daemon[..]);
    }

    /// Only maps of the caller's own ids, one line each with a count of one,
    /// are the daemon's to write; no maps at all are the identity.
    #[test]
    fn the_daemon_writes_only_single_line_maps_of_the_callers_own_groups_and_ids() {
        assert_eq!(single_id_maps(None, None, 1000, 100), Some((1000, 100)));
        assert_eq!(
            single_id_maps(Some("1000 1000 1"), Some("100 100 1"), 1000, 100),
            Some((1000, 100))
        );
        assert_eq!(
            single_id_maps(Some("0 1000 1\n"), Some("  0   100   1 "), 1000, 100),
            Some((0, 0))
        );
        // A missing one of two is written as `0 <id> 1`.
        assert_eq!(
            single_id_maps(Some("1000 1000 1"), None, 1000, 100),
            Some((1000, 0))
        );
        for (uid_map, gid_map) in [
            // Another outside uid or gid.
            ("1001 1001 1", "100 100 1"),
            ("1000 1000 1", "27 27 1"),
            // A range.
            ("1000 1000 2", "100 100 1"),
            ("1000 1000 1", "100 100 65536"),
            // Two lines.
            ("0 100000 1\n1000 1000 1", "100 100 1"),
            ("1000 1000 1", "0 100000 1\n100 100 1"),
            // Not a map.
            ("1000 1000", "100 100 1"),
            ("", "100 100 1"),
        ] {
            assert_eq!(
                single_id_maps(Some(uid_map), Some(gid_map), 1000, 100),
                None,
                "{uid_map:?} / {gid_map:?}"
            );
        }
    }

    /// The daemon is asked only when the caller holds a group the launch's
    /// own mapping would keep, and only for maps it writes; the socket is
    /// resolved only then.
    #[test]
    fn the_daemon_is_asked_only_when_supplementary_groups_would_stay() {
        let socket = || PathBuf::from("/run/daemon.sock");
        let unresolved = || -> PathBuf { panic!("the socket must not be resolved") };
        assert_eq!(
            Plan::for_launch(None, None, 1000, 100, Some(&[]), unresolved),
            Plan::NothingToDrop
        );
        assert_eq!(
            Plan::for_launch(None, None, 1000, 100, Some(&[100]), unresolved),
            Plan::NothingToDrop
        );
        assert_eq!(
            Plan::for_launch(None, None, 1000, 100, Some(&[100, 27]), socket),
            Plan::Ask {
                socket: socket(),
                inside_uid: 1000,
                inside_gid: 100,
            }
        );
        assert_eq!(
            Plan::for_launch(Some("0 1000 1"), Some("0 100 1"), 1000, 100, None, socket),
            Plan::Ask {
                socket: socket(),
                inside_uid: 0,
                inside_gid: 0,
            }
        );
        let unsupported = Plan::for_launch(
            Some("0 100000 65536"),
            Some("0 100000 65536"),
            1000,
            100,
            Some(&[100, 27]),
            unresolved,
        );
        assert_eq!(unsupported, Plan::Unsupported);
        assert!(matches!(
            unsupported.map(1, 1000, 100),
            Outcome::Refused(reason) if reason.contains("all the daemon maps")
        ));
        assert_eq!(Plan::NothingToDrop.map(1, 1000, 100), Outcome::NotAsked);
    }

    /// The default sensitive groups are the reviewed list, and a launch
    /// refuses to keep one of them unless it opted out.
    #[test]
    fn a_launch_refuses_to_keep_sensitive_groups_unless_it_opts_out() {
        assert_eq!(
            SupplementaryGroupsPolicy::default().sensitive_groups(),
            [
                "agent-harbor",
                "docker",
                "podman",
                "libvirt",
                "kvm",
                "wheel",
                "sudo",
                "adm",
                "disk",
                "systemd-journal",
                "lxd",
                "incus-admin",
            ]
        );
        assert!(!SupplementaryGroupsPolicy::default().keeps_sensitive_groups());
        // This host's group database, as the tests see it.
        let resolve = |name: &str| -> Result<Option<u32>, String> {
            Ok(match name {
                "docker" => Some(996),
                "wheel" => Some(10),
                _ => None,
            })
        };
        let default = SupplementaryGroupsPolicy::default();
        let fallback = |policy: &SupplementaryGroupsPolicy, env: bool, gid: u32, groups: &[u32]| {
            Fallback::resolved(policy, env, gid, Some(groups), resolve)
        };

        let refusal = fallback(&default, false, 100, &[100, 996, 61235])
            .groups_stay("no daemon")
            .expect_err("docker stays");
        assert!(
            refusal.contains("refusing to start")
                && refusal.contains("docker (gid 996)")
                && refusal.contains("no daemon")
                && refusal.contains(KEEP_SENSITIVE_GROUPS_ENV),
            "{refusal}"
        );
        // The opt-out, by the policy or by the environment.
        let opted_out = default.clone().keep_sensitive_groups(true);
        assert!(opted_out.keeps_sensitive_groups());
        assert_eq!(
            fallback(&opted_out, false, 100, &[100, 996]).groups_stay("no daemon"),
            Ok(())
        );
        assert_eq!(
            fallback(&default, true, 100, &[100, 996]).groups_stay("no daemon"),
            Ok(())
        );
        // Groups that are not sensitive stay with a warning.
        assert_eq!(
            fallback(&default, false, 100, &[100, 61235]).groups_stay("no daemon"),
            Ok(())
        );
        // The primary gid never counts, nor a caller with no other group.
        assert_eq!(
            fallback(&default, false, 996, &[996, 61235]).groups_stay("no daemon"),
            Ok(())
        );
        assert_eq!(fallback(&default, false, 100, &[100]).held, Held::Nothing);
        // A numeric entry is a gid.
        let numeric = SupplementaryGroupsPolicy::default().with_sensitive_groups(["61235"]);
        let refusal = fallback(&numeric, false, 100, &[100, 996, 61235])
            .groups_stay("no daemon")
            .expect_err("gid 61235 stays");
        assert!(
            refusal.contains("(gid 61235)") && !refusal.contains("docker"),
            "{refusal}"
        );
        // Groups that cannot be read, or a sensitive group that cannot be
        // resolved, may be sensitive: refused.
        let unknown = Fallback::resolved(&default, false, 100, None, resolve);
        assert!(unknown.groups_stay("no daemon").is_err());
        let broken = Fallback::resolved(&default, false, 100, Some(&[100, 61235]), |_| {
            Err("NSS is down".to_string())
        });
        let refusal = broken.groups_stay("no daemon").expect_err("unresolved");
        assert!(refusal.contains("NSS is down"), "{refusal}");
    }

    /// Only `1` and `true` in the environment opt out.
    #[test]
    fn only_an_explicit_value_opts_out_of_refusing_sensitive_groups() {
        for value in ["1", "true", "TRUE"] {
            assert!(opt_out_requested(Some(OsStr::new(value))), "{value}");
        }
        for value in ["", "0", "false", "yes", " 1"] {
            assert!(!opt_out_requested(Some(OsStr::new(value))), "{value:?}");
        }
        assert!(!opt_out_requested(None));
    }

    /// A socket that is missing, or that another user could have planted,
    /// is not asked.
    #[test]
    fn an_untrusted_or_missing_socket_is_not_asked_to_map_groups() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().expect("tempdir");
        let request = MapRequest {
            pid: 1,
            uid: 0,
            gid: 0,
            inside_uid: 0,
            inside_gid: 0,
        };
        let missing = dir.path().join("missing");
        assert!(request_map(&missing, &request).is_err());

        let socket = dir.path().join("socket");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o666)).expect("chmod");
        let refusal = request_map(&socket, &request).expect_err("world-writable socket");
        assert!(refusal.contains("not trusted"), "{refusal}");

        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o777))
            .expect("chmod");
        let refusal = request_map(&socket, &request).expect_err("replaceable directory");
        assert!(refusal.contains("not trusted"), "{refusal}");
    }
}
