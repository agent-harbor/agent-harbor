// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **credential broker as a process**, and the client seam the proxy reaches
//! it through.
//!
//! TPWI **M20** / M19 residual 1 / M18 residual 1 — the same item, handed on
//! twice. M18 landed every *decision* in `ah-credential-broker` (the closed
//! provider allowlist, the `ValidatedDestination` that makes "auth before
//! validation" not typecheck, the redirect walker, the counted credential read,
//! the redacted carrier, the closed operation surface) and swept all of it. M19
//! built the host-execution confinement the broker account would live beside. What
//! neither built was the **account**: the crate's one production caller used it to
//! *refuse*, because `raw-tls-mitm-launch` runs the proxy and the agent in one
//! process tree under one uid, so for a third-party grant there was no brokered
//! path at all.
//!
//! # The seam, named by the ledger
//!
//! The real secret used to live in [`crate::secret_shielding::ResolvedSecrets`] and
//! be re-inserted by [`crate::request_shield`] **inside the agent's own uid**.
//! Moving it to a process at another uid is a data-handling change through
//! [`crate::mitm`]'s `upstream_request_builder`, and that is exactly where
//! [`rewrite_upstream_for_broker`] acts: the request the proxy builds is addressed
//! to the broker's loopback port instead of to the provider, with the provider
//! named in a relay header. Everything downstream of the seam — `reqwest::Response`,
//! the SSE streaming path, the chunked writer — is untouched, which is the whole
//! reason this shape was chosen over a second transport.
//!
//! # One loopback TCP port, deliberately
//!
//! `third_party_native_minimal_v1` (TPWI M19) governs `CONNECT_TCP` and grants
//! **exactly one** port, so the brokered path and the host-execution profile have
//! to agree about which. A unix socket would need no port at all, and would also
//! need a second transport at the seam above; the single-port TCP endpoint is what
//! keeps the profile and the path consistent while leaving the seam a URL rewrite.
//! [`BrokerEndpoint::loopback`] refuses anything that is not a loopback address, so
//! "the broker is reachable only from this host" is a property of the type rather
//! than of the operator's `--listen` argument.
//!
//! # What is NOT claimed
//!
//! The *proxy* still runs in the agent's uid and still holds the user's own
//! shielding map (`[[secret-shielding.secrets]]` values and their placeholders).
//! That is a different secret with a different owner, and M20 does not move it.
//! What moves is the **provider credential**: it is read from a file by a process
//! at another uid, after that process has hardened itself, and it is injected at
//! egress by `ah_credential_broker::egress::dispatch`. The agent's uid never holds
//! it, and the kernel is what enforces that — see
//! `t_a_granted_session_runs_the_broker_under_its_own_account`.

#![cfg(unix)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ah_credential_broker::egress::dispatch;
use ah_credential_broker::isolation::{IsolationRefusal, Uid};
use ah_credential_broker::relay::{
    BROKER_ADMIN_SOCKET_FILE, BROKER_ENDPOINT_FILE, BROKER_PID_FILE, brokered_request_from_relay,
};
use ah_credential_broker::vault::CredentialVault;
use anyhow::{Context, Result, anyhow, bail};
use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::Response;

/// The cap on a relayed request body.
///
/// Census axis 4 applied to the broker's own entry point: the body arrives from
/// the agent's uid, so it is attacker-supplied as far as the broker is concerned,
/// and `to_bytes` without a bound is an unbounded allocation inside the process
/// that holds the credential. 16 MiB is far above any inference request and far
/// below a memory-pressure problem.
pub const MAX_BROKERED_BODY_BYTES: usize = 16 * 1024 * 1024;

/// The name of the admin-socket subdirectory, which is `0700` and broker-owned.
///
/// A subdirectory rather than the handshake directory itself: the launcher runs at
/// the **agent's** uid and has to read `broker.pid`, so the handshake directory
/// cannot be `0700`. Putting the admin socket one level down is what lets the pid
/// be readable and the socket not be.
pub const BROKER_ADMIN_DIR: &str = "admin";

// ---------------------------------------------------------------------------
// The client seam
// ---------------------------------------------------------------------------

/// A reachable credential broker: **one** loopback TCP port.
///
/// Private field, fallible constructor, no `Default` — the gate-proof pattern,
/// applied to an address. A non-loopback broker endpoint is not refused at dial
/// time; it has no value of this type.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BrokerEndpoint {
    addr: SocketAddr,
}

impl BrokerEndpoint {
    /// The only constructor. Refuses a non-loopback address.
    ///
    /// Also refuses port 0: a wildcard port is a *request to the kernel*, not an
    /// endpoint, and a client that dialled it would dial port 0.
    pub fn loopback(addr: SocketAddr) -> Result<Self> {
        if !addr.ip().is_loopback() {
            bail!(
                "broker_endpoint_not_loopback: {addr} is not a loopback address; the credential \
                 broker is reachable from this host only, and `third_party_native_minimal_v1` \
                 grants exactly one CONNECT_TCP port"
            );
        }
        if addr.port() == 0 {
            bail!("broker_endpoint_port_unset: {addr} names no port");
        }
        Ok(Self { addr })
    }

    /// Parse `ip:port`.
    pub fn parse(raw: &str) -> Result<Self> {
        let addr: SocketAddr = raw
            .parse()
            .with_context(|| format!("broker endpoint {raw:?} is not an ip:port address"))?;
        Self::loopback(addr)
    }

    /// Read the endpoint the broker wrote into its handshake directory.
    ///
    /// The endpoint is read from the **broker's own** file rather than taken from
    /// the launcher's `--listen` argument, for the same reason the uid is read from
    /// `/proc`: a value the launcher remembers asking for is a restatement of its
    /// own intent.
    pub fn from_handshake_dir(dir: &Path) -> Result<Self> {
        let path = dir.join(BROKER_ENDPOINT_FILE);
        let raw = std::fs::read_to_string(&path)
            .with_context(|| format!("read broker endpoint {}", path.display()))?;
        Self::parse(raw.trim())
    }

    /// The address.
    pub const fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Hand this endpoint to the MITM request path.
    ///
    /// The URL rewrite itself lives in [`crate::mitm::CredentialBrokerRelay`]
    /// rather than here, because `mitm.rs` is built on every platform and this
    /// module is not: a `cfg(unix)` rewrite would have forced a `cfg` onto the
    /// config field and onto all nine of its construction sites. The relay header
    /// names still come from `ah_credential_broker::relay` — carried as data into
    /// that type — so the two processes keep one definition of them.
    pub fn into_mitm_relay(self) -> crate::mitm::CredentialBrokerRelay {
        crate::mitm::CredentialBrokerRelay::from_broker_endpoint(self)
    }
}

// ---------------------------------------------------------------------------
// The launch gate
// ---------------------------------------------------------------------------
//
// # The gate's platform scope, stated rather than left to be found
//
// Every quantity this gate decides on is a Linux one. TPWI's third-party grant
// credential isolation profile is written in `ptrace`, `/proc/$PID/{mem,environ}`,
// `CAP_SYS_PTRACE` and yama-ptrace-scope, and the three readers here are
// `/proc`-based: the broker's real uid, its dumpable state
// (`/proc/<pid>/environ`'s owner) and its `RLIMIT_CORE` soft limit
// (`/proc/<pid>/limits`).
//
// Off Linux all three take their fail-safe branch, so the gate REFUSES rather
// than admitting anything it cannot verify -- which is the correct behaviour and
// not a defect. What it cannot do is say why in the kernel's terms: a macOS
// launch is refused `broker_gate_handshake_unreadable` where the decision table
// expects `broker_colocated_with_agent`.
//
// Closing that gap is not a matter of porting the readers. macOS has no
// equivalent of another process's `PR_SET_DUMPABLE` state, and no API to read
// another process's `RLIMIT_CORE` at all; only the pid-to-real-uid reader has an
// analogue (`proc_bsdshortinfo`'s `pbsi_ruid`). Supplying that one alone would
// change the refusal's id without making the broker usable, so it is left
// undone deliberately. The tests for these readers are `cfg(target_os = "linux")`
// for the same reason: a fail-safe branch carries no information about the
// property each one is asserting.

/// Why a launch may not be served.
///
/// A closed set with stable ids, because an operator greps a refusal id and a test
/// asserts one. [`Self::NotIsolated`] and [`Self::NoBroker`] delegate their id to
/// the underlying [`IsolationRefusal`], so the id an operator sees for a kernel-level
/// problem is the kernel-level one (`broker_colocated_with_agent`,
/// `broker_process_is_dumpable`, …) rather than a wrapper's.
#[derive(Debug)]
pub enum BrokerGateRefusal {
    /// Both broker flags were given. A configuration error, not a precedence
    /// puzzle.
    BothFormsGiven,
    /// The handshake directory could not be read, or holds no pid/endpoint.
    HandshakeUnreadable {
        /// The directory.
        dir: PathBuf,
        /// The underlying error, rendered.
        detail: String,
    },
    /// `--credential-broker IP:PORT` is not one loopback port.
    EndpointInvalid {
        /// What was given.
        raw: String,
        /// The underlying error, rendered.
        detail: String,
    },
    /// A broker was named by endpoint only, so there is no pid and therefore no
    /// uid — and under a grant the claim is about the uid the kernel reports.
    IsolationUnverifiable,
    /// A broker was found, and the isolation profile refused it.
    NotIsolated {
        /// The kernel-level reason.
        refusal: IsolationRefusal,
        /// The broker's real uid, as `/proc` reported it.
        broker_uid: Uid,
        /// This process's real uid.
        agent_uid: Uid,
        /// The handshake directory.
        dir: PathBuf,
    },
    /// No broker at all, under a grant — M18's refusal, unchanged.
    NoBroker {
        /// The kernel-level reason, which is co-location by construction.
        refusal: IsolationRefusal,
    },
}

impl BrokerGateRefusal {
    /// The stable, greppable identifier.
    pub fn id(&self) -> &'static str {
        match self {
            Self::BothFormsGiven => "broker_gate_both_forms_given",
            Self::HandshakeUnreadable { .. } => "broker_gate_handshake_unreadable",
            Self::EndpointInvalid { .. } => "broker_gate_endpoint_invalid",
            Self::IsolationUnverifiable => "broker_isolation_unverifiable",
            // Delegated on purpose: the operator-facing id for a kernel-level
            // problem must be the kernel-level one.
            Self::NotIsolated { refusal, .. } | Self::NoBroker { refusal } => refusal.id(),
        }
    }

    /// The `io::ErrorKind` the CLI reports this as.
    ///
    /// `PermissionDenied` for a security decision and `InvalidInput` for a
    /// configuration mistake, kept distinct so a caller can tell "you wrote the
    /// flags wrong" from "the kernel says no".
    pub fn io_error_kind(&self) -> std::io::ErrorKind {
        match self {
            Self::BothFormsGiven
            | Self::HandshakeUnreadable { .. }
            | Self::EndpointInvalid { .. } => std::io::ErrorKind::InvalidInput,
            Self::IsolationUnverifiable | Self::NotIsolated { .. } | Self::NoBroker { .. } => {
                std::io::ErrorKind::PermissionDenied
            }
        }
    }
}

impl std::fmt::Display for BrokerGateRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BothFormsGiven => write!(
                f,
                "{id}: --credential-broker and --credential-broker-dir are two forms of one \
                 input; pass one. Prefer --credential-broker-dir: it reads the endpoint and the \
                 pid out of the broker's own handshake files, so the uid in the isolation \
                 profile is one the kernel reported rather than one this launcher assumed.",
                id = self.id()
            ),
            Self::HandshakeUnreadable { dir, detail } => write!(
                f,
                "{id}: credential broker handshake directory {}: {detail}",
                dir.display(),
                id = self.id()
            ),
            Self::EndpointInvalid { raw, detail } => write!(
                f,
                "{id}: --credential-broker {raw:?}: {detail}",
                id = self.id()
            ),
            Self::IsolationUnverifiable => write!(
                f,
                "{id}: --credential-broker names an endpoint but no handshake directory, so this \
                 launcher cannot read the broker's pid and therefore cannot read its real uid \
                 from /proc. A third-party BYOS grant requires --credential-broker-dir, because \
                 the claim is about the uid the kernel reports and not about a port being open.",
                id = self.id()
            ),
            Self::NotIsolated {
                refusal,
                broker_uid,
                agent_uid,
                dir,
            } => write!(
                f,
                "{refusal}\nthe credential broker at {} runs as uid {broker_uid} and this \
                 launcher runs as uid {agent_uid}; a third-party BYOS grant needs them to \
                 differ, with the broker hardened and its admin socket unreachable from the \
                 agent's uid.",
                dir.display()
            ),
            Self::NoBroker { refusal } => write!(
                f,
                "{refusal}\n`raw-tls-mitm-launch` runs the proxy and the agent in one process \
                 tree under one uid, so it cannot serve a third-party BYOS grant on its own. \
                 Start a credential broker under a dedicated service account \
                 (`llm-api-proxy credential-broker-serve --dir <DIR> --secret-file <PATH>`) and \
                 pass `--credential-broker-dir <DIR>`."
            ),
        }
    }
}

