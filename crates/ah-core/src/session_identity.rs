// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M13 — the identity an agent session runs as, and the fail-closed
//! guard that keeps a service-hosted Agent Harbor from ever spawning
//! one with its own token.
//!
//! # Why this exists
//!
//! M12 made Agent Harbor installable as a Windows service, and
//! `CreateServiceW` with a NULL `lpServiceStartName` runs it as
//! **LocalSystem**. Every child a LocalSystem process spawns inherits
//! that token unless it is explicitly given another one, so without
//! this module every agent session spawned by a service-hosted daemon
//! would run with full machine privilege — and with the wrong identity
//! for the workspace repositories it is meant to edit.
//!
//! # The structural guarantee
//!
//! The negative requirement M13 states is "no code path spawns an
//! agent with the service token". A test that greps for call sites is
//! defeated the moment someone adds one, so the guarantee is enforced
//! where the process is actually born instead:
//! [`guard_agent_spawn`] is called from the single spawn chokepoint in
//! `ah_recorder::passthrough_recorder`, and it asks the **operating
//! system** what token the current process is holding. A caller that
//! forgets to resolve an identity does not get a silently-elevated
//! agent; it gets [`SessionIdentityError::ServiceTokenRefused`].
//!
//! That check cannot be bypassed by adding a call site, because it does
//! not depend on the call site telling the truth. It depends only on
//! (a) which process is asking and (b) whether that process was handed
//! a resolved identity.
//!
//! # Resolution lives one layer up
//!
//! *Deciding* which user to run as needs the configuration system, the
//! request's origin and the workspace's owner — none of which belong in
//! a low-level crate. That policy lives in
//! `ah_cli::server::session_identity`, which produces the
//! [`SpawnIdentity`] this module consumes. This module only defines the
//! vocabulary, detects the service token, and enforces the invariant.
//!
//! # Unix is unchanged
//!
//! On Unix a daemon does not run as a machine-omnipotent service
//! account by construction, and the privilege drop already has an
//! answer (`ah server drop-privs-exec`). [`service_account_kind`]
//! therefore returns [`ServiceAccount::NotAService`] on every non-Windows
//! target and the guard is a no-op, so the Unix path behaves exactly as
//! it did before this milestone.

use std::fmt;
use std::path::PathBuf;

/// Which of the three decided sources produced the identity a session
/// runs as.
///
/// The variants are ordered by decreasing certainty, and the ordinal
/// order of the enum matches that: an operator reading a session record
/// can tell how much to trust the answer by which variant is recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SessionIdentitySource {
    /// **1 — Configuration.** An explicit `agent-session-user` setting,
    /// resolved through the normal configuration layer precedence
    /// (system-wide, or narrowed to this workspace/repo). Authoritative:
    /// when one is present nothing below it is consulted.
    Configured,
    /// **2 — The requesting user, local request.** No configuration
    /// applied, but the request arrived from this machine and the
    /// requester is identifiable, so the session runs as them. Needs no
    /// stored credential: on Windows this is the token-duplication path.
    LocalRequester,
    /// **3 — Inferred from the repo/workspace, remote request.** A remote
    /// principal has no local token to duplicate, so the owner of the
    /// workspace is the best available guess. It **is** a guess and is
    /// logged as one.
    InferredFromWorkspace,
}

impl SessionIdentitySource {
    /// Lowercase, stable, machine-greppable tag. Written into the
    /// session record and asserted on by the M13 tests, so it must not
    /// drift with display formatting changes.
    pub fn tag(&self) -> &'static str {
        match self {
            SessionIdentitySource::Configured => "configured",
            SessionIdentitySource::LocalRequester => "local-requester",
            SessionIdentitySource::InferredFromWorkspace => "inferred-from-workspace",
        }
    }

    /// True when the answer is a guess rather than a statement of fact.
    /// The one source that is inferred must say so in the log.
    pub fn is_inference(&self) -> bool {
        matches!(self, SessionIdentitySource::InferredFromWorkspace)
    }

    /// One-line operator-facing explanation of how this identity was
    /// arrived at, used verbatim in the session record and in the
    /// fail-closed diagnostics.
    pub fn explanation(&self) -> &'static str {
        match self {
            SessionIdentitySource::Configured => {
                "pinned by configuration (agent-session-user), which outranks every other source"
            }
            SessionIdentitySource::LocalRequester => {
                "the request is local and the requesting user was identified on this machine"
            }
            SessionIdentitySource::InferredFromWorkspace => {
                "INFERRED (a guess): the request is remote, so the owner of the workspace was used"
            }
        }
    }
}

impl fmt::Display for SessionIdentitySource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.tag())
    }
}

