// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M13 — resolving *which* user an agent session runs as.
//!
//! The low-level vocabulary and the fail-closed spawn guard live in
//! [`ah_core::session_identity`]; this module is the **policy** half: it
//! implements the three decided sources, in the decided precedence, and
//! records which one applied.
//!
//! ```text
//! 1. Configuration           `agent-session-user`, any layer          authoritative
//! 2. The requesting user     local request, token duplication         unambiguous
//! 3. The workspace owner     remote request, inferred                 a GUESS
//! ```
//!
//! The ordering is by decreasing certainty and it is strict: an explicit
//! configuration value ends the search, and nothing below it is
//! consulted. Step 3 is explicitly a guess, so it is logged as one
//! (`inferred = true`, and the words "INFERRED (a guess)" in the record
//! line), and when it cannot be made the resolution **fails closed** —
//! it never degrades to "run as the service account".
//!
//! ## Why a remote requester cannot use step 2
//!
//! Step 2 is cheap and credential-free precisely because the requester
//! is *here*: on Windows their logon session already exists, so
//! `WTSQueryUserToken` hands the service a primary token for them with
//! no password stored anywhere. A remote principal has no logon session
//! on this host, so there is no token to duplicate — the only
//! alternatives would be `LogonUser` with a stored credential (which
//! M13 rules out) or a guess. Hence step 3.
//!
//! ## Unix
//!
//! On Unix a daemon does not run as a machine-omnipotent account by
//! construction and the privilege drop already has an answer —
//! `ah server drop-privs-exec`, driven by
//! `in_vm_local_services::should_drop_to_agent`. M13 does not change
//! that path: the only Unix-visible change is that `agent-session-user`,
//! when set, replaces the hard-coded `agent` account the SC21 wrapper
//! drops to. With the key unset — today's universe — the Unix behaviour
//! is byte-for-byte what it was.

use std::path::{Path, PathBuf};

use ah_core::session_identity::{
    PrivilegedPrincipal, ResolvedSessionIdentity, SessionIdentityError, SessionIdentitySource,
    SpawnIdentity, privileged_principal, service_account_kind,
};
use tracing::{info, warn};

/// Where an `ExecuteAgent` request came from.
///
/// This is a property of the **transport**, deliberately not of the
/// request payload: a payload field naming the requester would be
/// attacker-controlled, and the whole point of step 2 is that the
/// requester is identifiable *by this machine* rather than by their own
/// say-so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestOrigin {
    /// The request arrived from this host.
    ///
    /// `requester` is the peer's OS account name when the transport
    /// identified it (Windows: the named pipe's client token; Unix:
    /// `SO_PEERCRED`). `None` means "local, but the transport did not
    /// name the peer" — the resolver then falls back to the machine's
    /// active console session, which is the only other credential-free
    /// answer to "who is asking".
    Local { requester: Option<String> },
    /// The request arrived over the enrollment channel from the remote
    /// server. There is no local logon session to duplicate.
    Remote {
        /// The remote principal, when the channel names one. Used only
        /// for the log line — it is not an OS account on this host.
        principal: Option<String>,
    },
}

impl Default for RequestOrigin {
    /// The daemon's own default is `Remote`.
    ///
    /// [`crate::server::in_vm_local_services::InVmLocalServices`] answers
    /// `ExecuteAgent` pull-RPCs that arrive over the enrollment QUIC
    /// channel from the remote server, so "remote" is the truth for the
    /// production path — and it is also the *conservative* default,
    /// because remote is the branch that must infer and may fail closed.
    /// A default of `Local` would have made an unclassified request
    /// silently claim to know who asked.
    fn default() -> Self {
        RequestOrigin::Remote { principal: None }
    }
}

impl RequestOrigin {
    /// Stable tag for logs and the session record.
    pub fn tag(&self) -> &'static str {
        match self {
            RequestOrigin::Local { .. } => "local",
            RequestOrigin::Remote { .. } => "remote",
        }
    }
}

/// Everything the resolver needs, gathered by the caller.
///
/// Passing these in rather than reaching for globals is what makes the
/// precedence itself unit-testable on every platform — the three OS
/// probes ([`local_requester`], [`workspace_owner`]) are separate
/// functions the caller runs first.
#[derive(Debug, Clone)]
pub struct IdentityResolutionInput<'a> {
    /// Source 1: the merged `agent-session-user` value, if any layer set
    /// it. `None` means no layer did.
    pub configured: Option<&'a str>,
    /// Where the request came from, which selects between sources 2
    /// and 3.
    pub origin: &'a RequestOrigin,
    /// The workspace/repo the session will run in. Source 3 infers the
    /// identity from this path's owner; it is also the path checked for
    /// readability once an identity is resolved.
    pub workspace: Option<&'a Path>,
}

