// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **The repository state fetcher** (`specs/Repository-State-Fetcher.md`;
//! milestone RSF-M1).
//!
//! One component of the daemon (and of a server) fetches the remotes of the
//! workspaces it knows into bare mirrors — never into the user's checkouts —
//! and publishes a **model** of each remote: its branches and their tips, its
//! default branch and that branch's tip, and when each was last confirmed.
//! Features that need repository state read the model and subscribe to its
//! change notifications instead of fetching on their own.
//!
//! * [`git`] runs Git: the URL policies ([`RepositoryUrlPolicy`]), the
//!   multi-tenant anonymous environment and the single-tenant no-prompt
//!   environment, with per-process time limits. Moved here from the
//!   workspace feed (`ah_rest_server::workspace_feed`), which uses it.
//! * [`egress`] vets and pins a multi-tenant fetch's network destination
//!   (also moved from the workspace feed).
//! * [`remote`] reads a checkout's remote read-only and identifies it, so one
//!   repository named by several checkouts, workspaces or URL forms has one
//!   mirror per organization.
//! * [`mirror`] is the pluggable mirror location ([`MirrorLocation`]) with the
//!   daemon-owned bare mirrors ([`DaemonMirrors`]); [`reprobuild`] is the
//!   other location, the user's existing Reprobuild clone caches
//!   ([`ReprobuildClones`]), used without ever maintaining them.
//! * [`round`] parses a probe and classifies failures; [`RepositoryFetcher`]
//!   runs rounds, commits each one's model change in one transaction
//!   (`ah_local_db::RepositoryFetcherStore`) and then notifies
//!   ([`RepositoryEvent`]).
//! * [`set`] computes the repository set: enrolled workspaces' closures,
//!   known checkouts and task workspaces expanded to member repositories, the
//!   remotes that matter of each checkout and consumers' interests, less
//!   `exclude`, each remote active or dormant.
//! * [`scheduler`] runs the rounds ([`FetcherService`]): per-remote due times
//!   with jitter, concurrency limits, backoff, offline detection and resume,
//!   coalesced nudges (session finalization nudges its repositories'
//!   remotes), at reduced priority.
//! * [`reader`] is the consumers' side: [`RepositoryState`] reads and
//!   subscriptions, and [`MirrorReader`] for read-only Git in a mirror, with a
//!   checkout as a transient alternate; [`keeps`] retains commits a consumer
//!   needs (copying one from a checkout) and records consumers' interest.
//! * [`credentials`] is how a multi-tenant fetcher fetches a tenant's
//!   private remote with that tenant's own credential reference
//!   ([`RemoteCredentials`], served by the server's credential store), and
//!   with no other.
//! * [`config`] is the typed `[repository-fetcher]` section
//!   ([`FetcherConfig`]) with the approved defaults, including which mirror
//!   location to use ([`MirrorLocationChoice`]).
//!
//! RSF-M1 built the fetcher and its daemon wiring; RSF-M2 adds the
//! multi-tenant mode's per-tenant credentials and the reader relations
//! ([`MirrorReader::ahead_behind`], [`MirrorReader::contains`]) and makes
//! every Git process of a multi-tenant fetcher anonymous, its local reads
//! and writes included.

#![deny(clippy::unwrap_used, clippy::expect_used)]

pub mod config;
pub mod credentials;
pub mod egress;
mod fetcher;
pub mod git;
pub mod keeps;
pub mod mirror;
pub mod reader;
pub mod remote;
pub mod reprobuild;
pub mod round;
pub mod scheduler;
pub mod set;

pub use config::{FetcherConfig, MirrorLocationChoice};
pub use credentials::{CredentialUnavailable, RemoteCredentials, ServedCredential};
pub use egress::{Egress, FETCH_ALLOW_KEY, MIN_PINNING_GIT, RemoteTarget};
pub use fetcher::{
    BranchChange, Change, FetcherSettings, RemoteChanged, RemoteSpec, RemoteStatusChanged,
    RepositoryEvent, RepositoryFetcher, RoundReport,
};
pub use git::{
    ANONYMOUS_GIT_PASSED_VARIABLES, ANONYMOUS_GIT_SSH_COMMAND, GitFailure, GitFailureKind,
    GitRunner, NETWORK_GIT_ALLOW_PROTOCOL, NETWORK_PROTOCOL_ALLOW_LIST, NETWORK_URL_SCHEMES,
    RepositoryUrlPolicy, check_network_url,
};
pub use keeps::KeepOutcome;
pub use mirror::{DaemonMirrors, LockOutcome, Mirror, MirrorFilter, MirrorLocation};
pub use reader::{HeadComparison, MirrorReader, RepositoryState};
pub use remote::RemoteKey;
pub use reprobuild::{ReprobuildClones, resolve_clones_root, url_slug};
pub use scheduler::{FetcherService, NudgeOutcome};
pub use set::{
    CheckoutCandidate, EnrolledRepository, Exclusions, RepositorySet, RepositorySetSource,
    SetInputs, SetMember,
};