impl std::error::Error for BrokerGateRefusal {}

/// Decide whether this launch may serve a third-party grant, and through which
/// broker (TPWI **M20** / M19 residual 1 / M18 residual 1).
///
/// # The whole decision, enumerated
///
/// | trust class | broker input | outcome |
/// |---|---|---|
/// | `trusted-local` | none | `Ok(None)` — the pre-M18 path, unchanged |
/// | `trusted-local` | endpoint or dir | `Ok(Some(relay))` — permitted; brokering is strictly safer |
/// | `third-party-no-store` | none | **refused** (`broker_colocated_with_agent`), exactly as M18 refused it |
/// | `third-party-no-store` | endpoint only | **refused** (`broker_isolation_unverifiable`) |
/// | `third-party-no-store` | dir | `Ok(Some(relay))` **iff** `CredentialIsolationProfile::establish` yields a witness |
/// | either | both | **refused** (`broker_gate_both_forms_given`) |
///
/// Two rows earn their place. The **second** matters because a local session may
/// use a broker: refusing it would make the brokered path reachable only from a
/// grant, and then the only way to exercise it would be to hold one — which is how
/// a path ends up untested. The **fourth** matters because "there is a broker" is
/// not the claim this milestone makes: *"the broker's real uid differs from the
/// agent's"* is, and an endpoint without a pid cannot support it.
///
/// # Every uid here is an observation
///
/// There is deliberately no `--broker-uid`. `broker_pid_and_real_uid` reads the pid
/// the broker published and then asks the kernel what that pid runs as;
/// `agent_uid` is this process's own `getuid`; and `broker_dumpable` is read from
/// the **ownership of the broker's own `/proc` entry**, because
/// `prctl(PR_SET_DUMPABLE, 0)` re-owns `/proc/<pid>` to `root:root` and there is no
/// way to ask another process's `prctl` directly. A launcher that trusted its own
/// flags would be restating its intent, which is the shape M18's verification
/// rejected.
///
/// # The witness is used, not consulted and discarded
///
/// `establish`'s `IsolatedBrokerWitness` is produced on the branch that returns the
/// relay, so a launch that did not establish has no path to a brokered relay. That
/// is the difference between a check whose answer is load-bearing and one that
/// compiles clean while being ignored — the half `dead_code` cannot find.
pub fn resolve_credential_broker(
    session_trust: &ah_config_types::session_trust::SessionTrustClass,
    broker_endpoint: Option<&str>,
    broker_dir: Option<&Path>,
    colocated_admin_dir: &Path,
) -> Result<Option<crate::mitm::CredentialBrokerRelay>, BrokerGateRefusal> {
    use ah_credential_broker::isolation::{
        CredentialIsolationProfile, core_dumps_disabled, current_uid, process_is_dumpable,
    };

    // The two flags are two forms of one input, and naming both is a configuration
    // error rather than a precedence puzzle. Checked FIRST, so a caller that
    // passed both never reaches a branch that silently prefers one.
    if broker_endpoint.is_some() && broker_dir.is_some() {
        return Err(BrokerGateRefusal::BothFormsGiven);
    }

    // The handshake-directory form, which is the only one that yields a pid and
    // therefore the only one a third-party grant can use.
    if let Some(dir) = broker_dir {
        let endpoint = BrokerEndpoint::from_handshake_dir(dir).map_err(|e| {
            BrokerGateRefusal::HandshakeUnreadable {
                dir: dir.to_path_buf(),
                detail: format!("{e:#}"),
            }
        })?;
        let (broker_pid, broker_uid) =
            broker_pid_and_real_uid(dir).map_err(|e| BrokerGateRefusal::HandshakeUnreadable {
                dir: dir.to_path_buf(),
                detail: format!("{e:#}"),
            })?;

        if session_trust.third_party_no_store().is_some() {
            let agent_uid = current_uid();
            let profile = CredentialIsolationProfile {
                broker_uid,
                agent_uid,
                storage_mode:
                    ah_config_types::credential_storage::CredentialStorageMode::BrokerOnly,
                // BOTH hardening facts are read from the BROKER's `/proc`, not
                // from this process. `core_dumps_disabled()` reads *this*
                // process's `RLIMIT_CORE`, and the field is about the broker's —
                // the launcher's own soft limit is whatever the invoking shell
                // left it at, which on an ordinary host is `unlimited`. The first
                // run of `t_a_granted_session_runs_the_broker_under_its_own_account`
                // refused a correctly-hardened broker with
                // `broker_core_dumps_enabled` for exactly that reason, which is
                // census axis 5's companion defect ("a field populated by
                // something other than the thing it names") found by the fixture
                // rather than by reading.
                core_dumps_disabled: broker_proc_core_dumps_disabled(broker_pid),
                broker_dumpable: broker_proc_is_dumpable(broker_pid, broker_uid),
                admin_socket_dir: Some(dir.join(BROKER_ADMIN_DIR).display().to_string()),
                // The admin directory is 0700 and owned by the broker's uid, which
                // the broker itself established. The agent's *denial* on it is
                // asserted by `ah-credential-broker`'s isolation probe rather than
                // inferred here — this list is the launcher's observation of who
                // owns it, and the kernel is what enforces the consequence.
                admin_socket_readers: vec![broker_uid],
            };
            let _witness =
                profile.establish().map_err(|refusal| BrokerGateRefusal::NotIsolated {
                    refusal,
                    broker_uid,
                    agent_uid,
                    dir: dir.to_path_buf(),
                })?;
            tracing::info!(
                %broker_pid,
                %broker_uid,
                %agent_uid,
                endpoint = %endpoint.addr(),
                "credential broker: isolation profile established; provider requests are brokered"
            );
        } else {
            tracing::info!(
                %broker_pid,
                %broker_uid,
                endpoint = %endpoint.addr(),
                "credential broker: brokering provider requests for a trusted-local session"
            );
        }
        return Ok(Some(endpoint.into_mitm_relay()));
    }

    // The bare-endpoint form: no pid, so no uid, so no isolation profile.
    if let Some(raw) = broker_endpoint {
        let endpoint =
            BrokerEndpoint::parse(raw).map_err(|e| BrokerGateRefusal::EndpointInvalid {
                raw: raw.to_string(),
                detail: format!("{e:#}"),
            })?;
        if session_trust.third_party_no_store().is_some() {
            return Err(BrokerGateRefusal::IsolationUnverifiable);
        }
        return Ok(Some(endpoint.into_mitm_relay()));
    }

    // No broker. Under a grant this is M18's refusal, unchanged.
    if session_trust.third_party_no_store().is_some() {
        let uid = current_uid();
        let profile = CredentialIsolationProfile {
            // The broker (this process, which would hold the shielding map and the
            // upstream connection) and the agent (the child) are the same uid.
            // That is the defect.
            broker_uid: uid,
            agent_uid: uid,
            storage_mode: ah_config_types::credential_storage::CredentialStorageMode::BrokerOnly,
            core_dumps_disabled: core_dumps_disabled(),
            broker_dumpable: process_is_dumpable(),
            admin_socket_dir: Some(colocated_admin_dir.display().to_string()),
            admin_socket_readers: vec![uid],
        };
        // `ok_or_else` rather than `expect`: the standard's rule is to prefer a
        // shape where the impossible case has no representation, and this one has
        // none — there is no arm that proceeds without a broker.
        let refusal = profile.establish().err().ok_or(BrokerGateRefusal::IsolationUnverifiable)?;
        return Err(BrokerGateRefusal::NoBroker { refusal });
    }
    Ok(None)
}

/// Whether the broker process is still `dumpable`, read from the **ownership of
/// its own `/proc` entry**.
///
/// `prctl(PR_SET_DUMPABLE, 0)` makes the kernel re-own `/proc/<pid>` to `root:root`
/// (proc(5): *"if the dumpable flag is 0, the ownership of files in /proc/[pid] is
/// changed to root:root"*), so an entry still owned by the broker's own uid means
/// the broker did not harden. There is no way to ask another process's `prctl`
/// directly, and reading *this* process's bit would answer a question about the
/// wrong process — the axis-5 companion defect ("a field populated by a constant
/// satisfies a type without satisfying a requirement") one frame out.
///
/// A `stat` that fails reads as **dumpable**, which is the fail-safe direction: an
/// unreadable hardening state is not a hardened one, and the caller's action on
/// `true` is to refuse the launch.
pub fn broker_proc_is_dumpable(
    pid: ah_credential_broker::Pid,
    broker_uid: ah_credential_broker::Uid,
) -> bool {
    let path = format!("/proc/{pid}/environ");
    match ah_credential_broker::isolation::owner_uid(Path::new(&path)) {
        Ok(owner) => owner == broker_uid,
        Err(_) => true,
    }
}

/// Whether the **broker process's** `RLIMIT_CORE` soft limit is zero, read from
/// its own `/proc/<pid>/limits`.
///
/// `ah_credential_broker::isolation::core_dumps_disabled` answers this for the
/// **calling** process, which is the right question only when the caller *is* the
/// broker. For the launcher it is the wrong process: the launcher's own soft limit
/// is whatever the invoking shell left it at, which on an ordinary host is
/// `unlimited`. There is no syscall to read another process's `getrlimit`, so
/// `/proc/<pid>/limits` is the reader — the same file the isolation probe uses for
/// its own `*.core_limit` observations, so the launcher and the probe agree about
/// the quantity by construction rather than by coincidence.
///
/// An unreadable or unparseable `limits` reads as **dumps enabled**, which is the
/// fail-safe direction: an unknown hardening state is not a hardened one, and the
/// caller refuses the launch on `false`.
pub fn broker_proc_core_dumps_disabled(pid: ah_credential_broker::Pid) -> bool {
    let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/limits")) else {
        return false;
    };
    text.lines()
        .find(|line| line.starts_with("Max core file size"))
        // `/proc/<pid>/limits` is a fixed-width table:
        // `Max core file size        <soft>    <hard>    bytes`. The soft limit is
        // the 5th whitespace-separated field because the name is four words.
        .and_then(|line| line.split_whitespace().nth(4).map(ToOwned::to_owned))
        .is_some_and(|soft| soft == "0")
}

// ---------------------------------------------------------------------------
// The daemon
// ---------------------------------------------------------------------------

/// Proof that this process hardened itself **before** the credential existed in
/// it.
///
/// Private field, no public constructor, no `Default`. The only producer is
/// [`harden_then_load_credential`], which performs the two steps in one call — so
/// "read the secret, then harden" is not a thing a caller can write. The ordering
/// also remains *observable from outside the process*: the probe reads
/// `/proc/<broker>/limits` and the `/proc` entry owner, which is what the type
/// cannot prove.
#[derive(Debug)]
pub struct HardenedBrokerProcess {
    _sealed: (),
}

/// Harden this process, then load the credential from `secret_file`, then unlink
/// it.
///
/// # The order is the point, and it is one function for that reason
///
/// `setrlimit(RLIMIT_CORE, 0)` and `prctl(PR_SET_DUMPABLE, 0)` have to happen
/// **before** the secret is in this address space, or a `kill -ABRT` in the window
/// between writes it to a file. Two functions a caller sequences is two functions a
/// caller can sequence wrongly, and census axis 6 is explicit that *whether* a
/// check runs and *when* it runs are different questions. So there is one call.
///
/// # Why a file and not an environment variable
///
/// `/proc/<pid>/environ` reports the environment block **as it was at `exec`**, so
/// `std::env::remove_var` does not remove a secret from it — the scrub reads as
/// defence and is not. A file is read once, zeroed over, and unlinked, and the
/// credential then exists only in this process's heap, which is the thing the uid
/// separation and `PR_SET_DUMPABLE(0)` protect.
pub fn harden_then_load_credential(
    secret_file: &Path,
) -> Result<(HardenedBrokerProcess, CredentialVault)> {
    ah_credential_broker::isolation::harden_current_process()
        .map_err(|e| anyhow!("broker refusing to hold a credential: {e}"))?;
    let hardened = HardenedBrokerProcess { _sealed: () };

    let secret = std::fs::read_to_string(secret_file)
        .with_context(|| format!("read the broker credential from {}", secret_file.display()))?;
    let secret = secret.split_whitespace().next().unwrap_or("").to_string();
    if secret.is_empty() {
        bail!(
            "broker_credential_empty: {} held no credential; an empty credential would be \
             injected as an empty header, which a provider reports as an auth failure and an \
             operator reads as a broker bug",
            secret_file.display()
        );
    }
    // Best-effort overwrite, then unlink. Neither is what the isolation claim rests
    // on — that is the kernel refusing a cross-uid read — and saying which is
    // load-bearing is the point of this comment.
    let _ = std::fs::write(secret_file, vec![0u8; secret.len()]);
    let _ = std::fs::remove_file(secret_file);
    Ok((hardened, CredentialVault::with_secret(secret)))
}