/// Apply M13's decided precedence.
///
/// Pure: every OS probe is a parameter, so the precedence is testable
/// without a second local account, a domain, or a service.
///
/// * Source 1 wins outright when present.
/// * Source 2 applies to a local request whose requester is known.
/// * Source 3 applies otherwise, and only when the workspace owner can
///   actually be determined.
/// * Anything else is [`SessionIdentityError::Unresolvable`] — a
///   refusal, never a fallback to the caller's own (possibly service)
///   token.
pub fn resolve_session_identity(
    input: &IdentityResolutionInput<'_>,
    workspace_owner_lookup: impl FnOnce(&Path) -> Option<String>,
    active_console_user_lookup: impl FnOnce() -> Option<String>,
) -> Result<ResolvedSessionIdentity, SessionIdentityError> {
    // ---- Source 1: configuration. Authoritative; ends the search. ----
    if let Some(configured) = input.configured.map(str::trim).filter(|u| !u.is_empty()) {
        return resolved_unless_privileged(configured, SessionIdentitySource::Configured);
    }

    // ---- Source 2: the requesting user, when the request is local. ----
    if let RequestOrigin::Local { requester } = input.origin {
        if let Some(requester) = requester.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
            return resolved_unless_privileged(requester, SessionIdentitySource::LocalRequester);
        }
        // The transport did not name the peer. The machine's active
        // console session is the remaining credential-free answer to
        // "who, on this machine, is asking".
        if let Some(console_user) = active_console_user_lookup()
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty())
        {
            return resolved_unless_privileged(
                &console_user,
                SessionIdentitySource::LocalRequester,
            );
        }
        return Err(SessionIdentityError::Unresolvable {
            reason: "the request is local but neither the transport nor the active console \
                     session identified a user, and no `agent-session-user` is configured. \
                     Set `agent-session-user` (see specs/Configuration.md \
                     §'Agent session identity')."
                .to_string(),
        });
    }

    // ---- Source 3: inferred from the repo/workspace, remote request. ----
    let workspace = input.workspace.ok_or_else(|| SessionIdentityError::Unresolvable {
        reason: "the request is remote, so there is no local logon session to duplicate, and \
                 no workspace path was supplied to infer an owner from. Set \
                 `agent-session-user` (see specs/Configuration.md §'Agent session \
                 identity')."
            .to_string(),
    })?;
    let owner = workspace_owner_lookup(workspace)
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty());
    match owner {
        Some(owner) => {
            resolved_unless_privileged(&owner, SessionIdentitySource::InferredFromWorkspace)
        }
        None => Err(SessionIdentityError::Unresolvable {
            reason: format!(
                "the request is remote, so there is no local logon session to duplicate, and \
                 the owner of the workspace at '{}' could not be determined, so there is \
                 nothing to infer from. Set `agent-session-user` (see \
                 specs/Configuration.md §'Agent session identity').",
                workspace.display()
            ),
        }),
    }
}

/// Build the resolved identity, unless the name is one no session may run as.
///
/// Applied to **every** source, not only to configuration. Source 1 is the one
/// an untrusted repository can reach — `.agents/config.toml` is the `Repo`
/// layer, and `agent-session-user` is settable there — but source 3 produces a
/// refusable name routinely without any attacker at all: a directory created by
/// a LocalSystem service reports `BUILTIN\Administrators` as its owner, so the
/// workspace-owner inference hands back a GROUP. Checking one source and not
/// the others would leave the common case undiagnosed and the attack half open.
///
/// The check is a deny-list rather than a monotonic floor because account names
/// have no lattice ordering; see [`privileged_principal`].
fn resolved_unless_privileged(
    user: &str,
    source: SessionIdentitySource,
) -> Result<ResolvedSessionIdentity, SessionIdentityError> {
    if let Some(principal) = privileged_principal(user) {
        return Err(SessionIdentityError::PrivilegedIdentityRefused {
            user: user.to_string(),
            source,
            principal,
        });
    }
    Ok(ResolvedSessionIdentity::new(user, source, None))
}

/// True when `name` is the superuser on this host under a name the deny-list
/// cannot recognise — an account whose uid is 0 but which is not spelled
/// `root` (the BSD `toor` convention, or a second uid-0 entry added to
/// `/etc/passwd`).
///
/// A passwd lookup, so it lives here rather than in `ah-core`, and it is asked
/// only once an identity has been resolved. Always `false` off Unix, where uid
/// 0 has no meaning and the service-account names carry the same weight.
pub fn resolves_to_superuser(name: &str) -> bool {
    #[cfg(unix)]
    {
        nix::unistd::User::from_name(name)
            .ok()
            .flatten()
            .is_some_and(|user| user.uid.is_root())
    }
    #[cfg(not(unix))]
    {
        let _ = name;
        false
    }
}

/// What only the executor daemon may do with one of its own files
/// ([`DaemonSecret`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DaemonSecretAccess {
    /// Read it: an enrollment's identity key, its bootstrap handoff, the
    /// enrollment registry.
    Read,
    /// Connect to it: the daemon's control socket (a Unix socket is connected
    /// to with write permission).
    Connect,
}

/// A file only the executor daemon may read, or a socket only it (and its
/// administrators) may connect to. A configured session account that can is
/// refused ([`refuse_daemon_equivalent_account`]).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DaemonSecret {
    /// The file or socket.
    pub path: PathBuf,
    /// What the account must not be able to do with it.
    pub access: DaemonSecretAccess,
}