/// A resolved OS identity plus the record of how it was arrived at.
///
/// Constructed only by the resolver in `ah_cli::server::session_identity`
/// (via [`ResolvedSessionIdentity::new`], which requires a
/// [`SessionIdentitySource`] — there is no way to build one without
/// stating which precedence step applied).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSessionIdentity {
    /// The OS account name the session must run as. On Windows this may
    /// be `DOMAIN\user` or a bare local user name; on Unix it is a
    /// passwd entry name.
    user: String,
    /// Which precedence step produced [`Self::user`].
    source: SessionIdentitySource,
    /// The resolved user's home directory, when it is known at
    /// resolution time. On Windows the authoritative value comes from
    /// loading the user's profile at spawn time, so this is a hint, not
    /// a promise.
    home: Option<PathBuf>,
}

impl ResolvedSessionIdentity {
    /// Build a resolved identity. The [`SessionIdentitySource`] is a
    /// required argument precisely so an identity can never exist
    /// without a recorded provenance.
    pub fn new(
        user: impl Into<String>,
        source: SessionIdentitySource,
        home: Option<PathBuf>,
    ) -> Self {
        Self {
            user: user.into(),
            source,
            home,
        }
    }

    /// The OS account name the session runs as.
    pub fn user(&self) -> &str {
        &self.user
    }

    /// Which precedence step produced the user.
    pub fn source(&self) -> SessionIdentitySource {
        self.source
    }

    /// The resolved user's home directory, when known.
    pub fn home(&self) -> Option<&std::path::Path> {
        self.home.as_deref()
    }

    /// One line suitable for a session record / log, naming both the
    /// user and the precedence step, and flagging an inference as one.
    pub fn record_line(&self) -> String {
        format!(
            "agent session identity: user={} source={} ({})",
            self.user,
            self.source.tag(),
            self.source.explanation()
        )
    }
}

/// What the spawn chokepoint is told about the identity of the child it
/// is about to create.
///
/// There is deliberately no `Option` here. The two legal states are
/// spelled out, and the illegal third state — "a service spawning an
/// agent without having decided anything" — is what
/// [`guard_agent_spawn`] refuses.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SpawnIdentity {
    /// The child inherits the spawning process's token / uid.
    ///
    /// This is correct and is the overwhelmingly common case: `ah task`
    /// run by a developer at a terminal is already running as the right
    /// user. It is **not** correct for a service-hosted daemon, which is
    /// exactly what [`guard_agent_spawn`] enforces.
    #[default]
    InheritCallerToken,
    /// The child must run as this resolved user. On Windows the spawn
    /// goes through `ah server run-as-user`, which obtains a primary
    /// token for the user, loads their profile and calls
    /// `CreateProcessAsUserW`.
    RunAs(ResolvedSessionIdentity),
}

impl SpawnIdentity {
    /// The resolved identity, when one was supplied.
    pub fn resolved(&self) -> Option<&ResolvedSessionIdentity> {
        match self {
            SpawnIdentity::InheritCallerToken => None,
            SpawnIdentity::RunAs(identity) => Some(identity),
        }
    }
}

/// Which machine service account the current process is running as, if
/// any.
///
/// These three SIDs are the well-known Windows service accounts. Only
/// `LocalSystem` carries full machine privilege, but none of the three
/// is an acceptable identity for an agent session that edits a user's
/// workspace, so all three are refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceAccount {
    /// Not a service account — an ordinary interactive or batch user.
    NotAService,
    /// `S-1-5-18` — `NT AUTHORITY\SYSTEM`. What `CreateServiceW` with a
    /// NULL `lpServiceStartName` gives you, and what M12 registers.
    LocalSystem,
    /// `S-1-5-19` — `NT AUTHORITY\LOCAL SERVICE`.
    LocalService,
    /// `S-1-5-20` — `NT AUTHORITY\NETWORK SERVICE`.
    NetworkService,
}

impl ServiceAccount {
    /// True for the three service accounts, false for `NotAService`.
    pub fn is_service(&self) -> bool {
        !matches!(self, ServiceAccount::NotAService)
    }

    /// The well-known SID string, for diagnostics. `None` when this is
    /// not a service account.
    pub fn sid(&self) -> Option<&'static str> {
        match self {
            ServiceAccount::NotAService => None,
            ServiceAccount::LocalSystem => Some("S-1-5-18"),
            ServiceAccount::LocalService => Some("S-1-5-19"),
            ServiceAccount::NetworkService => Some("S-1-5-20"),
        }
    }

    /// The conventional display name, for diagnostics.
    pub fn display_name(&self) -> &'static str {
        match self {
            ServiceAccount::NotAService => "(not a service account)",
            ServiceAccount::LocalSystem => r"NT AUTHORITY\SYSTEM",
            ServiceAccount::LocalService => r"NT AUTHORITY\LOCAL SERVICE",
            ServiceAccount::NetworkService => r"NT AUTHORITY\NETWORK SERVICE",
        }
    }

    /// Map a well-known service RID (the single sub-authority of
    /// `S-1-5-<rid>`) onto a variant.
    ///
    /// Split out from the Windows token probe so the mapping itself is
    /// unit-testable on every platform.
    pub fn from_well_known_rid(rid: u32) -> ServiceAccount {
        match rid {
            18 => ServiceAccount::LocalSystem,
            19 => ServiceAccount::LocalService,
            20 => ServiceAccount::NetworkService,
            _ => ServiceAccount::NotAService,
        }
    }
}