/// How the broker reaches the provider.
///
/// # Why a CONNECT proxy and not a DNS override
///
/// The first version of this used `reqwest::ClientBuilder::resolve`, and it was
/// **silently wrong**: hyper's connector overwrites the resolved port with the
/// URI's, so a DNS override to `127.0.0.1:41234` sends traffic to `127.0.0.1:443`.
/// reqwest documents it (*"any port in the overridden addr will be ignored"*) and
/// the only way to see it is to read that sentence, because the build succeeds and
/// the connection fails later for what looks like an unrelated reason. Recorded
/// here because the natural fix — put the port in the URL — is unavailable: the
/// broker assembles the provider URL from the **validated** parts and
/// `validate_destination` refuses a non-default port, which is correct and is what
/// makes the port unavailable.
///
/// So the reachability knob is an HTTP **CONNECT proxy**, which is the mechanism an
/// operator behind a corporate proxy needs anyway. It is also strictly safer than a
/// DNS override as a credential-handling matter: the TLS session runs end to end
/// through the tunnel, so the certificate is still validated for the provider's own
/// name under the configured trust root, the SNI and `Host` are still the
/// provider's, and the proxy cannot read the credential.
/// [`BrokerUpstreamConfig::proxy_loopback_only`] refuses anything but a loopback
/// proxy, so the knob cannot point off-host at all.
#[derive(Clone, Debug, Default)]
pub struct BrokerUpstreamConfig {
    /// An extra trust root for the provider hop.
    pub ca_cert_path: Option<PathBuf>,
    /// A loopback CONNECT proxy URL, when one is configured.
    proxy: Option<String>,
}

impl BrokerUpstreamConfig {
    /// Start from an extra trust root and no proxy.
    ///
    /// A constructor rather than `..Default::default()` on a struct literal,
    /// because `proxy` is **private**: the only way to set it is
    /// [`Self::proxy_loopback_only`], which refuses a non-loopback proxy. A public
    /// field would be a second route past that refusal, which is the escape-hatch
    /// shape ("a relaxation mechanism that can reach the control it was not meant
    /// to relax").
    pub fn with_ca_cert(ca_cert_path: Option<PathBuf>) -> Self {
        Self {
            ca_cert_path,
            proxy: None,
        }
    }

    /// Set the CONNECT proxy. Refuses anything that is not a loopback `http://`
    /// URL.
    ///
    /// `https://` is refused too, and deliberately: a TLS-wrapped hop to a
    /// loopback proxy adds a second certificate decision with no security content,
    /// and the tunnel inside it is end-to-end TLS regardless.
    pub fn proxy_loopback_only(&mut self, url: &str) -> Result<()> {
        let parsed = reqwest::Url::parse(url)
            .with_context(|| format!("broker upstream proxy {url:?} is not a URL"))?;
        if parsed.scheme() != "http" {
            bail!(
                "broker_upstream_proxy_scheme_not_http: {url:?} must be an http:// loopback \
                 proxy; the tunnel inside it carries end-to-end TLS, so wrapping the hop adds a \
                 second certificate decision with no security content"
            );
        }
        // Parsed as an IP, so a NAME is refused rather than resolved: resolving it
        // here would make the check a question about DNS at config time, and DNS
        // can answer differently at connect time — the TOCTOU shape one layer out.
        // The bracket strip is for the IPv6 form, which `host_str` returns as
        // `[::1]`.
        let host_is_loopback = parsed
            .host_str()
            .map(|host| host.trim_start_matches('[').trim_end_matches(']'))
            .and_then(|host| host.parse::<std::net::IpAddr>().ok())
            .is_some_and(|ip| ip.is_loopback());
        if !host_is_loopback {
            bail!(
                "broker_upstream_proxy_not_loopback: refusing {url:?}; the proxy exists for a \
                 local staging endpoint or a host-local corporate proxy, and anything else \
                 would make it a reachability knob pointing off-host"
            );
        }
        if parsed.port().is_none() {
            bail!("broker_upstream_proxy_port_unset: {url:?} names no port");
        }
        self.proxy = Some(url.to_string());
        Ok(())
    }

    /// The configured proxy, for a diagnostic and for a test.
    pub fn proxy(&self) -> Option<&str> {
        self.proxy.as_deref()
    }

    fn client(&self) -> Result<reqwest::Client> {
        let mut builder = reqwest::Client::builder().use_rustls_tls();
        if let Some(path) = &self.ca_cert_path {
            let pem = std::fs::read(path)
                .with_context(|| format!("read broker upstream CA cert {}", path.display()))?;
            let cert = reqwest::Certificate::from_pem(&pem)
                .with_context(|| format!("parse broker upstream CA cert {}", path.display()))?;
            builder = builder.add_root_certificate(cert);
        }
        if let Some(url) = &self.proxy {
            builder = builder.proxy(
                reqwest::Proxy::all(url.as_str())
                    .with_context(|| format!("build the broker's upstream proxy {url}"))?,
            );
        }
        builder.build().context("build the broker's upstream client")
    }
}

/// Everything the daemon needs.
pub struct BrokerDaemonConfig {
    /// The handshake directory. Must be writable by the broker's uid and
    /// traversable by the agent's, because the launcher reads `broker.pid` from it.
    pub dir: PathBuf,
    /// The address to bind. Port 0 is fine here — the *bound* port is what goes
    /// into `broker.endpoint`, and `BrokerEndpoint` refuses port 0 on the way out.
    pub listen_addr: SocketAddr,
    /// The file the credential is read from, then zeroed and unlinked.
    ///
    /// **It must live in a directory the broker's uid can write to.** `unlink(2)`
    /// takes write permission on the *directory*, not on the file, so a credential
    /// file placed in a directory the launcher owns survives the read — the daemon
    /// does the right thing and the file is still there. That is a deployment
    /// constraint on whoever starts the broker, and it is stated here because the
    /// failure is silent from the daemon's side: it has no way to distinguish "I
    /// could not unlink" from "I was given a path I do not own", and refusing to
    /// serve over a failed cleanup would be worse than serving with the file
    /// present. Putting it in [`Self::dir`] satisfies the constraint.
    pub secret_file: PathBuf,
    /// How to reach the provider.
    pub upstream: BrokerUpstreamConfig,
}

struct BrokerState {
    /// One reader at a time. `CredentialVault` is deliberately not `Sync` — *"a
    /// credential shared across threads is a credential in more stacks than one"* —
    /// so the mutex is what makes it usable from a server at all, and it preserves
    /// that property rather than working around it.
    vault: Mutex<CredentialVault>,
    client: reqwest::Client,
}

/// The mode of the two handshake files, `broker.pid` and `broker.endpoint`.
///
/// The handshake is the broker's published interface for a launcher running at
/// **another** uid (the agent's), so the launcher must be able to read it whatever
/// umask the broker was started with: under a service manager's `UMask=0077` the
/// files used to come out `0600` and the gate refused every third-party-grant launch
/// as `broker_gate_handshake_unreadable`. Neither file holds a secret: one is a pid,
/// the other a loopback `ip:port`.
///
/// World-readable rather than `0640` and a group: a group-readable mode needs a
/// group that both the broker's and the agent's accounts are in, and nothing that
/// starts the two accounts provides one today (`tpwi-m20-broker-probe` runs each at
/// its own uid with its own gid). [`write_handshake`] is the one place that sets the
/// mode, so a shared group can replace it there once the accounts have one.
pub const HANDSHAKE_FILE_MODE: u32 = 0o644;

/// Publish the handshake into `dir`: `broker.pid` first, `broker.endpoint` LAST
/// (the order `serve` explains), each with [`HANDSHAKE_FILE_MODE`].
///
/// Each file is written under a temporary name in the same directory, given its
/// mode on the open file, and then renamed into place. The mode is set with
/// `fchmod` after creation because the mode passed when creating a file is masked
/// by the umask as well; the rename means a launcher never reads a partly written
/// file, nor one that still has the creation mode.
pub fn write_handshake(dir: &Path, pid: u32, endpoint: &BrokerEndpoint) -> Result<()> {
    publish_handshake_file(dir, BROKER_PID_FILE, &pid.to_string())?;
    publish_handshake_file(dir, BROKER_ENDPOINT_FILE, &endpoint.addr().to_string())
}

/// Write one handshake file: temporary name, contents, mode, rename.
fn publish_handshake_file(dir: &Path, name: &str, contents: &str) -> Result<()> {
    let target = dir.join(name);
    let staging = dir.join(format!(".{name}.tmp.{}", std::process::id()));
    // Discarded on purpose: a missing file is the usual case, and a leftover that
    // cannot be removed makes the `create_new` below fail and say so.
    let _ = std::fs::remove_file(&staging);
    let written = stage_then_rename(&staging, &target, contents);
    if written.is_err() {
        // Discarded on purpose: the error being returned is the one that matters.
        let _ = std::fs::remove_file(&staging);
    }
    written
}

/// Create `staging`, write `contents`, set [`HANDSHAKE_FILE_MODE`] on the open file
/// and rename it to `target`.
fn stage_then_rename(staging: &Path, target: &Path, contents: &str) -> Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(staging)
        .with_context(|| format!("create {}", staging.display()))?;
    file.write_all(contents.as_bytes())
        .with_context(|| format!("write {}", staging.display()))?;
    file.set_permissions(std::fs::Permissions::from_mode(HANDSHAKE_FILE_MODE))
        .with_context(|| format!("chmod {HANDSHAKE_FILE_MODE:o} {}", staging.display()))?;
    file.sync_all().with_context(|| format!("sync {}", staging.display()))?;
    std::fs::rename(staging, target)
        .with_context(|| format!("rename {} to {}", staging.display(), target.display()))
}

/// Run the broker until the process is killed.
///
/// Returns only on a bind or hardening failure: a broker that cannot harden must
/// not hold a credential, and a broker that cannot bind has nothing to serve.
pub async fn serve(config: BrokerDaemonConfig) -> Result<()> {
    // 1. Harden, then load. One call, so the order cannot be got wrong.
    let (_hardened, vault) = harden_then_load_credential(&config.secret_file)?;

    // 2. The listener. Bound before the handshake files are written, so a reader
    //    that sees `broker.endpoint` can connect to it.
    let listener = tokio::net::TcpListener::bind(config.listen_addr)
        .await
        .with_context(|| format!("bind the credential broker on {}", config.listen_addr))?;
    let bound = listener.local_addr().context("read the broker's bound address")?;
    let endpoint = BrokerEndpoint::loopback(bound)?;

    // 3. The admin socket, inside a 0700 subdirectory owned by this uid. The
    //    agent's denial on it is a filesystem-ownership denial rather than a check
    //    inside a handler, which is the mechanism
    //    `EscapeStage::AdminSocket` names.
    let admin_dir = config.dir.join(BROKER_ADMIN_DIR);
    std::fs::create_dir_all(&admin_dir)
        .with_context(|| format!("create broker admin dir {}", admin_dir.display()))?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&admin_dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("chmod 0700 {}", admin_dir.display()))?;
    }
    let admin_socket = admin_dir.join(BROKER_ADMIN_SOCKET_FILE);
    let _ = std::fs::remove_file(&admin_socket);
    let admin_listener = tokio::net::UnixListener::bind(&admin_socket)
        .with_context(|| format!("bind broker admin socket {}", admin_socket.display()))?;
    {
        // `?`, not `let _ =`. This was a discarded result in the first draft and
        // the hand audit for census-axis-3's "a check that IS called and whose
        // answer is discarded" is what found it: the directory above is `0700` so
        // the socket's own mode is defence in depth, but a broker that could not
        // set it must say so rather than serve with whatever the umask left.
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&admin_socket, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("chmod 0600 {}", admin_socket.display()))?;
    }
    tokio::spawn(async move {
        // `while let Ok(..)` rather than `loop { match … Err => break } }`: the two
        // are the same control flow and clippy's `while_let_loop` says so. The
        // **break on error is the deliberate part** and is kept: a persistent
        // `accept` error (EMFILE, the socket unlinked under us) must stop the loop
        // rather than spin it, because a busy-loop in the process that holds the
        // credential is a self-inflicted denial of service. Census row `B19` probes
        // the `continue` version.
        while let Ok((mut stream, _)) = admin_listener.accept().await {
            use tokio::io::AsyncWriteExt as _;
            // The production operation surface. `Health` carries no
            // credential-derived value — not the length, not a fingerprint — which
            // `BrokerOperation::response_may_contain_credential_derived_data`
            // asserts for every operation. The write's result is discarded on
            // purpose: a failed write is a client that hung up, which is not the
            // broker's problem and is not a security decision.
            let _ = stream.write_all(b"health ok\n").await;
        }
    });

    let state = Arc::new(BrokerState {
        vault: Mutex::new(vault),
        client: config.upstream.client()?,
    });

    // 4. The handshake, LAST. A launcher that can read `broker.pid` can read
    //    `/proc/<pid>/status`, and by the time it can, the broker is hardened,
    //    holding its credential, and listening. Writing the pid earlier would let a
    //    launcher establish an isolation profile against a process that had not yet
    //    hardened — the window census axis 6 exists to find.
    write_handshake(&config.dir, std::process::id(), &endpoint)?;

    let router = Router::new().fallback(relay_handler).with_state(state);
    axum::serve(listener, router).await.context("serve the credential broker")
}