/// Refuse a configured session account that is equivalent to the executor
/// daemon (`specs/Executor-Enrollment.md` §2.3.3): the daemon's own account,
/// the superuser, or an account that can read one of `secrets` (or connect to
/// one that is a socket).
///
/// `agent-session-user` is settable from a repository's own
/// `.agents/config.toml`, and on Unix naming the daemon's own account makes
/// `should_drop_to_agent` see "already running as the target" and drop
/// nothing: the agent, and the session's hosted workspace operations, would
/// then run as the one principal that can read the SVID private key. The
/// deny-list of [`privileged_principal`] does not know that account's name,
/// so this asks the operating system instead:
///
/// - Unix: by uid (the daemon's effective uid, uid 0), then by the account's
///   uid, primary and supplementary groups against the owner, group and mode
///   of each secret and of every directory on the way to it. (POSIX ACLs are
///   not consulted; the daemon creates its secrets `0600`/`0640` without
///   them.)
/// - Windows: by SID (the daemon process's own account), then by opening each
///   secret while impersonating the account's logon token. An account with no
///   logon session cannot be checked, and cannot be run as either:
///   `ah server run-as-user` fails closed on the same condition.
///
/// An account that does not exist is not refused here; the caller already
/// fails closed on it.
pub fn refuse_daemon_equivalent_account(
    user: &str,
    source: SessionIdentitySource,
    secrets: &[DaemonSecret],
) -> Result<(), SessionIdentityError> {
    let refuse = |reason: String| {
        warn!(
            component = "session-identity",
            user = %user,
            source = %source.tag(),
            reason = %reason,
            "M13: failing closed — the configured session account is equivalent to the daemon"
        );
        Err(SessionIdentityError::DaemonEquivalentIdentityRefused {
            user: user.to_string(),
            source,
            reason,
        })
    };
    #[cfg_attr(not(any(unix, windows)), allow(unused_variables))]
    let secret_reason = |secret: &DaemonSecret| match secret.access {
        DaemonSecretAccess::Read => format!("it can read '{}'", secret.path.display()),
        DaemonSecretAccess::Connect => format!(
            "it can connect to the daemon's control socket '{}'",
            secret.path.display()
        ),
    };
    #[cfg(unix)]
    {
        let Some(account) = nix::unistd::User::from_name(user.trim()).ok().flatten() else {
            return Ok(());
        };
        if account.uid == nix::unistd::geteuid() {
            return refuse("it is the account this executor daemon runs as".to_string());
        }
        if account.uid.is_root() {
            return refuse("it is uid 0".to_string());
        }
        let groups = unix_groups_of(&account);
        for secret in secrets {
            if unix_account_can(account.uid.as_raw(), &groups, secret) {
                return refuse(secret_reason(secret));
            }
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        if crate::server::run_as_user::is_this_process_account(user) {
            return refuse("it is the account this executor daemon runs as".to_string());
        }
        for secret in secrets {
            if secret.access == DaemonSecretAccess::Read
                && crate::server::run_as_user::readable_as_user(user, &secret.path) == Some(true)
            {
                return refuse(secret_reason(secret));
            }
        }
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (refuse, secret_reason, secrets);
        Ok(())
    }
}

/// Whether the permission bits `want` (`0o4` read, `0o2` write, `0o1`
/// search) are granted to `uid`, a member of `groups`, on a file owned by
/// `owner`:`group` with `mode`: the owner bits for its owner, else the group
/// bits for a member of its group, else the other bits (POSIX, without ACLs).
#[cfg_attr(not(unix), allow(dead_code))]
fn mode_grants(owner: u32, group: u32, mode: u32, uid: u32, groups: &[u32], want: u32) -> bool {
    let bits = if owner == uid {
        (mode >> 6) & 0o7
    } else if groups.contains(&group) {
        (mode >> 3) & 0o7
    } else {
        mode & 0o7
    };
    bits & want != 0
}

/// Whether the account `uid` (in `groups`) can do what `secret` forbids: the
/// access on the file itself, and search on every directory on the way.
#[cfg(unix)]
fn unix_account_can(uid: u32, groups: &[u32], secret: &DaemonSecret) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let Ok(metadata) = std::fs::metadata(&secret.path) else {
        return false;
    };
    let want = match secret.access {
        DaemonSecretAccess::Read => 0o4,
        DaemonSecretAccess::Connect => 0o2,
    };
    if !mode_grants(
        metadata.uid(),
        metadata.gid(),
        metadata.mode(),
        uid,
        groups,
        want,
    ) {
        return false;
    }
    let mut directory = secret.path.parent();
    while let Some(dir) = directory {
        let searchable = std::fs::metadata(dir).is_ok_and(|metadata| {
            mode_grants(
                metadata.uid(),
                metadata.gid(),
                metadata.mode(),
                uid,
                groups,
                0o1,
            )
        });
        if !searchable {
            return false;
        }
        directory = dir.parent();
    }
    true
}