/// Why a resolved account name may not be the identity an agent session runs
/// as.
///
/// The guard above asks what the SPAWNING process is; this asks what the
/// resolved TARGET is. They are different questions and both have to be
/// answered: `agent-session-user = "root"` on a root-running Unix daemon makes
/// [`crate::session_identity`]'s Windows guard irrelevant and
/// the Unix privilege drop decide "no drop needed" — because the uids match —
/// and the agent then runs as root with no wrapper and no diagnostic.
///
/// Account names have no lattice ordering ("is `alice` less privileged than
/// `bob`?" is not a question configuration can answer), so there is no
/// monotonic floor of the kind `sandbox.mode` gets. What IS available is a
/// deny-list of the principals that are *never* a correct answer, and that is
/// what this is: it is not a general privilege comparison, it is a refusal of
/// the specific names that mean "machine", "superuser", or "not an account at
/// all".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivilegedPrincipal {
    /// A machine service account — `NT AUTHORITY\SYSTEM`, `LOCAL SERVICE`,
    /// `NETWORK SERVICE`, or a per-service `NT SERVICE\*` identity. Running an
    /// agent as one is precisely what M13 exists to prevent, and resolving one
    /// as the TARGET reaches the same place by the other door.
    ServiceAccount,
    /// The Unix superuser: `root`, or any account whose uid is 0.
    Superuser,
    /// A group or alias rather than a user — `BUILTIN\Administrators`,
    /// `Domain Admins`, `Everyone`. Not spawnable at all, so this is a category
    /// error as well as a privilege one, and it is the answer identity source 3
    /// routinely infers: a directory created by a LocalSystem service has
    /// `BUILTIN\Administrators` as its owner, because that is a LocalSystem
    /// token's default owner. Diagnosing it as what it is beats failing later
    /// with "no logon session for that name".
    GroupOrAlias,
}

impl PrivilegedPrincipal {
    /// Operator-facing explanation of why this principal is refused.
    pub fn explanation(&self) -> &'static str {
        match self {
            PrivilegedPrincipal::ServiceAccount => {
                "a machine service account. An agent session must run as the human (or the \
                 unprivileged service user) whose workspace it is editing, never as the account \
                 the daemon itself runs under"
            }
            PrivilegedPrincipal::Superuser => {
                "the superuser. An agent session running as root has unrestricted access to the \
                 whole machine, and the privilege drop that exists to prevent that becomes a \
                 no-op when the target and the daemon are the same uid"
            }
            PrivilegedPrincipal::GroupOrAlias => {
                "a group or alias, not a user account. No process can be created as a group; a \
                 LocalSystem-created directory reports `BUILTIN\\Administrators` as its owner, so \
                 a workspace-owner inference produces this routinely"
            }
        }
    }
}

/// A name matched against the deny-list, normalised.
///
/// Case-insensitive, whitespace-trimmed, and with any `DOMAIN\` / `DOMAIN/`
/// qualifier taken into account: `NT AUTHORITY\SYSTEM`, `nt authority\system`
/// and a bare `SYSTEM` are the same principal, and a deny-list that only knew
/// one spelling would be defeated by writing another.
fn normalised_principal(name: &str) -> (String, String) {
    let trimmed = name.trim().trim_matches('"').to_ascii_lowercase();
    let bare = trimmed
        .rsplit_once('\\')
        .or_else(|| trimmed.rsplit_once('/'))
        .map(|(_, tail)| tail.to_string())
        .unwrap_or_else(|| trimmed.clone());
    (trimmed, bare)
}