/// The broker's one HTTP handler.
///
/// Every refusal below returns a status and a **refusal id**, and nothing else.
/// Not the credential, not its length, not the provider account — the broker's
/// operation surface declares that no response may contain credential-derived
/// data, and an error body is a response.
async fn relay_handler(
    State(state): State<Arc<BrokerState>>,
    request: axum::extract::Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let method = parts.method.as_str().to_string();
    let path = parts.uri.path().to_string();
    let query = parts.uri.query().map(ToOwned::to_owned);
    let headers: Vec<(String, String)> = parts
        .headers
        .iter()
        .filter_map(|(name, value)| {
            value.to_str().ok().map(|v| (name.as_str().to_string(), v.to_string()))
        })
        .collect();

    // The BODY CAP comes before the translation, and its position is the point: the
    // body is the only unbounded thing in the request, and a cap checked after the
    // read is not a cap.
    let body = match axum::body::to_bytes(body, MAX_BROKERED_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return refusal(StatusCode::PAYLOAD_TOO_LARGE, "broker_relay_body_too_large");
        }
    };

    let brokered = match brokered_request_from_relay(&method, &path, query.as_deref(), &headers) {
        Ok(request) => request,
        Err(refused) => {
            tracing::warn!(
                id = refused.id(),
                "credential broker refused a relay envelope"
            );
            return refusal(StatusCode::BAD_REQUEST, refused.id());
        }
    };

    // `dispatch` is the crate's whole public entry point: validate, then authorize,
    // then walk the redirect chain. The credential read happens inside it and
    // nowhere else, and it happens only after `validate_destination` returned a
    // `ValidatedDestination`.
    let authorized = {
        let vault = match state.vault.lock() {
            Ok(vault) => vault,
            // A poisoned mutex means a previous handler panicked while holding the
            // credential. Refusing is the only safe answer: recovering the guard
            // would hand the credential to a handler running after an unknown
            // partial state.
            Err(_) => {
                return refusal(StatusCode::SERVICE_UNAVAILABLE, "broker_vault_unavailable");
            }
        };
        match dispatch(&brokered, &vault, &[]) {
            Ok(authorized) => authorized,
            Err(refused) => {
                tracing::warn!(id = refused.id(), "credential broker refused a destination");
                return refusal(StatusCode::FORBIDDEN, refused.id());
            }
        }
    };

    // The provider hop. `authorized.url` is assembled from the validated parts
    // rather than echoed from the caller's string, so the bytes go where the
    // allowlist said and not where the caller wrote.
    let mut upstream = match reqwest::Method::from_bytes(authorized.method.as_bytes()) {
        Ok(method) => state.client.request(method, &authorized.url),
        Err(_) => return refusal(StatusCode::BAD_REQUEST, "broker_relay_bad_method"),
    };
    for (name, value) in &authorized.headers {
        if forward_to_provider(name) {
            upstream = upstream.header(name, value);
        }
    }
    let response = match upstream.body(body).send().await {
        Ok(response) => response,
        Err(error) => {
            // The error is rendered WITHOUT the request: `reqwest::Error`'s
            // `Display` includes the URL but never a header, and the
            // `AuthorizedRequest` it came from has a redacted `Debug` precisely so
            // a `?authorized` here could not leak. Logged at warn with the error
            // only.
            tracing::warn!(%error, "credential broker upstream request failed");
            return refusal(StatusCode::BAD_GATEWAY, "broker_upstream_unreachable");
        }
    };

    let status = response.status();
    let mut out = Response::builder().status(status);
    {
        let out_headers = out.headers_mut().expect("a fresh builder has headers");
        for (name, value) in response.headers() {
            if forward_to_proxy(name.as_str()) {
                out_headers.insert(name.clone(), value.clone());
            }
        }
    }
    match out.body(Body::from_stream(response.bytes_stream())) {
        Ok(response) => response,
        Err(_) => refusal(
            StatusCode::INTERNAL_SERVER_ERROR,
            "broker_response_build_failed",
        ),
    }
}

/// A refusal response: a status, the refusal id, and nothing else.
fn refusal(status: StatusCode, id: &'static str) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        HeaderName::from_static("ah-broker-refusal"),
        HeaderValue::from_static(id),
    );
    let mut response = Response::new(Body::from(format!("{id}\n")));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}