/// The account's primary group and every supplementary group it is a member
/// of.
#[cfg(unix)]
fn unix_groups_of(account: &nix::unistd::User) -> Vec<u32> {
    let mut groups = vec![account.gid.as_raw()];
    let Ok(name) = std::ffi::CString::new(account.name.as_str()) else {
        return groups;
    };
    #[cfg(not(target_vendor = "apple"))]
    if let Ok(list) = nix::unistd::getgrouplist(&name, account.gid) {
        groups.extend(list.iter().map(|gid| gid.as_raw()));
    }
    #[cfg(target_vendor = "apple")]
    {
        let mut buffer = vec![0 as libc::c_int; 1024];
        let mut count = buffer.len() as libc::c_int;
        // SAFETY: `name` is NUL-terminated and `buffer` holds `count` entries;
        // getgrouplist(3) writes at most `count` and stores the real count.
        let rc = unsafe {
            libc::getgrouplist(
                name.as_ptr(),
                account.gid.as_raw() as libc::c_int,
                buffer.as_mut_ptr(),
                &mut count,
            )
        };
        if rc != -1 {
            let count = usize::try_from(count).unwrap_or(0).min(buffer.len());
            groups.extend(buffer[..count].iter().map(|gid| *gid as u32));
        }
    }
    groups.sort_unstable();
    groups.dedup();
    groups
}

/// The production entry point: resolve, log which step applied, verify
/// the workspace is readable, and hand back a [`SpawnIdentity`] for the
/// recorder chokepoint.
///
/// Returns [`SpawnIdentity::InheritCallerToken`] — unchanged, today's
/// behaviour — whenever the current process is **not** a machine service
/// account and no identity was configured. That is what keeps a
/// developer's `ah task`, CI and the whole Unix path exactly as they
/// were: the resolver only takes over when there is something to fix.
pub fn resolve_for_agent_spawn(
    input: &IdentityResolutionInput<'_>,
) -> Result<SpawnIdentity, SessionIdentityError> {
    let account = service_account_kind();

    // Not a service and nothing configured: the process is already
    // running as a real user, which is the correct identity. Do not
    // resolve, do not log, do not change behaviour.
    if !account.is_service() && input.configured.is_none() {
        return Ok(SpawnIdentity::InheritCallerToken);
    }

    let identity = resolve_session_identity(input, workspace_owner, active_console_session_user)
        .inspect_err(|err| {
            warn!(
                component = "session-identity",
                origin = input.origin.tag(),
                workspace = ?input.workspace,
                service_account = %account.display_name(),
                error = %err,
                "M13: failing closed — an agent session will NOT be spawned"
            );
        })?;

    // The name passed the deny-list; ask the passwd database whether it is the
    // superuser under another name. `root` is refused above by name — this
    // catches a uid-0 account spelled something else, which is the form the
    // check has to take on Unix because the privilege lives in the uid, not in
    // the string.
    if resolves_to_superuser(identity.user()) {
        let err = SessionIdentityError::PrivilegedIdentityRefused {
            user: identity.user().to_string(),
            source: identity.source(),
            principal: PrivilegedPrincipal::Superuser,
        };
        warn!(
            component = "session-identity",
            user = %identity.user(),
            source = %identity.source().tag(),
            error = %err,
            "M13: failing closed — the resolved account is uid 0 under another name"
        );
        return Err(err);
    }

    // Which step applied must be visible to an operator. An inference is
    // logged AS an inference, at WARN, because it is a guess about
    // privilege.
    if identity.source().is_inference() {
        warn!(
            component = "session-identity",
            user = %identity.user(),
            source = %identity.source().tag(),
            inferred = true,
            origin = input.origin.tag(),
            workspace = ?input.workspace,
            "M13: {}",
            identity.record_line()
        );
    } else {
        info!(
            component = "session-identity",
            user = %identity.user(),
            source = %identity.source().tag(),
            inferred = false,
            origin = input.origin.tag(),
            workspace = ?input.workspace,
            "M13: {}",
            identity.record_line()
        );
    }

    // A resolved user who cannot read the workspace must fail closed
    // with a diagnostic naming both, rather than the session quietly
    // succeeding on the service account's elevated rights.
    if let Some(workspace) = input.workspace {
        verify_workspace_readable(identity.user(), workspace)?;
    }

    Ok(SpawnIdentity::RunAs(identity))
}

/// Confirm the resolved user can read `workspace`, and fail closed with
/// a diagnostic naming the user and the path when they cannot.
///
/// On Windows the check is done *as the user*: a primary token is
/// obtained the same credential-free way the spawn will obtain it, the
/// thread impersonates it, and the directory is opened. That is the only
/// honest form of the question — a LocalSystem process can read almost
/// anything, so asking it whether "the path is readable" would always
/// answer yes.
///
/// On Unix the SC21 drop-privs wrapper already surfaces an `EACCES` from
/// its own `chdir` with a message naming the target user, so this is a
/// cheap existence check that deliberately does not change the Unix
/// behaviour.
pub fn verify_workspace_readable(user: &str, workspace: &Path) -> Result<(), SessionIdentityError> {
    if !workspace.exists() {
        return Err(SessionIdentityError::WorkspaceUnreadable {
            user: user.to_string(),
            path: workspace.to_path_buf(),
            detail: "the path does not exist".to_string(),
        });
    }
    #[cfg(windows)]
    {
        if let Err(detail) = crate::server::run_as_user::read_check_as_user(user, workspace) {
            return Err(SessionIdentityError::WorkspaceUnreadable {
                user: user.to_string(),
                path: workspace.to_path_buf(),
                detail,
            });
        }
    }
    Ok(())
}