/// Classify `name` against the deny-list of principals no agent session may run
/// as. `None` for an ordinary account.
///
/// **Deliberately not a general "is this account privileged" test.** A named
/// human administrator (`Administrator`, `alice` in the admins group) is a real,
/// spawnable account and is NOT refused: refusing it would break the
/// single-account Windows workstation where the logged-on user is the machine's
/// administrator, and it would be a privilege judgement configuration cannot
/// make. What is refused is the set of names that are never a correct answer.
pub fn privileged_principal(name: &str) -> Option<PrivilegedPrincipal> {
    let (qualified, bare) = normalised_principal(name);
    if qualified.is_empty() {
        return None;
    }

    // Per-service identities: `NT SERVICE\MSSQLSERVER` and friends.
    if qualified.starts_with("nt service\\") || qualified.starts_with("nt service/") {
        return Some(PrivilegedPrincipal::ServiceAccount);
    }

    // The three machine service accounts, by name and by SID. `localsystem` is
    // the spelling `CreateServiceW` / `sc.exe` use for the same principal.
    const SERVICE_ACCOUNTS: &[&str] = &[
        "system",
        "localsystem",
        "local system",
        "local service",
        "localservice",
        "network service",
        "networkservice",
        "s-1-5-18",
        "s-1-5-19",
        "s-1-5-20",
    ];
    if SERVICE_ACCOUNTS.contains(&bare.as_str()) || SERVICE_ACCOUNTS.contains(&qualified.as_str()) {
        return Some(PrivilegedPrincipal::ServiceAccount);
    }

    // `root` by name. An account that is uid 0 under ANOTHER name (the BSD
    // `toor` convention, a second entry added to /etc/passwd) is not
    // name-detectable and is caught by the uid probe in
    // `ah_cli::server::session_identity`, which is where a passwd lookup
    // belongs.
    if bare == "root" {
        return Some(PrivilegedPrincipal::Superuser);
    }

    // Groups and aliases. `administrators` (plural) is the BUILTIN group;
    // `administrator` (singular) is a real, spawnable account and is
    // deliberately absent, as is `admin` — a perfectly ordinary user name on
    // macOS deployments.
    const GROUPS_AND_ALIASES: &[&str] = &[
        "administrators",
        "domain admins",
        "enterprise admins",
        "schema admins",
        "everyone",
        "authenticated users",
        "wheel",
        "sudo",
        "s-1-5-32-544",
        "s-1-1-0",
        "s-1-5-11",
    ];
    if GROUPS_AND_ALIASES.contains(&bare.as_str())
        || GROUPS_AND_ALIASES.contains(&qualified.as_str())
    {
        return Some(PrivilegedPrincipal::GroupOrAlias);
    }

    None
}

/// Failure modes of identity resolution and of the spawn guard.
///
/// Every variant is a **refusal**, never a downgrade: M13's rule is that
/// an identity that cannot be established fails closed rather than
/// falling back to the service account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionIdentityError {
    /// The guard fired: a service-account process tried to spawn an
    /// agent without a resolved identity.
    ServiceTokenRefused {
        /// Which service account the spawning process is running as.
        account: ServiceAccount,
        /// The program that was about to be spawned, for the diagnostic.
        program: String,
    },
    /// The identity could not be resolved at all, and the caller is a
    /// service, so there is no safe fallback.
    Unresolvable {
        /// Human-readable account of everything that was tried.
        reason: String,
    },
    /// The identity resolved to a principal no agent session may run as.
    ///
    /// Unconditional and not configurable: the deny-list has no off switch,
    /// because the value that reaches it can come from a repository-scoped
    /// `.agents/config.toml` and a refusal an attacker can also disable is not
    /// a refusal. See [`PrivilegedPrincipal`].
    PrivilegedIdentityRefused {
        /// The account name that was resolved.
        user: String,
        /// Which precedence step produced it — a repo-scoped configuration
        /// value and a workspace-owner inference are very different bugs, and
        /// the diagnostic has to say which one happened.
        source: SessionIdentitySource,
        /// What kind of principal it turned out to be.
        principal: PrivilegedPrincipal,
    },
    /// The configured account is the executor daemon's own, or one that can
    /// read or control what only the daemon may: its identity key (the SVID
    /// private key), its enrollment registry, its control socket.
    ///
    /// Unconditional, like [`Self::PrivilegedIdentityRefused`] and for the
    /// same reason: `agent-session-user` is settable from a repository's own
    /// `.agents/config.toml`, and an agent running as such an account can read
    /// the daemon's identity by absolute path from any workspace
    /// (`specs/Executor-Enrollment.md` §2.3.3).
    DaemonEquivalentIdentityRefused {
        /// The account name that was configured.
        user: String,
        /// Which precedence step produced it.
        source: SessionIdentitySource,
        /// What makes it equivalent to the daemon: "it is the account this
        /// executor daemon runs as", "it can read '<path>'", ….
        reason: String,
    },
    /// A resolved user cannot read the workspace it was asked to work
    /// in. Names both the user and the path, per M13's deliverable.
    WorkspaceUnreadable {
        /// The resolved user.
        user: String,
        /// The workspace path they cannot read.
        path: PathBuf,
        /// The underlying OS-level reason.
        detail: String,
    },
}