/// Hop-by-hop and relay headers the broker does not pass to the provider.
fn forward_to_provider(name: &str) -> bool {
    !matches!(
        name.to_ascii_lowercase().as_str(),
        "connection"
            | "content-length"
            | "host"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

/// Hop-by-hop headers the broker does not pass back to the proxy.
fn forward_to_proxy(name: &str) -> bool {
    !matches!(
        name.to_ascii_lowercase().as_str(),
        "connection"
            | "content-length"
            | "keep-alive"
            | "transfer-encoding"
            | "trailer"
            | "upgrade"
    )
}

/// Read the broker's pid from its handshake directory, and its **real uid** from
/// that pid's own `/proc/<pid>/status`.
///
/// This is the launcher's half of M20's central claim, and the two reads are
/// deliberately from different places: the pid is what the broker published, and
/// the uid is what the **kernel** says that pid is running as. A launcher that
/// trusted its own `--broker-uid` argument would be restating its intent, which is
/// exactly the shape M18's verification rejected.
pub fn broker_pid_and_real_uid(
    dir: &Path,
) -> Result<(ah_credential_broker::Pid, ah_credential_broker::Uid)> {
    let path = dir.join(BROKER_PID_FILE);
    let raw = std::fs::read_to_string(&path)
        .with_context(|| format!("read broker pid {}", path.display()))?;
    let pid: u32 = raw
        .trim()
        .parse()
        .with_context(|| format!("{} does not hold a pid", path.display()))?;
    let pid = ah_credential_broker::Pid(pid);
    let uid = ah_credential_broker::isolation::proc_real_uid(pid)
        .with_context(|| format!("read the real uid of broker pid {pid} from /proc"))?;
    Ok((pid, uid))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loopback(port: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], port))
    }

    /// The endpoint type refuses everything that is not one loopback port, and
    /// **accepts** the one shape that is — without the positive control the
    /// refusals are consistent with a constructor that refuses everything.
    #[test]
    fn t_a_broker_endpoint_is_one_loopback_port() {
        let endpoint = BrokerEndpoint::loopback(loopback(41234)).expect("loopback is accepted");
        assert_eq!(endpoint.addr().port(), 41234);
        assert_eq!(
            BrokerEndpoint::parse("127.0.0.1:41234").expect("parses").addr(),
            loopback(41234)
        );
        // IPv6 loopback is also loopback, so the check is about the property and
        // not about a literal.
        BrokerEndpoint::parse("[::1]:41234").expect("::1 is loopback");

        for refused in [
            // A routable address: the broker would be reachable off-host.
            "10.0.0.5:41234",
            "0.0.0.0:41234",
            "203.0.113.7:443",
            // A loopback address with no port.
            "127.0.0.1:0",
            // Not an address at all.
            "localhost:41234",
            "",
        ] {
            assert!(
                BrokerEndpoint::parse(refused).is_err(),
                "{refused:?} must not yield a broker endpoint"
            );
        }
    }

    /// The upstream CONNECT proxy is loopback-only, `http://`-only and must name a
    /// port — with the positive control that a conforming one IS accepted, without
    /// which every refusal is consistent with a setter that refuses everything.
    #[test]
    fn t_the_upstream_proxy_is_loopback_http_with_a_port() {
        let mut upstream = BrokerUpstreamConfig::default();
        upstream
            .proxy_loopback_only("http://127.0.0.1:8080")
            .expect("a loopback http proxy with a port is permitted");
        assert_eq!(upstream.proxy(), Some("http://127.0.0.1:8080"));
        // IPv6 loopback too, so the check is about the property and not a literal.
        let mut v6 = BrokerUpstreamConfig::default();
        v6.proxy_loopback_only("http://[::1]:8080").expect("::1 is loopback");

        for (url, expected_id) in [
            // A routable proxy: the credential's reachability must stay host-local.
            (
                "http://203.0.113.7:8080",
                "broker_upstream_proxy_not_loopback",
            ),
            ("http://10.0.0.5:8080", "broker_upstream_proxy_not_loopback"),
            // A NAME is refused rather than resolved: resolving at config time asks
            // DNS a question it can answer differently at connect time.
            (
                "http://localhost:8080",
                "broker_upstream_proxy_not_loopback",
            ),
            // `https://` adds a certificate decision with no security content.
            (
                "https://127.0.0.1:8080",
                "broker_upstream_proxy_scheme_not_http",
            ),
            (
                "socks5://127.0.0.1:1080",
                "broker_upstream_proxy_scheme_not_http",
            ),
            // No port is not an endpoint.
            ("http://127.0.0.1", "broker_upstream_proxy_port_unset"),
        ] {
            let mut fresh = BrokerUpstreamConfig::default();
            let error = fresh.proxy_loopback_only(url).expect_err("must refuse").to_string();
            assert!(error.contains(expected_id), "{url}: {error}");
            assert_eq!(fresh.proxy(), None, "a refused proxy must not be recorded");
        }
        // And a value that is not a URL at all.
        assert!(BrokerUpstreamConfig::default().proxy_loopback_only("not a url").is_err());
    }

    /// Hardening happens before the credential exists, and an empty credential file
    /// is a refusal rather than an empty header.
    ///
    /// The hardening half cannot be observed in-process without changing every
    /// later test's environment (`PR_SET_DUMPABLE` cannot be undone), which is why
    /// the post-condition is measured by the isolation probe in a separate process.
    /// What is asserted here is the part that is in-process: the credential file is
    /// consumed and unlinked, and an empty one refuses.
    #[test]
    fn t_an_empty_credential_file_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let empty = dir.path().join("empty.secret");
        std::fs::write(&empty, b"   \n").expect("write");
        // Note this is the ONLY in-process call: a successful one would harden the
        // test binary. The refusal is reached before `harden_current_process`
        // succeeds only on a platform that cannot harden, so the assertion is on the
        // message rather than on reaching a particular line.
        let error = harden_then_load_credential(&empty)
            .expect_err("an empty credential file must refuse")
            .to_string();
        assert!(
            error.contains("broker_credential_empty")
                || error.contains("broker refusing to hold a credential"),
            "{error}"
        );
    }

    /// The pid/uid reader reads the uid from `/proc`, agreeing with `getuid` for
    /// this process — the premise the launcher's isolation profile rests on,
    /// asserted rather than assumed.
    ///
    /// Linux only: the reader IS `/proc`, and so is the profile it is a premise
    /// for (see the module's note on the gate's platform scope).
    #[cfg(target_os = "linux")]
    #[test]
    fn t_the_pid_and_uid_reader_reads_the_kernel() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join(BROKER_PID_FILE),
            std::process::id().to_string(),
        )
        .expect("write pid");
        let (pid, uid) = broker_pid_and_real_uid(dir.path()).expect("read pid and uid");
        assert_eq!(pid.0, std::process::id());
        assert_eq!(uid, ah_credential_broker::isolation::current_uid());

        // A directory with no pid file is an error, not a default. A launcher that
        // read a missing pid as 0 would build an isolation profile against uid 0.
        let empty = tempfile::tempdir().expect("tempdir");
        assert!(broker_pid_and_real_uid(empty.path()).is_err());
        // And a pid file that holds something other than a pid.
        std::fs::write(dir.path().join(BROKER_PID_FILE), b"not-a-pid").expect("write");
        assert!(broker_pid_and_real_uid(dir.path()).is_err());
    }

    /// Set in the child of [`t_the_handshake_is_readable_by_another_uid_under_umask_077`].
    const HANDSHAKE_UMASK_CHILD: &str = "LLM_API_PROXY_TEST_HANDSHAKE_UMASK_CHILD";

    /// The handshake files get [`HANDSHAKE_FILE_MODE`] whatever the broker's umask
    /// is, so a launcher at another uid can read them.
    ///
    /// The umask belongs to the whole process, so the test re-runs itself as a child
    /// of this test binary and sets umask `077` only there. A control file written
    /// with `std::fs::write` in the same child must come out `0600`: that shows the
    /// umask really was `077` where the handshake was written. Before the fix, both
    /// handshake files came out `0600` too.
    #[test]
    fn t_the_handshake_is_readable_by_another_uid_under_umask_077() {
        use ah_process_output::ReliableOutput as _;
        use std::os::unix::fs::PermissionsExt as _;

        fn mode_of(path: &Path) -> u32 {
            std::fs::metadata(path).expect("stat").permissions().mode() & 0o777
        }

        if std::env::var_os(HANDSHAKE_UMASK_CHILD).is_some() {
            // SAFETY: `umask` only replaces this process's file-mode creation mask.
            // This process is the child below, which runs this one test and nothing
            // else.
            unsafe { libc::umask(0o077) };
            let dir = tempfile::tempdir().expect("tempdir");
            let endpoint = BrokerEndpoint::parse("127.0.0.1:41999").expect("loopback endpoint");
            write_handshake(dir.path(), 4242, &endpoint).expect("write the handshake");

            for name in [BROKER_PID_FILE, BROKER_ENDPOINT_FILE] {
                let mode = mode_of(&dir.path().join(name));
                assert_eq!(
                    mode, HANDSHAKE_FILE_MODE,
                    "{name} is {mode:o} under umask 077: another uid cannot read it"
                );
            }
            assert_eq!(
                std::fs::read_to_string(dir.path().join(BROKER_PID_FILE)).expect("pid"),
                "4242"
            );
            assert_eq!(
                BrokerEndpoint::from_handshake_dir(dir.path()).expect("endpoint").addr(),
                endpoint.addr()
            );
            let mut names: Vec<String> = std::fs::read_dir(dir.path())
                .expect("read_dir")
                .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            assert_eq!(
                names,
                [BROKER_ENDPOINT_FILE, BROKER_PID_FILE],
                "no staging file is left behind"
            );

            let control = tempfile::tempdir().expect("tempdir");
            let control_file = control.path().join("control");
            std::fs::write(&control_file, b"control").expect("write control");
            assert_eq!(
                mode_of(&control_file),
                0o600,
                "the umask in this child is not 077, so the rows above prove nothing"
            );
            return;
        }

        // The test's name as the test binary knows it: the module path without the
        // crate's own name.
        let test = format!(
            "{}::t_the_handshake_is_readable_by_another_uid_under_umask_077",
            module_path!().split_once("::").expect("module path").1
        );
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", test.as_str(), "--test-threads=1", "--nocapture"])
            .env(HANDSHAKE_UMASK_CHILD, "1")
            .reliable_output()
            .expect("the child runs");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "the umask-077 child failed:\nstdout:\n{stdout}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            stdout.contains("1 passed"),
            "the child ran no test (filter {test:?}), so it proves nothing:\n{stdout}"
        );
    }

    /// The header filters drop every hop-by-hop name and keep the ones that carry
    /// the exchange. Both directions, because a filter that dropped everything
    /// would satisfy every negative assertion.
    #[test]
    fn t_the_header_filters_drop_hop_by_hop_and_keep_the_rest() {
        for dropped in [
            "connection",
            "Connection",
            "content-length",
            "transfer-encoding",
            "keep-alive",
            "upgrade",
            "trailer",
        ] {
            assert!(
                !forward_to_proxy(dropped),
                "{dropped} must not be forwarded"
            );
            assert!(
                !forward_to_provider(dropped),
                "{dropped} must not be forwarded"
            );
        }
        for kept in ["content-type", "accept", "anthropic-version", "user-agent"] {
            assert!(forward_to_proxy(kept), "{kept} must be forwarded");
            assert!(forward_to_provider(kept), "{kept} must be forwarded");
        }
        // The provider direction additionally drops `host` (the broker's own
        // loopback Host must not reach the provider); the proxy direction keeps it,
        // because a response has no `host`.
        assert!(!forward_to_provider("host"));
    }

    // Only the `cfg(target_os = "linux")` sweeps below call these, so on every
    // other target they are dead code and the workspace's `-D warnings` clippy
    // hook refuses the build. The gate matches their callers'.
    #[cfg(target_os = "linux")]
    fn trusted() -> ah_config_types::session_trust::SessionTrustClass {
        ah_config_types::session_trust::SessionTrustClass::for_session(
            ah_config_types::session_trust::ThirdPartyGrantPresence::Absent,
        )
    }
    #[cfg(target_os = "linux")]
    fn third_party() -> ah_config_types::session_trust::SessionTrustClass {
        ah_config_types::session_trust::SessionTrustClass::for_session(
            ah_config_types::session_trust::ThirdPartyGrantPresence::Present,
        )
    }

    /// **The gate's whole decision table, swept**, over the part of its domain that
    /// does not need two real uids.
    ///
    /// The two-uid rows (`third-party-no-store` + a handshake directory, which must
    /// ESTABLISH) need a user namespace and live in
    /// `t_a_granted_session_runs_the_broker_under_its_own_account`. Everything else
    /// is decidable in one process, and the row that matters most here is the
    /// **same-uid handshake directory under a grant**: a broker at this process's
    /// own uid must be refused, which is what makes the positive row in the
    /// namespace test about the uid rather than about the directory existing.
    ///
    /// Linux only: the table's expected *reasons* are the kernel-level ones, and
    /// off Linux every row that needs a broker uid refuses earlier with
    /// `broker_gate_handshake_unreadable` instead — the gate still refuses, it
    /// just cannot say why in the kernel's terms (see the module's note on the
    /// gate's platform scope).
    #[cfg(target_os = "linux")]
    #[test]
    fn t_the_broker_gate_decision_table_is_swept() {
        #[derive(Debug, Eq, PartialEq)]
        enum Expect {
            NoBrokerOk,
            Brokered,
            Refused(&'static str),
        }
        use Expect::*;

        let scratch = tempfile::tempdir().expect("tempdir");
        let admin = scratch.path().join("out");

        // A handshake directory describing a broker at THIS process's own uid: the
        // pid is our own, so `/proc/<pid>/status` reports our uid.
        let same_uid_dir = scratch.path().join("same-uid-broker");
        std::fs::create_dir_all(&same_uid_dir).expect("mkdir");
        std::fs::write(
            same_uid_dir.join(BROKER_PID_FILE),
            std::process::id().to_string(),
        )
        .expect("write pid");
        std::fs::write(same_uid_dir.join(BROKER_ENDPOINT_FILE), "127.0.0.1:41999")
            .expect("write endpoint");

        let missing_dir = scratch.path().join("no-such-broker");

        type Row<'a> = (&'a str, Option<&'a str>, Option<&'a Path>, Expect);
        let rows: Vec<Row<'_>> = vec![
            // No broker, no grant: the pre-M18 path, untouched.
            ("trusted-local", None, None, NoBrokerOk),
            // No broker, under a grant: M18's refusal, unchanged. The id is the
            // KERNEL-level one, not a wrapper's.
            (
                "third-party-no-store",
                None,
                None,
                Refused("broker_colocated_with_agent"),
            ),
            // An endpoint, no grant: permitted. THE POSITIVE CONTROL that keeps
            // every refusal below from being "refuses everything".
            ("trusted-local", Some("127.0.0.1:41999"), None, Brokered),
            // An endpoint, under a grant: refused, because no pid means no uid.
            (
                "third-party-no-store",
                Some("127.0.0.1:41999"),
                None,
                Refused("broker_isolation_unverifiable"),
            ),
            // A non-loopback endpoint is a configuration error in both classes, so
            // a grant cannot be the thing that makes it invalid.
            (
                "trusted-local",
                Some("10.0.0.5:41999"),
                None,
                Refused("broker_gate_endpoint_invalid"),
            ),
            (
                "third-party-no-store",
                Some("10.0.0.5:41999"),
                None,
                Refused("broker_gate_endpoint_invalid"),
            ),
            // A handshake directory at a DIFFERENT... no: at the SAME uid, under a
            // grant. This is the one-variable sibling of the namespace test's
            // passing row, and the id is the co-location one.
            (
                "third-party-no-store",
                None,
                Some(same_uid_dir.as_path()),
                Refused("broker_colocated_with_agent"),
            ),
            // The same directory with NO grant is brokered: the directory is
            // readable and the endpoint valid, so the refusal above is about the
            // uid and not about the directory.
            (
                "trusted-local",
                None,
                Some(same_uid_dir.as_path()),
                Brokered,
            ),
            // An unreadable handshake directory is a configuration error in both
            // classes.
            (
                "trusted-local",
                None,
                Some(missing_dir.as_path()),
                Refused("broker_gate_handshake_unreadable"),
            ),
            (
                "third-party-no-store",
                None,
                Some(missing_dir.as_path()),
                Refused("broker_gate_handshake_unreadable"),
            ),
            // Both forms: refused first, in both classes, so neither branch below
            // can silently prefer one.
            (
                "trusted-local",
                Some("127.0.0.1:41999"),
                Some(same_uid_dir.as_path()),
                Refused("broker_gate_both_forms_given"),
            ),
            (
                "third-party-no-store",
                Some("127.0.0.1:41999"),
                Some(same_uid_dir.as_path()),
                Refused("broker_gate_both_forms_given"),
            ),
        ];

        for (class_id, endpoint, dir, expect) in &rows {
            let trust = ah_config_types::session_trust::SessionTrustClass::from_id(class_id)
                .expect("canonical class id");
            let got = resolve_credential_broker(&trust, *endpoint, *dir, &admin);
            let actual = match &got {
                Ok(None) => NoBrokerOk,
                Ok(Some(_)) => Brokered,
                Err(refusal) => Refused(refusal.id()),
            };
            assert_eq!(
                &actual, expect,
                "class={class_id} endpoint={endpoint:?} dir={dir:?}"
            );
        }
        // Asserted so a dropped row is visible.
        assert_eq!(rows.len(), 12);

        // The gate creates nothing. A refusal is worth nothing if the artefact it
        // exists to prevent has already been made, so the check counts the artefact
        // rather than reading the verdict.
        assert!(
            !admin.exists(),
            "the gate must not create {}",
            admin.display()
        );
        assert!(!missing_dir.exists());
    }

    /// Every gate refusal arm is reachable, and each one's `Display` names its own
    /// id — a refusal whose rendering is wrong is as much a defect as one that never
    /// fires.
    ///
    /// Linux only, for the same reason as the decision-table sweep: the arms that
    /// delegate their id to an `IsolationRefusal` are unreachable where the uid
    /// behind that refusal cannot be read.
    #[cfg(target_os = "linux")]
    #[test]
    fn t_every_gate_refusal_renders_its_own_id() {
        let scratch = tempfile::tempdir().expect("tempdir");
        let same_uid_dir = scratch.path().join("b");
        std::fs::create_dir_all(&same_uid_dir).expect("mkdir");
        std::fs::write(
            same_uid_dir.join(BROKER_PID_FILE),
            std::process::id().to_string(),
        )
        .expect("pid");
        std::fs::write(same_uid_dir.join(BROKER_ENDPOINT_FILE), "127.0.0.1:41999").expect("ep");

        let cases: Vec<(&str, BrokerGateRefusal)> = vec![
            (
                "broker_gate_both_forms_given",
                resolve_credential_broker(
                    &trusted(),
                    Some("127.0.0.1:1"),
                    Some(&same_uid_dir),
                    Path::new("/tmp"),
                )
                .expect_err("both forms"),
            ),
            (
                "broker_gate_handshake_unreadable",
                resolve_credential_broker(
                    &trusted(),
                    None,
                    Some(Path::new("/nonexistent-broker-dir")),
                    Path::new("/tmp"),
                )
                .expect_err("unreadable"),
            ),
            (
                "broker_gate_endpoint_invalid",
                resolve_credential_broker(&trusted(), Some("nonsense"), None, Path::new("/tmp"))
                    .expect_err("invalid endpoint"),
            ),
            (
                "broker_isolation_unverifiable",
                resolve_credential_broker(
                    &third_party(),
                    Some("127.0.0.1:41999"),
                    None,
                    Path::new("/tmp"),
                )
                .expect_err("endpoint only under a grant"),
            ),
            (
                "broker_colocated_with_agent",
                resolve_credential_broker(
                    &third_party(),
                    None,
                    Some(&same_uid_dir),
                    Path::new("/tmp"),
                )
                .expect_err("same uid under a grant"),
            ),
            (
                "broker_colocated_with_agent",
                resolve_credential_broker(&third_party(), None, None, Path::new("/tmp"))
                    .expect_err("no broker under a grant"),
            ),
        ];
        for (expected_id, refusal) in &cases {
            assert_eq!(&refusal.id(), expected_id, "{refusal}");
            let rendered = refusal.to_string();
            assert!(
                rendered.contains(expected_id),
                "{expected_id} must appear in its own rendering: {rendered}"
            );
        }
        // The two `PermissionDenied` kinds and the three `InvalidInput` kinds are
        // distinguishable from the outside, so a caller can tell "you wrote the
        // flags wrong" from "the kernel says no".
        assert_eq!(cases[0].1.io_error_kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(cases[1].1.io_error_kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(cases[2].1.io_error_kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(
            cases[3].1.io_error_kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            cases[4].1.io_error_kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            cases[5].1.io_error_kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }

    /// `broker_proc_is_dumpable` answers about the **named pid**, not about this
    /// process, and its fail-safe direction is `true`.
    ///
    /// The one-variable pair available in-process: this process's own pid with its
    /// own uid (dumpable — a test binary has not hardened itself, which
    /// `an_unhardened_process_starts_dumpable` asserts in the broker crate) against
    /// the same pid with a **different** uid claimed, which must read as
    /// not-dumpable because the `/proc` entry is not owned by that uid.
    ///
    /// Linux only: the one-variable pair is two readings of `/proc/<pid>/environ`,
    /// and where that path does not exist both readings take the fail-safe branch,
    /// so the pair carries no information about which pid was named. macOS has no
    /// equivalent at all — there is no API for another process's dumpable state.
    #[cfg(target_os = "linux")]
    #[test]
    fn t_the_broker_dumpable_reader_is_about_the_named_pid() {
        let me = ah_credential_broker::Pid(std::process::id());
        let my_uid = ah_credential_broker::isolation::current_uid();
        assert!(
            broker_proc_is_dumpable(me, my_uid),
            "an unhardened process's /proc entry is owned by its own uid"
        );
        // One variable changed: a uid that is not the owner. `PR_SET_DUMPABLE(0)`
        // is what re-owns the entry away from the process's own uid, so
        // "not owned by the broker's uid" is exactly the hardened reading.
        let other = ah_credential_broker::Uid(my_uid.0.wrapping_add(1));
        assert!(!broker_proc_is_dumpable(me, other));
        // A pid that does not exist reads as DUMPABLE — the fail-safe direction,
        // because the caller refuses the launch on `true`.
        assert!(broker_proc_is_dumpable(
            ah_credential_broker::Pid(u32::MAX),
            my_uid
        ));
    }

    /// The core-dump reader is about the **named pid**, agrees with the in-process
    /// reader for this process, and fails safe on an unreadable `limits`.
    ///
    /// This reader exists because the first run of
    /// `t_a_granted_session_runs_the_broker_under_its_own_account` refused a
    /// correctly-hardened broker with `broker_core_dumps_enabled`: the gate was
    /// reading `core_dumps_disabled()`, which answers for the **calling** process,
    /// and the launcher's own soft limit is whatever the invoking shell left it at.
    /// The assertion below is the one-variable pair that makes the fix checkable.
    ///
    /// Linux only: the reader is `/proc/<pid>/limits`, and no other platform has a
    /// way to read another process's `RLIMIT_CORE` — which is why the fail-safe
    /// direction, not a second implementation, is what answers off Linux.
    #[cfg(target_os = "linux")]
    #[test]
    fn t_the_broker_core_dump_reader_is_about_the_named_pid() {
        let me = ah_credential_broker::Pid(std::process::id());
        // The two readers must agree about THIS process, which is the premise that
        // makes `/proc/<pid>/limits` a valid substitute for `getrlimit`.
        assert_eq!(
            broker_proc_core_dumps_disabled(me),
            ah_credential_broker::isolation::core_dumps_disabled(),
            "the /proc reader and the getrlimit reader must agree about this process"
        );
        // A pid that does not exist reads as dumps ENABLED — the fail-safe
        // direction, because the caller refuses the launch on `false`.
        assert!(!broker_proc_core_dumps_disabled(ah_credential_broker::Pid(
            u32::MAX
        )));
    }

    /// The body cap is a real number with the shape a cap needs: a fixture exactly
    /// at it and exactly one past it, assembled from the constant so no comment can
    /// go stale about its size.
    #[test]
    fn t_the_body_cap_is_exact() {
        assert_eq!(MAX_BROKERED_BODY_BYTES, 16 * 1024 * 1024);
        let at_cap = vec![0u8; MAX_BROKERED_BODY_BYTES];
        let over_cap = vec![0u8; MAX_BROKERED_BODY_BYTES + 1];
        assert_eq!(at_cap.len(), MAX_BROKERED_BODY_BYTES);
        assert_eq!(over_cap.len(), MAX_BROKERED_BODY_BYTES + 1);
        // The cap is enforced by `axum::body::to_bytes`, whose behaviour at exactly
        // the bound is what matters: `to_bytes(body, N)` accepts N and refuses
        // N + 1. Asserted through the real function rather than described.
        let runtime = tokio::runtime::Builder::new_current_thread().build().expect("runtime");
        runtime.block_on(async {
            let accepted =
                axum::body::to_bytes(Body::from(at_cap.clone()), MAX_BROKERED_BODY_BYTES).await;
            assert!(accepted.is_ok(), "a body exactly at the cap must be read");
            let refused =
                axum::body::to_bytes(Body::from(over_cap.clone()), MAX_BROKERED_BODY_BYTES).await;
            assert!(
                refused.is_err(),
                "a body one byte past the cap must be refused"
            );
        });
    }

    /// RAR5 verification, end to end through the managed proxy: a Claude
    /// session bound to `company-a-primary` whose governed repositories permit
    /// `company-a-primary` and `company-a-backup` but not the healthy
    /// `personal-unrestricted`. Against a loopback upstream scripted with
    /// Anthropic 5h/7d rate-limit headers:
    ///
    /// 1. a 429 whose reset fits Claude Code's measured client timeout is held
    ///    in flight and replayed on `company-a-primary`
    ///    (`SessionWaitingForRateLimitReset` + `SessionRateLimitWaitCompleted`);
    /// 2. a 429 whose reset is within `wait-out-session-limit-up-to` but past
    ///    that timeout parks the session `Dormant` with its wake-up scheduled
    ///    at the reset, and the wake-up resumes it on `company-a-primary`;
    /// 3. a 429 whose reset is beyond the threshold switches — skipping
    ///    `personal-unrestricted` — to `company-a-backup`, re-binding the
    ///    session's `associated_account` (`SessionAccountSwitched`).
    ///
    /// The negative control removes `company-a-backup`: the same far-off limit
    /// then parks on `company-a-primary` and still never reaches
    /// `personal-unrestricted`, the only other account left. It runs twice:
    /// once with the policy carried only by the session's
    /// `DynamicCredentialSource` (the reload filter), once only by its session
    /// binding (the `switch_to_next_credential` filter), so each layer is
    /// proven to hold on its own.
    #[tokio::test]
    async fn test_proxy_runtime_switcher_enforces_governed_repo_policy_and_dormant_timeout_resume()
    {
        use crate::rate_limit_wait::unix_now_ms;
        use ah_domain_types::{AccountLineageReason, RateLimitWaitMode, RateLimitWaitOutcome};
        use ah_local_db::{SessionEventStore, SessionStore, TenantContext};
        use ah_rest_api_contract::DURABLE_ACCOUNT_EVENT_CODEC as CODEC;
        use rar5::*;

        let fixture = Fixture::new().await;
        let log = &fixture.log;
        let tenant = TenantContext::default();
        let store = SessionStore::for_database(&fixture.database, &tenant);
        let events = SessionEventStore::for_database(&fixture.database, tenant.org_id().as_str());

        // ---- The main session, launched as `ah agent start` launches it: the
        // policy in both the dynamic source and the session binding. ----
        fixture.create_session(MAIN_SESSION, &[PRIMARY, BACKUP]).await;
        let permitted = || Some(vec![PRIMARY.to_string(), BACKUP.to_string()]);
        let main_key = fixture.prepare(MAIN_SESSION, permitted(), permitted()).await;

        // (1) 5h limit rejected, reset in 2 s: within N and within Claude
        // Code's hold limit — held in flight, replayed on the same account.
        let now_s = unix_now_ms() / 1000;
        fixture.upstream.script(
            PRIMARY,
            limit_429(&[
                ("5h", "rejected", now_s + 2),
                ("7d", "allowed", now_s + 3 * 86_400),
            ]),
        );
        let started = std::time::Instant::now();
        let response = fixture.turn(&main_key).await;
        log.line(format!(
            "turn 1: status {} after {:?}",
            response.status,
            started.elapsed()
        ));
        assert_eq!(
            response.status, 200,
            "turn 1 is served after the hold ({})",
            log.path
        );
        assert!(
            started.elapsed() >= std::time::Duration::from_millis(900),
            "the request was held until the reset ({})",
            log.path
        );
        assert_eq!(
            fixture.upstream.take_seen(),
            vec![PRIMARY, PRIMARY],
            "{}",
            log.path
        );
        let record = store.get(MAIN_SESSION).await.unwrap().unwrap();
        assert_eq!(record.associated_account.as_deref(), Some(PRIMARY));
        assert_eq!(record.status, "running");
        let kinds = account_event_kinds(&events, MAIN_SESSION).await;
        assert_eq!(
            kinds,
            vec![
                "session_waiting_for_rate_limit_reset:hold_in_flight".to_string(),
                "session_rate_limit_wait_completed:resumed_same_account".to_string(),
            ],
            "{}",
            log.path
        );

        // (2) 5h limit rejected, reset in 10 min: within N = 15 min but past
        // Claude Code's client timeout — parked Dormant until the reset.
        let now_s = unix_now_ms() / 1000;
        let reset_s = now_s + 600;
        fixture.upstream.script(
            PRIMARY,
            limit_429(&[
                ("5h", "rejected", reset_s),
                ("7d", "allowed", now_s + 3 * 86_400),
            ]),
        );
        let response = fixture.turn(&main_key).await;
        log.line(format!(
            "turn 2: status {} headers {:?}",
            response.status, response.headers
        ));
        assert_eq!(
            response.status, 429,
            "the parked turn ends on a 429 ({})",
            log.path
        );
        let retry_after: u64 = response.headers["retry-after"].parse().unwrap();
        assert!(
            (590..=601).contains(&retry_after),
            "Retry-After {retry_after}"
        );
        assert_eq!(fixture.upstream.take_seen(), vec![PRIMARY], "{}", log.path);
        let record = store.get(MAIN_SESSION).await.unwrap().unwrap();
        assert_eq!(
            record.status, "paused",
            "the session is Dormant ({})",
            log.path
        );
        assert_eq!(record.associated_account.as_deref(), Some(PRIMARY));
        let wait = ah_local_db::active_rate_limit_wait(&events, CODEC, MAIN_SESSION)
            .await
            .unwrap()
            .expect("an active park");
        assert_eq!(wait.account, PRIMARY);
        assert_eq!(wait.mode, RateLimitWaitMode::ParkDormant);
        assert_eq!(
            wait.reset_at_ms,
            reset_s * 1000,
            "the wake-up is scheduled at t_reset"
        );
        let before_reset =
            ah_local_db::due_rate_limit_wakeups(&fixture.database, CODEC, reset_s * 1000 - 1)
                .await
                .unwrap();
        assert!(before_reset.iter().all(|due| due.session_id != MAIN_SESSION));
        let at_reset =
            ah_local_db::due_rate_limit_wakeups(&fixture.database, CODEC, reset_s * 1000)
                .await
                .unwrap();
        let due = at_reset
            .iter()
            .find(|due| due.session_id == MAIN_SESSION)
            .expect("the parked session is due at t_reset");
        assert_eq!(due.wait.account, PRIMARY);

        // The wake-up at t_reset resumes the session through the continuation
        // path (`ah agent start` re-binding the persisted account): Dormant ->
        // Resuming -> Live on company-a-primary, although company-a-backup is
        // healthy and permitted.
        let resumed = ah_local_db::resume_session_account_affinity(
            &store,
            &events,
            CODEC,
            MAIN_SESSION,
            &fixture.resume_candidates(),
            |candidates| candidates.first().map(|candidate| candidate.account.clone()),
            reset_s * 1000,
        )
        .await
        .expect("the parked session resumes");
        assert_eq!(resumed.account, PRIMARY);
        assert!(resumed.transitioned_from_dormant);
        // The resumption ends the park: SessionRateLimitWaitCompleted.
        assert_eq!(
            resumed.completed_rate_limit_wait,
            Some(RateLimitWaitOutcome::ResumedSameAccount)
        );
        assert!(ah_local_db::mark_resumed_session_live(&store, MAIN_SESSION).await.unwrap());
        assert_eq!(
            account_event_kinds(&events, MAIN_SESSION).await[2..],
            [
                "session_waiting_for_rate_limit_reset:park_dormant".to_string(),
                "session_rate_limit_wait_completed:resumed_same_account".to_string(),
            ],
            "{}",
            log.path
        );
        let record = store.get(MAIN_SESSION).await.unwrap().unwrap();
        assert_eq!(record.status, "running");
        assert_eq!(record.associated_account.as_deref(), Some(PRIMARY));
        assert!(
            ah_local_db::active_rate_limit_wait(&events, CODEC, MAIN_SESSION)
                .await
                .unwrap()
                .is_none()
        );

        // (3) 7d limit rejected, reset in 3 days (> N): switch within the
        // policy — personal-unrestricted is skipped, company-a-backup serves.
        let now_s = unix_now_ms() / 1000;
        fixture.upstream.script(
            PRIMARY,
            limit_429(&[
                ("5h", "allowed", now_s + 3600),
                ("7d", "rejected", now_s + 3 * 86_400),
            ]),
        );
        let response = fixture.turn(&main_key).await;
        log.line(format!("turn 3: status {}", response.status));
        assert_eq!(response.status, 200, "{}", log.path);
        assert_eq!(
            fixture.upstream.take_seen(),
            vec![PRIMARY, BACKUP],
            "{}",
            log.path
        );
        let record = store.get(MAIN_SESSION).await.unwrap().unwrap();
        assert_eq!(record.associated_account.as_deref(), Some(BACKUP));
        let last = record.account_affinity().account_lineage.last().cloned().unwrap();
        assert_eq!(
            (last.account.as_str(), last.reason),
            (BACKUP, AccountLineageReason::RateLimit)
        );
        let replay = events.replay_account_lineage(CODEC, MAIN_SESSION).await.unwrap();
        assert_eq!(replay.associated_account(), Some(BACKUP));
        assert_eq!(
            account_event_kinds(&events, MAIN_SESSION).await.last().map(String::as_str),
            Some("session_account_switched:company-a-primary->company-a-backup:rate_limit")
        );

        // ---- Negative control: company-a-backup removed, so the only other
        // account is the forbidden one. Once per policy layer. ----
        fixture.remove_account(BACKUP).await;
        let only_primary = || Some(vec![PRIMARY.to_string()]);
        for (session_id, source_permits, binding_permits) in [
            (NEGATIVE_SOURCE_SESSION, only_primary(), None),
            (NEGATIVE_BINDING_SESSION, None, only_primary()),
        ] {
            fixture.create_session(session_id, &[PRIMARY]).await;
            let key = fixture.prepare(session_id, source_permits, binding_permits).await;
            let now_s = unix_now_ms() / 1000;
            let far_reset_s = now_s + 3 * 86_400;
            fixture.upstream.script(
                PRIMARY,
                limit_429(&[
                    ("5h", "allowed", now_s + 3600),
                    ("7d", "rejected", far_reset_s),
                ]),
            );
            let response = fixture.turn(&key).await;
            log.line(format!(
                "negative control {session_id}: status {}",
                response.status
            ));
            assert_eq!(response.status, 429, "{session_id} ({})", log.path);
            assert_eq!(
                fixture.upstream.take_seen(),
                vec![PRIMARY],
                "{session_id} never leaves company-a-primary ({})",
                log.path
            );
            let record = store.get(session_id).await.unwrap().unwrap();
            assert_eq!(record.status, "paused", "{session_id}");
            assert_eq!(record.associated_account.as_deref(), Some(PRIMARY));
            let wait = ah_local_db::active_rate_limit_wait(&events, CODEC, session_id)
                .await
                .unwrap()
                .expect("an active park on company-a-primary");
            assert_eq!(
                (wait.account.as_str(), wait.mode, wait.reset_at_ms),
                (PRIMARY, RateLimitWaitMode::ParkDormant, far_reset_s * 1000),
                "{session_id} waits on company-a-primary until t_reset"
            );
        }

        // The main session's reload never even loaded the forbidden account.
        let loaded = fixture.loaded_alternates(&main_key).await;
        assert!(
            !loaded.iter().any(|account| account == PERSONAL),
            "the forbidden account is never loaded as an alternate: {loaded:?}"
        );

        // Across every turn of every session, personal-unrestricted's token
        // never reached the provider.
        assert!(
            !fixture.upstream.all_seen().iter().any(|account| account == PERSONAL),
            "personal-unrestricted's token was sent upstream ({})",
            log.path
        );
    }

    /// SDS7 (`specs/Sensitive-Data-Sources.md` § "Session availability",
    /// condition 3): once the session row records a data-source read whose
    /// source allows only `company-a-primary`, the runtime switcher never
    /// moves the session to `company-a-backup`, although its repository
    /// policy permits both and the backup is healthy. The proxy reads the
    /// governing set from the row before deciding, so a far-off limit parks
    /// the session on its own account and the backup's token never reaches
    /// the provider.
    ///
    /// The negative control is a second session with the same repository
    /// policy and the same limit but no data-source read: it switches to the
    /// backup. The session row itself refuses a switch outside the governing
    /// set whoever asks (`SessionAccountLedger::record_switch`), which is the
    /// backstop when a read lands between the proxy's refresh and its switch;
    /// [`crate::rate_limit_wait::is_data_source_policy_refusal`] tells that
    /// refusal apart from a write failure.
    ///
    /// The reader **parks** on its account (a `ParkDormant` wait-out), which
    /// only the refresh produces: without it the switcher would pick the
    /// backup, the row would refuse the switch, and the request would fail
    /// with no park. A third session whose governing set cannot be read (its
    /// column does not decode) is not switched either: an unread set cannot
    /// vouch for the backup, so the request fails closed. Nor is a fourth,
    /// whose set reads but whose row then rejects the switch's write (a
    /// SQLite trigger stands in for a failing database): the row never checked
    /// the backup.
    ///
    /// Mock justification: the upstream provider is a loopback server (the
    /// RAR5 fixture) because a real provider cannot be made to answer 429 on
    /// demand; the proxy, the session registry and the credential registry
    /// are the production ones.
    #[tokio::test]
    async fn test_a_data_source_read_confines_the_runtime_switcher() {
        use crate::rate_limit_wait::{
            SessionAccountLedger, is_data_source_policy_refusal, unix_now_ms,
        };
        use ah_domain_types::{AccountLineageReason, DataSourceGovernance, RateLimitWaitMode};
        use ah_local_db::{SessionEventStore, SessionStore, TenantContext};
        use ah_rest_api_contract::DURABLE_ACCOUNT_EVENT_CODEC as CODEC;
        use rar5::*;

        const READER: &str = "sds7-reader-session";
        const CONTROL: &str = "sds7-control-session";
        const UNREADABLE: &str = "sds7-unreadable-session";
        const UNWRITABLE: &str = "sds7-unwritable-session";
        let fixture = Fixture::new().await;
        let log = &fixture.log;
        let tenant = TenantContext::default();
        let store = SessionStore::for_database(&fixture.database, &tenant);
        let events = SessionEventStore::for_database(&fixture.database, tenant.org_id().as_str());
        let permitted = || Some(vec![PRIMARY.to_string(), BACKUP.to_string()]);
        for session in [READER, CONTROL, UNREADABLE, UNWRITABLE] {
            fixture.create_session(session, &[PRIMARY, BACKUP]).await;
        }
        let reader_key = fixture.prepare(READER, permitted(), permitted()).await;
        let control_key = fixture.prepare(CONTROL, permitted(), permitted()).await;
        let unreadable_key = fixture.prepare(UNREADABLE, permitted(), permitted()).await;
        let unwritable_key = fixture.prepare(UNWRITABLE, permitted(), permitted()).await;

        // The daemon records the read under the row lock
        // (`ah_rest_server::data_access`); the source allows only the primary.
        let governance = DataSourceGovernance {
            source: "llm-chat-history".to_string(),
            allowed_providers: None,
            allowed_accounts: Some(vec![format!("claude:{PRIMARY}")]),
        };
        assert!(store.record_data_source_read(READER, &governance).await.unwrap());

        let far_limit = |now_s: u64| {
            limit_429(&[
                ("5h", "allowed", now_s + 3600),
                ("7d", "rejected", now_s + 3 * 86_400),
            ])
        };
        fixture.upstream.script(PRIMARY, far_limit(unix_now_ms() / 1000));
        let response = fixture.turn(&reader_key).await;
        log.line(format!("reader: status {}", response.status));
        assert_ne!(response.status, 200, "{}", log.path);
        assert_eq!(fixture.upstream.take_seen(), vec![PRIMARY], "{}", log.path);
        let record = store.get(READER).await.unwrap().unwrap();
        assert_eq!(
            record.associated_account.as_deref(),
            Some(PRIMARY),
            "{}",
            log.path
        );
        assert_eq!(record.governing_data_sources, vec![governance.clone()]);
        // It parked: the refresh left the switcher no permitted alternate.
        assert_eq!(response.status, 429, "{}", log.path);
        assert_eq!(record.status, "paused", "{}", log.path);
        let wait = ah_local_db::active_rate_limit_wait(&events, CODEC, READER)
            .await
            .unwrap()
            .expect("the reader parks on its own account");
        assert_eq!(
            (wait.account.as_str(), wait.mode),
            (PRIMARY, RateLimitWaitMode::ParkDormant),
            "{}",
            log.path
        );

        // Negative control: the same limit without a read switches.
        fixture.upstream.script(PRIMARY, far_limit(unix_now_ms() / 1000));
        let response = fixture.turn(&control_key).await;
        log.line(format!("control: status {}", response.status));
        assert_eq!(response.status, 200, "{}", log.path);
        assert_eq!(
            fixture.upstream.take_seen(),
            vec![PRIMARY, BACKUP],
            "{}",
            log.path
        );
        assert_eq!(
            store.get(CONTROL).await.unwrap().unwrap().associated_account.as_deref(),
            Some(BACKUP)
        );

        // A governing set that cannot be read: the proxy cannot check the
        // backup against it, so it does not switch (before SDS7's fail-closed
        // rule it switched and served the turn from the backup).
        sqlx::query("UPDATE sessions SET governing_data_sources = ? WHERE id = ?")
            .bind("not a governing set")
            .bind(UNREADABLE)
            .execute(fixture.database.pool())
            .await
            .expect("corrupt the column");
        fixture.upstream.script(PRIMARY, far_limit(unix_now_ms() / 1000));
        let refused = fixture.try_turn(&unreadable_key).await;
        log.line(format!("unreadable: {refused:?}"));
        assert!(
            matches!(
                &refused,
                Err(crate::error::Error::CredentialsExhausted { message, .. })
                    if message.contains("governing set could not be read")
            ),
            "{refused:?} ({})",
            log.path
        );
        assert_eq!(
            fixture.upstream.take_seen(),
            vec![PRIMARY],
            "the backup's token never reaches the provider ({})",
            log.path
        );
        let bound: String =
            sqlx::query_scalar("SELECT associated_account FROM sessions WHERE id = ?")
                .bind(UNREADABLE)
                .fetch_one(fixture.database.pool())
                .await
                .expect("the row");
        assert_eq!(bound, PRIMARY, "{}", log.path);

        // A switch the row cannot record: the set reads, the write fails.
        sqlx::query(&format!(
            "CREATE TRIGGER sds7_unwritable BEFORE UPDATE OF associated_account ON sessions \
             WHEN OLD.id = '{UNWRITABLE}' BEGIN SELECT RAISE(ABORT, 'fixture write failure'); END"
        ))
        .execute(fixture.database.pool())
        .await
        .expect("install the failing-write trigger");
        fixture.upstream.script(PRIMARY, far_limit(unix_now_ms() / 1000));
        let refused = fixture.try_turn(&unwritable_key).await;
        log.line(format!("unwritable: {refused:?}"));
        assert!(
            matches!(
                &refused,
                Err(crate::error::Error::CredentialsExhausted { message, .. })
                    if message.contains("could not be recorded")
            ),
            "{refused:?} ({})",
            log.path
        );
        assert_eq!(
            fixture.upstream.take_seen(),
            vec![PRIMARY],
            "the backup's token never reaches the provider ({})",
            log.path
        );
        assert_eq!(
            store.get(UNWRITABLE).await.unwrap().unwrap().associated_account.as_deref(),
            Some(PRIMARY),
            "{}",
            log.path
        );

        // The row's own refusal, whoever asks, and how the proxy tells it apart.
        let ledger = SessionAccountLedger::with_database(
            fixture.database.clone(),
            tenant.clone(),
            READER.into(),
        );
        let refused = ledger
            .record_switch(
                BACKUP,
                Some("anthropic"),
                AccountLineageReason::RateLimit,
                unix_now_ms(),
            )
            .await
            .expect_err("the governing set refuses the backup");
        assert!(is_data_source_policy_refusal(&refused), "{refused:#}");
        let unknown = SessionAccountLedger::with_database(
            fixture.database.clone(),
            tenant,
            "no-such-session".into(),
        )
        .record_switch(BACKUP, None, AccountLineageReason::RateLimit, unix_now_ms())
        .await
        .expect_err("an unknown session");
        assert!(!is_data_source_policy_refusal(&unknown), "{unknown:#}");
        assert_eq!(
            store.get(READER).await.unwrap().unwrap().associated_account.as_deref(),
            Some(PRIMARY),
            "a refused switch changes nothing"
        );
    }

    /// Fixtures of the RAR5 runtime-switcher test: a real SQLite session
    /// registry, a real credential registry and a loopback upstream.
    mod rar5 {
        use std::collections::{HashMap, VecDeque};
        use std::path::PathBuf;
        use std::sync::{Arc, Mutex};

        use crate::config::{AuthMode, ProxyConfig};
        use crate::converters::ApiFormat;
        use crate::proxy::{
            DynamicCredentialSource, ExtendedProviderDefinition, LlmApiProxy, ModelMapping,
            ProviderDefinition, ProxyMode, ProxyRequest, ProxyResponse,
        };
        use crate::rate_limit_wait::{RateLimitWaitSettings, SessionAccountBinding};
        use ah_domain_types::{AccountLineageReason, AgentSoftware, SessionAccountAffinity};

        pub const PRIMARY: &str = "company-a-primary";
        pub const PERSONAL: &str = "personal-unrestricted";
        pub const BACKUP: &str = "company-a-backup";
        pub const MAIN_SESSION: &str = "rar5-main-session";
        pub const NEGATIVE_SOURCE_SESSION: &str = "rar5-negative-control-source-policy";
        pub const NEGATIVE_BINDING_SESSION: &str = "rar5-negative-control-binding-policy";

        fn token(account: &str) -> String {
            format!("sk-ant-oat01-{account}")
        }

        /// One scripted upstream answer: a status and its headers.
        pub type Scripted = (u16, Vec<(String, String)>);

        /// A 429 carrying Anthropic unified rate-limit headers, one
        /// `(window, status, reset Unix seconds)` per window.
        pub fn limit_429(windows: &[(&str, &str, u64)]) -> Scripted {
            let mut headers = Vec::new();
            for (window, status, reset) in windows {
                headers.push((
                    format!("anthropic-ratelimit-unified-{window}-status"),
                    status.to_string(),
                ));
                headers.push((
                    format!("anthropic-ratelimit-unified-{window}-reset"),
                    reset.to_string(),
                ));
            }
            (429, headers)
        }

        /// A per-test transcript file (the path is printed on failure).
        pub struct TestLog {
            pub path: String,
        }

        impl TestLog {
            pub fn line(&self, line: String) {
                use std::io::Write as _;
                if let Ok(mut file) =
                    std::fs::OpenOptions::new().create(true).append(true).open(&self.path)
                {
                    let _ = writeln!(file, "{line}");
                }
            }
        }

        /// The loopback provider: records the account of every request's
        /// `Authorization` bearer and answers from a per-account script
        /// (HTTP 200 once a script is drained).
        #[derive(Clone, Default)]
        pub struct Upstream {
            seen: Arc<Mutex<Vec<String>>>,
            all: Arc<Mutex<Vec<String>>>,
            scripts: Arc<Mutex<HashMap<String, VecDeque<Scripted>>>>,
        }

        impl Upstream {
            pub fn script(&self, account: &str, response: Scripted) {
                self.scripts
                    .lock()
                    .unwrap()
                    .entry(token(account))
                    .or_default()
                    .push_back(response);
            }

            pub fn take_seen(&self) -> Vec<&'static str> {
                std::mem::take(&mut *self.seen.lock().unwrap())
                    .into_iter()
                    .map(|account| match account.as_str() {
                        PRIMARY => PRIMARY,
                        PERSONAL => PERSONAL,
                        BACKUP => BACKUP,
                        _ => "unknown",
                    })
                    .collect()
            }

            pub fn all_seen(&self) -> Vec<String> {
                self.all.lock().unwrap().clone()
            }

            async fn serve(self) -> String {
                use axum::http::{HeaderMap, StatusCode};
                use axum::response::IntoResponse;
                let upstream = self.clone();
                let app = axum::Router::new().route(
                    "/v1/messages",
                    axum::routing::post(move |headers: HeaderMap| {
                        let upstream = upstream.clone();
                        async move {
                            let bearer = headers
                                .get("authorization")
                                .and_then(|value| value.to_str().ok())
                                .and_then(|value| value.strip_prefix("Bearer "))
                                .unwrap_or("")
                                .to_string();
                            let account =
                                bearer.strip_prefix("sk-ant-oat01-").unwrap_or("unknown").to_string();
                            upstream.seen.lock().unwrap().push(account.clone());
                            upstream.all.lock().unwrap().push(account);
                            let scripted = upstream
                                .scripts
                                .lock()
                                .unwrap()
                                .get_mut(&bearer)
                                .and_then(VecDeque::pop_front);
                            match scripted {
                                Some((status, headers)) => {
                                    let mut response = (
                                        StatusCode::from_u16(status).unwrap(),
                                        axum::Json(serde_json::json!({
                                            "type": "error",
                                            "error": {
                                                "type": "rate_limit_error",
                                                "message": "This request would exceed your account's rate limit."
                                            }
                                        })),
                                    )
                                        .into_response();
                                    for (name, value) in headers {
                                        response.headers_mut().insert(
                                            axum::http::HeaderName::from_bytes(name.as_bytes())
                                                .unwrap(),
                                            axum::http::HeaderValue::from_str(&value).unwrap(),
                                        );
                                    }
                                    response
                                }
                                None => (
                                    StatusCode::OK,
                                    axum::Json(serde_json::json!({
                                        "id": "msg_rar5",
                                        "type": "message",
                                        "role": "assistant",
                                        "model": "claude-sonnet-4-5",
                                        "content": [{ "type": "text", "text": "ok" }],
                                        "stop_reason": "end_turn",
                                        "stop_sequence": null,
                                        "usage": { "input_tokens": 1, "output_tokens": 1 }
                                    })),
                                )
                                    .into_response(),
                            }
                        }
                    }),
                );
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let address = listener.local_addr().unwrap();
                tokio::spawn(async move {
                    axum::serve(listener, app).await.unwrap();
                });
                format!("http://{address}")
            }
        }

        pub struct Fixture {
            _dir: tempfile::TempDir,
            pub database: ah_local_db::Database,
            database_path: PathBuf,
            credentials: ah_credentials::CredentialsConfig,
            storage_path: PathBuf,
            pub upstream: Upstream,
            base_url: String,
            pub proxy: LlmApiProxy,
            pub log: TestLog,
        }

        impl Fixture {
            pub async fn new() -> Self {
                let dir = tempfile::tempdir().unwrap();
                let database_path = dir.path().join("state.db");
                let database = ah_local_db::Database::open_sqlite_path(
                    &database_path,
                    &ah_local_db::PoolConfig::default(),
                )
                .await
                .unwrap();
                let storage_path = dir.path().join("credentials");
                let credentials = ah_credentials::CredentialsConfig {
                    storage_path: Some(storage_path.clone()),
                    ..Default::default()
                };
                ah_credentials::storage::ensure_credentials_dirs(&credentials).await.unwrap();
                // Registry order: the forbidden account sits between the two
                // permitted ones, so an unfiltered switch would reach it first.
                for account in [PRIMARY, PERSONAL, BACKUP] {
                    let registry = ah_credentials::AccountRegistry::new(credentials.clone());
                    registry.load().await.unwrap();
                    let stored =
                        ah_credentials::Account::new(account.to_string(), AgentSoftware::Claude);
                    registry.add_account(stored.clone()).await.unwrap();
                    registry.save().await.unwrap();
                    ah_credentials::storage::write_account_credentials(
                        &credentials,
                        &stored,
                        &serde_json::json!({
                            "claudeAiOauth": {
                                "accessToken": token(account),
                                "refreshToken": format!("refresh-{account}"),
                                "expiresAt": 4_102_444_800_000u64
                            }
                        }),
                        None,
                        None,
                    )
                    .await
                    .unwrap();
                }
                let upstream = Upstream::default();
                let base_url = upstream.clone().serve().await;
                let proxy = LlmApiProxy::new(ProxyConfig::default()).await.unwrap();
                let log = TestLog {
                    path: std::env::temp_dir()
                        .join(format!(
                            "rar5-runtime-switcher-{}.log",
                            uuid::Uuid::new_v4()
                        ))
                        .display()
                        .to_string(),
                };
                Self {
                    _dir: dir,
                    database,
                    database_path,
                    credentials,
                    storage_path,
                    upstream,
                    base_url,
                    proxy,
                    log,
                }
            }

            /// A Live session row bound to company-a-primary under a policy
            /// permitting `permitted`.
            pub async fn create_session(&self, session_id: &str, permitted: &[&str]) {
                let store = ah_local_db::SessionStore::for_database(
                    &self.database,
                    &ah_local_db::TenantContext::default(),
                );
                let mut record =
                    ah_local_db::SessionRecord::new(session_id, "running", "2026-10-16T08:00:00Z");
                let mut affinity = SessionAccountAffinity {
                    effective_allowed_providers: Some(vec!["anthropic".to_string()]),
                    effective_allowed_accounts: Some(
                        permitted.iter().map(|account| format!("claude:{account}")).collect(),
                    ),
                    history_exposed_repositories: vec!["repo-company-a".to_string()],
                    ..Default::default()
                };
                affinity.bind(
                    PRIMARY,
                    Some("anthropic".to_string()),
                    AccountLineageReason::Initial,
                    1_000,
                );
                record.set_account_affinity(affinity);
                store.insert(&record).await.unwrap();
            }

            /// Prepare a proxy session the way `ah agent start` does
            /// (`/prepare-session`): the primary credential, a dynamic
            /// credential source, and the RAR5 wait-out settings and session
            /// binding. `source_permits` / `binding_permits` are the two policy
            /// layers.
            pub async fn prepare(
                &self,
                session_id: &str,
                source_permits: Option<Vec<String>>,
                binding_permits: Option<Vec<String>>,
            ) -> String {
                let api_key = format!("sk-session-{}", uuid::Uuid::new_v4().simple());
                self.proxy
                    .prepare_session_extended(
                        api_key.clone(),
                        vec![ExtendedProviderDefinition {
                            provider: ProviderDefinition {
                                name: "anthropic".to_string(),
                                base_url: self.base_url.clone(),
                                headers: HashMap::from([(
                                    "authorization".to_string(),
                                    format!("Bearer {}", token(PRIMARY)),
                                )]),
                                auth_mode: AuthMode::OAuthSubscription,
                                // The subscription path is what this harness
                                // switches; it opts into cloaking (ACS-M2).
                                cloaking: true,
                                browser_backend: None,
                            },
                            alternate_credentials: Vec::new(),
                            dynamic_credential_source: Some(DynamicCredentialSource {
                                agent: AgentSoftware::Claude,
                                primary_account_name: PRIMARY.to_string(),
                                provider_name: "anthropic".to_string(),
                                auth_mode: AuthMode::OAuthSubscription,
                                credentials_storage_path: self.storage_path.clone(),
                                primary_credential_path: None,
                                permitted_accounts: source_permits,
                                preferred_accounts: Vec::new(),
                            }),
                        }],
                        vec![ModelMapping {
                            source_pattern: "claude".to_string(),
                            provider: "anthropic".to_string(),
                            model: String::new(),
                        }],
                        "anthropic".to_string(),
                        true,
                    )
                    .await
                    .unwrap();
                self.proxy
                    .configure_session_rate_limits(
                        &api_key,
                        &RateLimitWaitSettings {
                            wait_out_session_limit_up_to_secs: Some(15 * 60),
                            agent: Some(AgentSoftware::Claude),
                        },
                        Some(SessionAccountBinding {
                            session_id: Some(session_id.to_string()),
                            database: Some(self.database_path.clone()),
                            org_id: None,
                            associated_account: Some(PRIMARY.to_string()),
                            provider: Some("anthropic".to_string()),
                            permitted_accounts: binding_permits,
                            preferred_accounts: Vec::new(),
                            device_id: None,
                            governing_data_sources: Vec::new(),
                            breakage_outbox: None,
                        }),
                    )
                    .await
                    .unwrap();
                api_key
            }

            /// One agent turn through the proxy.
            pub async fn turn(&self, api_key: &str) -> ProxyResponse {
                self.try_turn(api_key).await.unwrap()
            }

            /// One agent turn through the proxy, for a turn that may fail.
            pub async fn try_turn(&self, api_key: &str) -> crate::error::Result<ProxyResponse> {
                self.proxy
                    .proxy_request(ProxyRequest {
                        client_format: ApiFormat::Anthropic,
                        mode: ProxyMode::Live,
                        payload: serde_json::json!({
                            "model": "claude-sonnet-4-5",
                            "max_tokens": 16,
                            "messages": [{ "role": "user", "content": "continue" }]
                        }),
                        headers: HashMap::from([(
                            "authorization".to_string(),
                            format!("Bearer {api_key}"),
                        )]),
                        request_id: format!("rar5-{}", uuid::Uuid::new_v4()),
                        streaming: false,
                    })
                    .await
            }

            /// The alternates the session currently has loaded.
            pub async fn loaded_alternates(&self, api_key: &str) -> Vec<String> {
                self.proxy
                    .get_session_config(api_key)
                    .await
                    .and_then(|config| config.alternate_credentials.get("anthropic").cloned())
                    .unwrap_or_default()
                    .into_iter()
                    .map(|credential| credential.account_name)
                    .collect()
            }

            /// The registry accounts as resume candidates (all usable).
            pub fn resume_candidates(&self) -> Vec<ah_local_db::ResumeAccountCandidate> {
                [PRIMARY, PERSONAL, BACKUP]
                    .into_iter()
                    .map(|account| ah_local_db::ResumeAccountCandidate {
                        account: account.to_string(),
                        provider: Some("anthropic".to_string()),
                        usable: true,
                    })
                    .collect()
            }

            pub async fn remove_account(&self, account: &str) {
                let registry = ah_credentials::AccountRegistry::new(self.credentials.clone());
                registry.load().await.unwrap();
                registry
                    .remove_account_by_name_and_agent(account, &AgentSoftware::Claude)
                    .await
                    .unwrap();
                registry.save().await.unwrap();
            }
        }

        /// The session's durable account events as `kind:detail` strings.
        pub async fn account_event_kinds(
            events: &ah_local_db::SessionEventStore<'_>,
            session_id: &str,
        ) -> Vec<String> {
            use ah_domain_types::SessionAccountEvent as E;
            let mut kinds = Vec::new();
            for row in events.read_after(session_id, 0).await.unwrap() {
                let Some(payload) = row.payload.as_deref() else {
                    continue;
                };
                let Some((event, _)) =
                    (ah_rest_api_contract::DURABLE_ACCOUNT_EVENT_CODEC.decode)(payload).unwrap()
                else {
                    continue;
                };
                kinds.push(match &event {
                    E::SessionWaitingForRateLimitReset { mode, .. } => {
                        format!("{}:{}", event.kind(), mode.as_str())
                    }
                    E::SessionRateLimitWaitCompleted { outcome, .. } => {
                        format!("{}:{}", event.kind(), outcome.as_str())
                    }
                    E::SessionAccountSwitched {
                        from_account,
                        to_account,
                        reason,
                        ..
                    } => format!(
                        "{}:{}->{}:{}",
                        event.kind(),
                        from_account.as_deref().unwrap_or("-"),
                        to_account,
                        reason
                    ),
                    other => other.kind().to_string(),
                });
            }
            kinds
        }
    }
}