/// Source 3's probe: who owns the workspace?
///
/// Windows: the owner SID from the path's security descriptor, resolved
/// to `DOMAIN\name`. Unix: the owning uid's passwd name.
///
/// `None` when the owner cannot be determined — which the resolver turns
/// into a refusal, not a fallback.
pub fn workspace_owner(path: &Path) -> Option<String> {
    #[cfg(windows)]
    {
        crate::server::run_as_user::path_owner_account(path)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let uid = std::fs::metadata(path).ok()?.uid();
        let user = nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(uid)).ok().flatten()?;
        Some(user.name)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = path;
        None
    }
}

/// Source 2's fallback probe: the user logged into this machine's active
/// console session.
///
/// Credential-free by construction — it reads the session table, it does
/// not authenticate anyone.
pub fn active_console_session_user() -> Option<String> {
    #[cfg(windows)]
    {
        crate::server::run_as_user::active_console_user()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Resolve the `agent-session-user` setting for a workspace, through the
/// normal configuration layer precedence.
///
/// Loading the config against the workspace path is what makes the key
/// narrowable per workspace/repo: `.agents/config.toml` inside the
/// repository is the `Repo` layer, and it outranks the user and system
/// layers exactly as [`crate::config`] documents.
pub fn configured_agent_session_user(workspace: Option<&Path>) -> Option<String> {
    let repo = workspace.map(|p| p.to_string_lossy().to_string());
    let loaded = crate::config::load_config(repo.as_deref(), None, None).ok()?;
    loaded.config.agent_session_user().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn no_owner(_: &Path) -> Option<String> {
        None
    }

    fn no_console() -> Option<String> {
        None
    }

    /// Source 1 outranks both of the others: with a configuration value
    /// present, neither probe may even be consulted.
    #[test]
    fn configuration_wins_and_short_circuits_the_lower_sources() {
        let origin = RequestOrigin::Local {
            requester: Some("bob".into()),
        };
        let workspace = PathBuf::from("/tmp/ws");
        let input = IdentityResolutionInput {
            configured: Some("alice"),
            origin: &origin,
            workspace: Some(&workspace),
        };
        let resolved = resolve_session_identity(
            &input,
            |_| panic!("source 3 must not be consulted when configuration is present"),
            || panic!("source 2 must not be consulted when configuration is present"),
        )
        .expect("configured identity resolves");
        assert_eq!(resolved.user(), "alice");
        assert_eq!(resolved.source(), SessionIdentitySource::Configured);
    }

    #[test]
    fn a_blank_configuration_value_is_not_a_pin() {
        let origin = RequestOrigin::Local {
            requester: Some("bob".into()),
        };
        let input = IdentityResolutionInput {
            configured: Some("   "),
            origin: &origin,
            workspace: None,
        };
        let resolved = resolve_session_identity(&input, no_owner, no_console)
            .expect("falls through to the local requester");
        assert_eq!(resolved.user(), "bob");
        assert_eq!(resolved.source(), SessionIdentitySource::LocalRequester);
    }

    /// Source 2: a local request resolves to the requester, and does so
    /// without any stored credential — the test asserts the *source*,
    /// which is what "credential-free" means structurally.
    #[test]
    fn a_local_request_resolves_to_the_requesting_user() {
        let origin = RequestOrigin::Local {
            requester: Some("bob".into()),
        };
        let input = IdentityResolutionInput {
            configured: None,
            origin: &origin,
            workspace: None,
        };
        let resolved = resolve_session_identity(&input, no_owner, || {
            panic!("the console fallback must not run when the transport named the peer")
        })
        .expect("local requester resolves");
        assert_eq!(resolved.user(), "bob");
        assert_eq!(resolved.source(), SessionIdentitySource::LocalRequester);
        assert!(!resolved.source().is_inference());
    }

    #[test]
    fn an_unnamed_local_peer_falls_back_to_the_active_console_user() {
        let origin = RequestOrigin::Local { requester: None };
        let input = IdentityResolutionInput {
            configured: None,
            origin: &origin,
            workspace: None,
        };
        let resolved = resolve_session_identity(&input, no_owner, || Some("console-user".into()))
            .expect("console session resolves");
        assert_eq!(resolved.user(), "console-user");
        assert_eq!(resolved.source(), SessionIdentitySource::LocalRequester);
    }

    /// Source 3: a remote request infers from the workspace, and the
    /// result is marked as an inference.
    #[test]
    fn a_remote_request_infers_the_workspace_owner_and_says_so() {
        let origin = RequestOrigin::Remote {
            principal: Some("server:task-42".into()),
        };
        let workspace = PathBuf::from("/srv/workspaces/repo");
        let input = IdentityResolutionInput {
            configured: None,
            origin: &origin,
            workspace: Some(&workspace),
        };
        let resolved = resolve_session_identity(
            &input,
            |p| {
                assert_eq!(p, workspace.as_path());
                Some("carol".into())
            },
            || panic!("a remote request has no local logon session to fall back to"),
        )
        .expect("workspace owner resolves");
        assert_eq!(resolved.user(), "carol");
        assert_eq!(
            resolved.source(),
            SessionIdentitySource::InferredFromWorkspace
        );
        assert!(
            resolved.source().is_inference(),
            "a workspace-owner guess must be flagged as a guess"
        );
        assert!(resolved.record_line().contains("INFERRED"));
    }

    /// The fail-closed rule, stated three ways. None of these may return
    /// an identity, and in particular none may fall back to the caller's
    /// own token.
    #[test]
    fn unresolvable_cases_fail_closed_rather_than_falling_back() {
        // Remote, no workspace to infer from.
        let remote = RequestOrigin::Remote { principal: None };
        let err = resolve_session_identity(
            &IdentityResolutionInput {
                configured: None,
                origin: &remote,
                workspace: None,
            },
            no_owner,
            no_console,
        )
        .expect_err("remote with no workspace must fail closed");
        assert!(matches!(err, SessionIdentityError::Unresolvable { .. }));
        assert!(err.to_string().contains("agent-session-user"), "{err}");

        // Remote, workspace present but ownerless.
        let workspace = PathBuf::from("/srv/ws");
        let err = resolve_session_identity(
            &IdentityResolutionInput {
                configured: None,
                origin: &remote,
                workspace: Some(&workspace),
            },
            no_owner,
            no_console,
        )
        .expect_err("remote with an ownerless workspace must fail closed");
        assert!(err.to_string().contains("/srv/ws"), "{err}");

        // Local, but nobody could be identified.
        let local = RequestOrigin::Local { requester: None };
        let err = resolve_session_identity(
            &IdentityResolutionInput {
                configured: None,
                origin: &local,
                workspace: Some(&workspace),
            },
            no_owner,
            no_console,
        )
        .expect_err("an unidentifiable local requester must fail closed");
        assert!(matches!(err, SessionIdentityError::Unresolvable { .. }));
    }

    /// The "Unix path keeps behaving exactly as it does today"
    /// deliverable, at the seam that decides it: a non-service process
    /// with nothing configured inherits its own token, and no resolution
    /// happens at all.
    #[test]
    fn a_non_service_caller_with_no_configuration_still_inherits_its_token() {
        let origin = RequestOrigin::Remote { principal: None };
        let identity = resolve_for_agent_spawn(&IdentityResolutionInput {
            configured: None,
            origin: &origin,
            workspace: None,
        })
        .expect("an ordinary process spawning an agent as itself is the normal case");
        assert_eq!(identity, SpawnIdentity::InheritCallerToken);
    }

    /// A configured identity is honoured even when the caller is not a
    /// service — configuration is authoritative, not a service-only
    /// escape hatch.
    #[test]
    fn a_configured_identity_is_honoured_by_a_non_service_caller_too() {
        let origin = RequestOrigin::Remote { principal: None };
        let identity = resolve_for_agent_spawn(&IdentityResolutionInput {
            configured: Some("alice"),
            origin: &origin,
            workspace: None,
        })
        .expect("a configured identity resolves");
        match identity {
            SpawnIdentity::RunAs(resolved) => {
                assert_eq!(resolved.user(), "alice");
                assert_eq!(resolved.source(), SessionIdentitySource::Configured);
            }
            other => panic!("expected a resolved identity, got {other:?}"),
        }
    }

    #[test]
    fn a_missing_workspace_is_reported_as_unreadable_naming_user_and_path() {
        let missing = std::env::temp_dir().join("ah-m13-definitely-not-here");
        let err = verify_workspace_readable("alice", &missing)
            .expect_err("a workspace that does not exist cannot be read");
        let rendered = err.to_string();
        assert!(rendered.contains("alice"), "{rendered}");
        assert!(
            rendered.contains("ah-m13-definitely-not-here"),
            "{rendered}"
        );
    }

    /// **The hole this closes.** `agent-session-user` is repo-scopeable, so an
    /// untrusted `.agents/config.toml` in a cloned repository can set it. Set
    /// to `root` on a root-running Unix daemon, `should_drop_to_agent` saw
    /// matching uids, answered "no drop needed", and the agent ran as root with
    /// no wrapper and no diagnostic. Nothing anywhere asked whether the account
    /// it had been told to run as was one it should refuse.
    ///
    /// Deleting the refusal makes this test fail.
    #[test]
    fn a_privileged_configured_identity_is_refused_rather_than_honoured() {
        let origin = RequestOrigin::Remote { principal: None };
        for (name, expected) in [
            ("root", PrivilegedPrincipal::Superuser),
            (r"NT AUTHORITY\SYSTEM", PrivilegedPrincipal::ServiceAccount),
            ("LocalSystem", PrivilegedPrincipal::ServiceAccount),
            (r"BUILTIN\Administrators", PrivilegedPrincipal::GroupOrAlias),
        ] {
            let err = resolve_session_identity(
                &IdentityResolutionInput {
                    configured: Some(name),
                    origin: &origin,
                    workspace: None,
                },
                no_owner,
                no_console,
            )
            .expect_err("a privileged account must never be honoured as a session identity");
            match &err {
                SessionIdentityError::PrivilegedIdentityRefused {
                    user,
                    source,
                    principal,
                } => {
                    assert_eq!(user, name);
                    assert_eq!(*source, SessionIdentitySource::Configured);
                    assert_eq!(*principal, expected);
                }
                other => panic!("expected a privileged-identity refusal for {name}, got {other:?}"),
            }
            // The diagnostic must say it cannot be switched off: the same
            // untrusted config layer that can set the key must not be able to
            // set something that turns the refusal off.
            assert!(err.to_string().contains("cannot be configured off"));
        }
    }

    /// The refusal applies to every source, not only to configuration.
    ///
    /// Source 3 produces one WITHOUT an attacker: a LocalSystem service that
    /// creates a workspace directory leaves `BUILTIN\Administrators` as its
    /// owner — a LocalSystem token's default owner is the group, not
    /// `NT AUTHORITY\SYSTEM` — so every workspace the daemon itself created
    /// infers to a name that cannot be spawned as. Refusing it here diagnoses
    /// the category error instead of failing later with "no logon session".
    #[test]
    fn an_inferred_or_requested_privileged_identity_is_refused_too() {
        let remote = RequestOrigin::Remote { principal: None };
        let workspace = PathBuf::from("/srv/ws");
        let err = resolve_session_identity(
            &IdentityResolutionInput {
                configured: None,
                origin: &remote,
                workspace: Some(&workspace),
            },
            |_| Some(r"BUILTIN\Administrators".to_string()),
            no_console,
        )
        .expect_err("a workspace owned by a GROUP is not a spawnable identity");
        assert!(matches!(
            err,
            SessionIdentityError::PrivilegedIdentityRefused {
                principal: PrivilegedPrincipal::GroupOrAlias,
                ..
            }
        ));
        assert!(err.to_string().contains("inferred-from-workspace"), "{err}");

        // Source 2, both of its forms.
        let local = RequestOrigin::Local {
            requester: Some("SYSTEM".to_string()),
        };
        assert!(matches!(
            resolve_session_identity(
                &IdentityResolutionInput {
                    configured: None,
                    origin: &local,
                    workspace: None,
                },
                no_owner,
                no_console,
            )
            .expect_err("a service-account requester is not a session identity"),
            SessionIdentityError::PrivilegedIdentityRefused {
                principal: PrivilegedPrincipal::ServiceAccount,
                ..
            }
        ));

        let unnamed_local = RequestOrigin::Local { requester: None };
        assert!(matches!(
            resolve_session_identity(
                &IdentityResolutionInput {
                    configured: None,
                    origin: &unnamed_local,
                    workspace: None,
                },
                no_owner,
                || Some("root".to_string()),
            )
            .expect_err("a console fallback naming root is not a session identity"),
            SessionIdentityError::PrivilegedIdentityRefused {
                principal: PrivilegedPrincipal::Superuser,
                ..
            }
        ));
    }

    /// An ordinary account still resolves — the deny-list must not have turned
    /// into "refuse everything".
    #[test]
    fn an_ordinary_configured_identity_still_resolves() {
        let origin = RequestOrigin::Remote { principal: None };
        let resolved = resolve_session_identity(
            &IdentityResolutionInput {
                configured: Some("alice"),
                origin: &origin,
                workspace: None,
            },
            no_owner,
            no_console,
        )
        .expect("an ordinary account is exactly what this key is for");
        assert_eq!(resolved.user(), "alice");
    }

    /// `resolve_for_agent_spawn` — the production entry point — refuses too,
    /// not only the pure resolver underneath it.
    #[test]
    fn the_production_entry_point_refuses_a_privileged_identity() {
        let origin = RequestOrigin::Remote { principal: None };
        let err = resolve_for_agent_spawn(&IdentityResolutionInput {
            configured: Some("root"),
            origin: &origin,
            workspace: None,
        })
        .expect_err("a configured superuser must not produce a SpawnIdentity");
        assert!(matches!(
            err,
            SessionIdentityError::PrivilegedIdentityRefused { .. }
        ));
    }

    #[test]
    fn request_origin_tags_are_stable() {
        assert_eq!(RequestOrigin::Local { requester: None }.tag(), "local");
        assert_eq!(RequestOrigin::Remote { principal: None }.tag(), "remote");
    }

    /// The account the test process runs as (the "daemon", here).
    fn this_account() -> String {
        #[cfg(unix)]
        {
            nix::unistd::User::from_uid(nix::unistd::geteuid())
                .ok()
                .flatten()
                .map(|user| user.name)
                .expect("the current account has a passwd entry")
        }
        #[cfg(windows)]
        {
            std::env::var("USERNAME").expect("USERNAME")
        }
    }

    /// POSIX permission bits are read for the owner, else the group, else
    /// everyone else, never more than one class.
    #[test]
    fn mode_bits_are_read_for_exactly_one_class() {
        // 0640 alice:admins.
        let (alice, admins) = (1000, 50);
        assert!(mode_grants(alice, admins, 0o640, alice, &[100], 0o4));
        assert!(!mode_grants(alice, admins, 0o640, alice, &[100], 0o1));
        assert!(mode_grants(alice, admins, 0o640, 2000, &[admins], 0o4));
        assert!(!mode_grants(alice, admins, 0o640, 2000, &[admins], 0o2));
        assert!(!mode_grants(alice, admins, 0o640, 2000, &[100], 0o4));
        // The owner class is used even when it grants less than "other".
        assert!(!mode_grants(alice, admins, 0o047, alice, &[admins], 0o4));
        assert!(mode_grants(alice, admins, 0o604, 2000, &[100], 0o4));
        assert!(mode_grants(alice, admins, 0o662, 2000, &[100], 0o2));
    }

    /// `agent-session-user` naming the account the daemon itself runs as is
    /// refused with the defined error, whatever the secrets: an agent as that
    /// account could read the daemon's identity by absolute path.
    #[test]
    fn the_daemons_own_account_is_never_a_session_account() {
        let account = this_account();
        let err =
            refuse_daemon_equivalent_account(&account, SessionIdentitySource::Configured, &[])
                .expect_err("the daemon's own account is refused");
        assert!(
            matches!(
                &err,
                SessionIdentityError::DaemonEquivalentIdentityRefused { user, source, reason }
                    if user == &account
                        && *source == SessionIdentitySource::Configured
                        && reason.contains("the account this executor daemon runs as")
            ),
            "{err:?}"
        );
        assert!(err.to_string().contains("§2.3.3"), "{err}");
        assert!(!err.to_string().contains("  "), "a run of spaces in: {err}");
        // An account the system does not know is left to the caller, which
        // fails closed on it already.
        refuse_daemon_equivalent_account(
            "ah-e1-no-such-account-7f3a",
            SessionIdentitySource::Configured,
            &[],
        )
        .expect("an unknown account is not this check's to refuse");
    }

    /// An ordinary account that can read one of the daemon's secrets (a
    /// world-readable identity key in a searchable directory) is refused; the
    /// same account is accepted once the key is `0600` again.
    #[cfg(unix)]
    #[test]
    fn an_account_that_can_read_the_daemons_secrets_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let Some(other) = ["nobody", "daemon", "bin"].into_iter().find(|name| {
            nix::unistd::User::from_name(name)
                .ok()
                .flatten()
                .is_some_and(|user| user.uid != nix::unistd::geteuid() && !user.uid.is_root())
        }) else {
            panic!("no unprivileged second account (nobody/daemon/bin) on this host");
        };
        // `refuse_daemon_equivalent_account` requires the search bit on every
        // ancestor of the secret, not only on its own directory: an account
        // that cannot traverse the path cannot read the key, which is what the
        // last case in this test asserts. The suite runs with TMPDIR set to a
        // private per-run root (`scripts/run-test-suite.sh`) and the Nix dev
        // shell sets its own `/tmp/nix-shell.*`; both are 0700, so a fixture
        // built with `tempfile::tempdir()` is unreachable for `other` whatever
        // its own bits say, nothing is refused, and the `expect_err` below
        // fails for the environment rather than for the behaviour. Build it
        // under /tmp, which is 1777, as the socket fixtures in ah-agents do.
        let dir = tempfile::Builder::new()
            .prefix("ah-e1-secrets-")
            .tempdir_in("/tmp")
            .expect("temp dir");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755))
            .expect("chmod dir");
        // State that precondition instead of letting it surface as a confusing
        // "is refused: ()" further down.
        for ancestor in dir.path().ancestors().skip(1) {
            let mode = std::fs::metadata(ancestor).expect("ancestor metadata").permissions().mode();
            assert!(
                mode & 0o001 != 0,
                "every ancestor of the fixture must be searchable by another \
                 account for this test to mean anything; {} is {:o}",
                ancestor.display(),
                mode & 0o7777
            );
        }
        let key = dir.path().join("identity.key");
        std::fs::write(&key, b"e1-svid-private-key").expect("key");
        let secrets = [DaemonSecret {
            path: key.clone(),
            access: DaemonSecretAccess::Read,
        }];
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        let err =
            refuse_daemon_equivalent_account(other, SessionIdentitySource::Configured, &secrets)
                .expect_err("an account that can read the key is refused");
        assert!(err.to_string().contains("can read"), "{err}");
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        refuse_daemon_equivalent_account(other, SessionIdentitySource::Configured, &secrets)
            .expect("an account that cannot read the key is accepted");
        // Readable bits on the file do not help an account that cannot search
        // the directory on the way.
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
            .expect("chmod dir");
        refuse_daemon_equivalent_account(other, SessionIdentitySource::Configured, &secrets)
            .expect("an account that cannot reach the key is accepted");
    }
}