impl fmt::Display for SessionIdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SessionIdentityError::ServiceTokenRefused { account, program } => write!(
                f,
                "M13: refusing to spawn agent '{program}' with the service token \
                 ({} / {}). A service-hosted Agent Harbor must resolve the identity \
                 the session runs as before spawning it; see \
                 specs/Configuration.md 'agent-session-user'.",
                account.display_name(),
                account.sid().unwrap_or("?")
            ),
            SessionIdentityError::Unresolvable { reason } => write!(
                f,
                "M13: could not resolve the user this agent session must run as, and \
                 the caller is a service account, so falling back would run the agent \
                 with machine privilege. Failing closed. {reason}"
            ),
            SessionIdentityError::PrivilegedIdentityRefused {
                user,
                source,
                principal,
            } => write!(
                f,
                "M13: refusing to run an agent session as '{user}': that is {}. The identity \
                 came from source '{}' ({}). This refusal is unconditional and cannot be \
                 configured off — a repository-scoped `.agents/config.toml` can set \
                 `agent-session-user`, so a switch that turned this check off would be \
                 reachable by whatever set the value. Name an ordinary, unprivileged account \
                 instead, and pin the key with `enforced = [\"agent-session-user\"]` at the \
                 system or user scope on any host that clones untrusted repositories; see \
                 specs/Configuration.md 'Agent session identity'.",
                principal.explanation(),
                source.tag(),
                source.explanation()
            ),
            SessionIdentityError::DaemonEquivalentIdentityRefused {
                user,
                source,
                reason,
            } => write!(
                f,
                "M13: refusing to run an agent session as '{user}': {reason}. An agent \
                 session never runs as the executor daemon's own account, or as one that \
                 can read or control what only the daemon may (its identity key, its \
                 enrollment registry, its control socket): such an agent could read the \
                 executor's identity by absolute path from any workspace. The identity \
                 came from source '{}' ({}). Name an ordinary, unprivileged account \
                 instead; see specs/Executor-Enrollment.md §2.3.3.",
                source.tag(),
                source.explanation()
            ),
            SessionIdentityError::WorkspaceUnreadable { user, path, detail } => write!(
                f,
                "M13: resolved session user '{user}' cannot read the workspace at \
                 '{}': {detail}. Failing closed rather than running the session with \
                 the elevated rights of the service account.",
                path.display()
            ),
        }
    }
}

impl std::error::Error for SessionIdentityError {}

/// Environment variable that makes [`service_account_kind`] report
/// `LocalSystem` on a process that is not one.
///
/// **This seam is one-directional by construction and cannot weaken the
/// guard.** It is consulted only on the `NotAService` answer, so it can
/// turn "not a service" into "a service" — never the reverse. A real
/// LocalSystem process reports `LocalSystem` whatever this variable
/// says, and no value of it can make a service-hosted daemon look like
/// an ordinary user.
///
/// It exists because the invariant M13 is built on ("a service spawning
/// an agent without a resolved identity is refused") is otherwise only
/// observable from inside a Windows service, and a test that can only
/// run as SYSTEM is a test that does not run.
pub const FORCE_SERVICE_ACCOUNT_ENV: &str = "AH_M13_FORCE_SERVICE_ACCOUNT";

/// Apply [`FORCE_SERVICE_ACCOUNT_ENV`] to a probed answer.
///
/// Takes the probe's result and returns it unchanged unless it was
/// `NotAService` *and* the variable is set to `1`. Split out so the
/// one-directionality is a unit-testable property rather than a claim in
/// a comment.
fn apply_force_service_override(probed: ServiceAccount) -> ServiceAccount {
    if probed.is_service() {
        // A real service account is never downgraded, whatever the
        // environment says.
        return probed;
    }
    match std::env::var(FORCE_SERVICE_ACCOUNT_ENV).as_deref() {
        Ok("1") => ServiceAccount::LocalSystem,
        _ => ServiceAccount::NotAService,
    }
}

/// Probe the token of the **current process** and report which service
/// account, if any, it belongs to.
///
/// Always [`ServiceAccount::NotAService`] off Windows (modulo the
/// one-directional test seam): no other platform Agent Harbor supports
/// runs its daemon under a machine-omnipotent account by construction,
/// and the Unix privilege story is `ah server drop-privs-exec`, which
/// M13 does not change.
#[cfg(not(windows))]
pub fn service_account_kind() -> ServiceAccount {
    apply_force_service_override(ServiceAccount::NotAService)
}

/// Windows implementation: `OpenProcessToken(TOKEN_QUERY)` →
/// `GetTokenInformation(TokenUser)` → inspect the SID.
///
/// The three service accounts are `S-1-5-18/19/20`: identifier authority
/// 5 (`SECURITY_NT_AUTHORITY`) with exactly one sub-authority. Reading
/// the `SID` fields directly avoids `ConvertSidToStringSidW` and its
/// `LocalFree` dance for what is a two-field comparison.
#[cfg(windows)]
pub fn service_account_kind() -> ServiceAccount {
    apply_force_service_override(probe_service_account_kind())
}

#[cfg(windows)]
fn probe_service_account_kind() -> ServiceAccount {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        GetTokenInformation, SID, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            // Cannot tell. Report "not a service" rather than refusing
            // every spawn on a host where the probe is unavailable — the
            // guard is a safety net over a resolver, not the only
            // control.
            return ServiceAccount::NotAService;
        }
        let mut needed: u32 = 0;
        GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed);
        if needed == 0 {
            CloseHandle(token);
            return ServiceAccount::NotAService;
        }
        let mut buffer = vec![0u8; needed as usize];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            needed,
            &mut needed,
        );
        CloseHandle(token);
        if ok == 0 {
            return ServiceAccount::NotAService;
        }
        let token_user = &*(buffer.as_ptr() as *const TOKEN_USER);
        let sid = token_user.User.Sid as *const SID;
        if sid.is_null() {
            return ServiceAccount::NotAService;
        }
        let sid = &*sid;
        // SECURITY_NT_AUTHORITY is {0,0,0,0,0,5}; the well-known service
        // accounts have exactly one sub-authority.
        if sid.IdentifierAuthority.Value != [0, 0, 0, 0, 0, 5] || sid.SubAuthorityCount != 1 {
            return ServiceAccount::NotAService;
        }
        ServiceAccount::from_well_known_rid(sid.SubAuthority[0])
    }
}

/// **The chokepoint guard.** Called immediately before a process that
/// will run an agent is created.
///
/// Refuses exactly one situation: the spawning process is running as a
/// machine service account *and* the caller did not resolve an identity
/// for the child. In every other combination it returns `Ok(())` and the
/// spawn proceeds unchanged — which is why this is invisible to
/// developer-run `ah task`, to CI, and to the whole Unix path.
///
/// `program` is only used to make the diagnostic name what was about to
/// be spawned.
pub fn guard_agent_spawn(
    identity: &SpawnIdentity,
    program: &str,
) -> Result<(), SessionIdentityError> {
    if identity.resolved().is_some() {
        return Ok(());
    }
    let account = service_account_kind();
    if account.is_service() {
        return Err(SessionIdentityError::ServiceTokenRefused {
            account,
            program: program.to_string(),
        });
    }
    Ok(())
}

/// Test seam for [`guard_agent_spawn`]: the same decision, with the
/// "what account am I" probe supplied by the caller.
///
/// The production guard is `guard_agent_spawn_with(identity, program,
/// service_account_kind())`. Exposed so the negative test can assert the
/// refusal on a host that is not, and cannot be made to be, LocalSystem.
pub fn guard_agent_spawn_with(
    identity: &SpawnIdentity,
    program: &str,
    account: ServiceAccount,
) -> Result<(), SessionIdentityError> {
    if identity.resolved().is_some() {
        return Ok(());
    }
    if account.is_service() {
        return Err(SessionIdentityError::ServiceTokenRefused {
            account,
            program: program.to_string(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn sources_are_ordered_by_decreasing_certainty() {
        assert!(SessionIdentitySource::Configured < SessionIdentitySource::LocalRequester);
        assert!(
            SessionIdentitySource::LocalRequester < SessionIdentitySource::InferredFromWorkspace
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_the_workspace_inference_is_flagged_as_a_guess() {
        assert!(!SessionIdentitySource::Configured.is_inference());
        assert!(!SessionIdentitySource::LocalRequester.is_inference());
        assert!(SessionIdentitySource::InferredFromWorkspace.is_inference());
        assert!(
            SessionIdentitySource::InferredFromWorkspace.explanation().contains("INFERRED"),
            "the inferred source must say so in words, not only in a tag"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn source_tags_are_stable() {
        assert_eq!(SessionIdentitySource::Configured.tag(), "configured");
        assert_eq!(
            SessionIdentitySource::LocalRequester.tag(),
            "local-requester"
        );
        assert_eq!(
            SessionIdentitySource::InferredFromWorkspace.tag(),
            "inferred-from-workspace"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn record_line_names_both_the_user_and_the_step() {
        let identity = ResolvedSessionIdentity::new(
            "alice",
            SessionIdentitySource::InferredFromWorkspace,
            None,
        );
        let line = identity.record_line();
        assert!(line.contains("user=alice"), "{line}");
        assert!(line.contains("source=inferred-from-workspace"), "{line}");
        assert!(line.contains("INFERRED"), "{line}");
    }

    /// The negative test M13 asks for, in its structural form: with the
    /// spawning process reporting a service token, a spawn that was not
    /// given a resolved identity is refused. This does not enumerate
    /// call sites — it pins the behaviour of the single place every
    /// agent spawn passes through, so a NEW call site is covered the
    /// moment it exists.
    #[test]
    #[serial_test::parallel(env)]
    fn service_token_without_a_resolved_identity_is_refused() {
        for account in [
            ServiceAccount::LocalSystem,
            ServiceAccount::LocalService,
            ServiceAccount::NetworkService,
        ] {
            let err = guard_agent_spawn_with(&SpawnIdentity::InheritCallerToken, "claude", account)
                .expect_err("a service account must not be allowed to spawn an agent");
            match &err {
                SessionIdentityError::ServiceTokenRefused {
                    account: got,
                    program,
                } => {
                    assert_eq!(*got, account);
                    assert_eq!(program, "claude");
                }
                other => panic!("wrong error: {other:?}"),
            }
            let rendered = err.to_string();
            assert!(rendered.contains("claude"), "{rendered}");
            assert!(rendered.contains(account.sid().unwrap()), "{rendered}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_resolved_identity_passes_the_guard_even_under_a_service_token() {
        let identity = SpawnIdentity::RunAs(ResolvedSessionIdentity::new(
            "alice",
            SessionIdentitySource::Configured,
            None,
        ));
        guard_agent_spawn_with(&identity, "claude", ServiceAccount::LocalSystem)
            .expect("a resolved identity is exactly what the guard is asking for");
    }

    /// The guard must be invisible to every non-service caller — this is
    /// the "Unix path keeps behaving exactly as it does today"
    /// deliverable, and the reason developer-run `ah task` is unaffected.
    #[test]
    #[serial_test::parallel(env)]
    fn inheriting_the_caller_token_is_fine_when_the_caller_is_not_a_service() {
        guard_agent_spawn_with(
            &SpawnIdentity::InheritCallerToken,
            "claude",
            ServiceAccount::NotAService,
        )
        .expect("an ordinary user spawning an agent as themselves is the normal case");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn well_known_rids_map_to_the_three_service_accounts() {
        assert_eq!(
            ServiceAccount::from_well_known_rid(18),
            ServiceAccount::LocalSystem
        );
        assert_eq!(
            ServiceAccount::from_well_known_rid(19),
            ServiceAccount::LocalService
        );
        assert_eq!(
            ServiceAccount::from_well_known_rid(20),
            ServiceAccount::NetworkService
        );
        assert_eq!(
            ServiceAccount::from_well_known_rid(21),
            ServiceAccount::NotAService
        );
        assert_eq!(
            ServiceAccount::from_well_known_rid(11),
            ServiceAccount::NotAService
        );
    }

    /// A developer box, CI runner and the Unix path must all report
    /// "not a service" — otherwise this guard would break every existing
    /// spawn.
    #[test]
    #[serial_test::parallel(env)]
    fn the_test_process_is_not_a_service_account() {
        assert_eq!(
            service_account_kind(),
            ServiceAccount::NotAService,
            "the test harness must not be running as a machine service account; \
             if it is, every pre-existing agent spawn in this repo would now fail"
        );
    }

    /// The test seam must be provably one-directional: it may only turn
    /// "not a service" into "a service". If it could go the other way it
    /// would be a way to *disable* the guard, which is the one thing it
    /// must never be.
    #[test]
    #[serial_test::parallel(env)]
    fn the_force_override_can_only_tighten_never_relax() {
        // A real service account is returned unchanged whatever the
        // variable says — including when it says nothing.
        for account in [
            ServiceAccount::LocalSystem,
            ServiceAccount::LocalService,
            ServiceAccount::NetworkService,
        ] {
            assert_eq!(
                apply_force_service_override(account),
                account,
                "a real service account must never be downgraded by an environment variable"
            );
        }
        // And the only value that tightens is exactly "1"; there is no
        // "0"/"false" branch that could be reached by a service.
        assert_eq!(
            apply_force_service_override(ServiceAccount::NotAService),
            match std::env::var(FORCE_SERVICE_ACCOUNT_ENV).as_deref() {
                Ok("1") => ServiceAccount::LocalSystem,
                _ => ServiceAccount::NotAService,
            }
        );
    }

    /// The guard runs on **every** agent spawn in the repo, so a leaked
    /// kernel handle here would accumulate across a long-lived process
    /// (the daemon, or a loop driver running dozens of sessions) until
    /// spawns started failing for reasons that would look nothing like
    /// their cause.
    ///
    /// `probe_service_account_kind` opens a token and calls
    /// `GetTokenInformation` twice; this pins that every path closes what
    /// it opened. `GetCurrentProcess()` returns a pseudo-handle that must
    /// NOT be closed, which is the other half of the same bug class.
    #[cfg(windows)]
    #[test]
    #[serial_test::parallel(env)]
    fn the_service_account_probe_leaks_no_handles() {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

        fn handle_count() -> u32 {
            let mut count: u32 = 0;
            unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) };
            count
        }

        // Warm up so one-time allocations elsewhere do not show up as
        // growth attributable to the probe.
        for _ in 0..100 {
            let _ = service_account_kind();
        }
        let before = handle_count();
        for _ in 0..10_000 {
            let _ = service_account_kind();
        }
        let after = handle_count();
        assert!(
            after <= before + 8,
            "the per-spawn service-account probe leaked handles: {before} -> {after} over \
             10000 calls"
        );
    }

    /// The deny-list, in every spelling an attacker or an OS probe can produce.
    ///
    /// A list that only knew `NT AUTHORITY\SYSTEM` would be walked around by
    /// writing `system`, `SYSTEM`, `nt authority/system` or the SID.
    #[test]
    #[serial_test::parallel(env)]
    fn the_service_accounts_are_refused_however_they_are_spelled() {
        for spelling in [
            "SYSTEM",
            "system",
            r"NT AUTHORITY\SYSTEM",
            r"nt authority\system",
            "NT AUTHORITY/SYSTEM",
            "  NT AUTHORITY\\SYSTEM  ",
            "LocalSystem",
            r"NT AUTHORITY\LOCAL SERVICE",
            "NETWORK SERVICE",
            "S-1-5-18",
            "s-1-5-19",
            "S-1-5-20",
            r"NT SERVICE\MSSQLSERVER",
        ] {
            assert_eq!(
                privileged_principal(spelling),
                Some(PrivilegedPrincipal::ServiceAccount),
                "{spelling} is a machine service account"
            );
        }
    }

    /// The Unix superuser, and the group names identity source 3 produces.
    #[test]
    #[serial_test::parallel(env)]
    fn root_and_the_well_known_groups_are_refused() {
        for spelling in ["root", "ROOT", "  root  "] {
            assert_eq!(
                privileged_principal(spelling),
                Some(PrivilegedPrincipal::Superuser),
                "{spelling} is the superuser"
            );
        }
        for spelling in [
            r"BUILTIN\Administrators",
            "Administrators",
            "administrators",
            r"CORP\Domain Admins",
            "Everyone",
            "S-1-5-32-544",
            "wheel",
        ] {
            assert_eq!(
                privileged_principal(spelling),
                Some(PrivilegedPrincipal::GroupOrAlias),
                "{spelling} is a group or alias, and no process can be created as one"
            );
        }
    }

    /// The deny-list is not a general privilege judgement. Refusing every
    /// account that happens to be an administrator would break the
    /// single-account Windows workstation — where the logged-on user IS the
    /// machine's administrator — and would be a judgement configuration cannot
    /// make. Only names that are never a correct answer are refused.
    #[test]
    #[serial_test::parallel(env)]
    fn ordinary_accounts_including_named_administrators_are_not_refused() {
        for name in [
            "alice",
            "Administrator",
            r"CORP\Administrator",
            "admin",
            "ah-enroll",
            "agent",
            "systemd-network",
            "",
            "   ",
        ] {
            assert_eq!(
                privileged_principal(name),
                None,
                "{name:?} is an ordinary account name and must resolve normally"
            );
        }
    }

    /// The diagnostic has to name the account, the category, the precedence
    /// step it came from, and the fact that it cannot be switched off.
    #[test]
    #[serial_test::parallel(env)]
    fn the_privileged_refusal_diagnostic_says_what_happened_and_that_it_is_unconditional() {
        let err = SessionIdentityError::PrivilegedIdentityRefused {
            user: "root".to_string(),
            source: SessionIdentitySource::Configured,
            principal: PrivilegedPrincipal::Superuser,
        };
        let rendered = err.to_string();
        assert!(rendered.contains("root"), "{rendered}");
        assert!(rendered.contains("superuser"), "{rendered}");
        assert!(rendered.contains("configured"), "{rendered}");
        assert!(rendered.contains("cannot be configured off"), "{rendered}");
        assert!(rendered.contains("enforced"), "{rendered}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn workspace_unreadable_diagnostic_names_the_user_and_the_path() {
        let err = SessionIdentityError::WorkspaceUnreadable {
            user: "alice".into(),
            path: PathBuf::from(r"C:\workspaces\repo"),
            detail: "Access is denied. (os error 5)".into(),
        };
        let rendered = err.to_string();
        assert!(rendered.contains("alice"), "{rendered}");
        assert!(rendered.contains("repo"), "{rendered}");
        assert!(rendered.contains("Access is denied"), "{rendered}");
    }
}
