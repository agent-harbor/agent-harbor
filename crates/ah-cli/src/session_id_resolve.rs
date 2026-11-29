// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Git-style **session id prefixes** for every command that takes a session id
//! (`specs/CLI/session.md` § "Session id prefixes").
//!
//! The WebUI task feed prints the first eight characters of a session id, and
//! people type the short form the way they type a git sha. Every REST endpoint
//! and the report store, however, are keyed by the full id, so a short id used
//! to answer "not found" — which reads as "the session does not exist" rather
//! than "type more of it".
//!
//! The rule, implemented once in [`match_session_id`]:
//!
//! - An **exact** match always wins, whatever its length.
//! - Otherwise a **unique prefix** resolves to the one id it names.
//! - A prefix that names several ids is refused as **ambiguous**, listing a
//!   bounded number of them ([`MAX_LISTED_CANDIDATES`]).
//! - A prefix shorter than [`MIN_PREFIX_LEN`] is refused even when it is
//!   unique today: it would silently start naming a different session the
//!   moment another one is created.
//! - **No match** leaves the argument untouched, so the command's own
//!   not-found error — which names the store or endpoint it consulted — is
//!   what the user sees. When the candidate listing itself did not answer
//!   (it timed out or failed), a one-line warning on stderr says so first
//!   ([`unresolved_prefix_hint`]): a busy store must not read as an unknown id.
//!
//! A child session id is `<parent>.<suffix>` (an `ah review` reviewer is
//! `<uuid>.corner-cases`). An argument containing `.` is matched segment by
//! segment — its head as a prefix of the candidate's head and its suffix as a
//! prefix of the candidate's suffix — so both `a7342e21.corner-cases` and a
//! `a7342e21-62c3.corner` resolve. An argument *without* `.` prefers top-level
//! sessions: otherwise the parent's own short id, the very string the WebUI
//! shows, would be ambiguous with every one of its children. Only when it
//! prefixes no top-level id is it matched against child ids (the report store
//! can hold a child's report without its parent's).
//!
//! An argument that already is a full id — a canonical UUID, with or without a
//! `.<suffix>` — is used verbatim, so the suffix after a *full* parent UUID is
//! not abbreviated; abbreviate the parent too (`a7342e21.corner`).
//!
//! Resolution is skipped entirely — no candidate listing, no network round
//! trip — when the argument already has the shape of a full id
//! ([`is_full_session_id`]).
//!
//! **The server resolves a REST-backed argument** (`specs/Session-Handles.md`
//! SH-AREQ7). [`expand_through_server`] sends it to the target's resolver
//! (`GET /api/v1/sessions/resolve`, [`resolve_rest_target`]), which reads an
//! exact id, a full or short handle and an id prefix in its own store, and
//! uses the id it answers. That request is the command's own first request,
//! so it carries no timeout of its own: a busy server is waited for, never
//! mistaken for a missing session. Only a definitive "names nothing" goes on
//! to the client-side candidates below, and only where the server cannot see
//! them all (this machine's daemon: the report store and connected servers'
//! sessions).
//!
//! **An id that resolves as given is never rewritten.** Candidate lists are
//! incomplete — a server can `get` a session it does not list (an owner-chased
//! or share-visible one), and a listing can fail while the report store still
//! holds a longer id — so matching alone could turn `ses_1` into `ses_12`. The
//! resolver tries the exact id first, the report store is asked about the
//! argument itself first, and expansion runs only on a definitive not-found;
//! an unanswerable question keeps the argument. Every candidate *listing* is
//! bounded by [`CANDIDATE_LOOKUP_TIMEOUT`].
//!
//! A head spelled only in hex digits and `-` (an abbreviated UUID) is matched
//! ASCII-case-insensitively, as git matches an abbreviated sha. The suffix and
//! any other id are case-sensitive.

use std::collections::BTreeSet;
use std::path::Path;

use crate::rest_cli::RestTarget;

/// The shortest prefix that may resolve to a session other than by exact
/// match. Four hex characters is git's own floor for abbreviated object names.
pub const MIN_PREFIX_LEN: usize = 4;

/// How many candidates an ambiguity error names before summarising the rest.
pub const MAX_LISTED_CANDIDATES: usize = 10;

/// Why a session id argument could not be resolved to one session.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionIdMatchError {
    /// The prefix names more than one session.
    #[error(
        "session id prefix `{prefix}` is ambiguous: it matches {total} sessions:\n{}\n\
         Type more characters of the id to select one",
        render_candidates(.candidates, .total)
    )]
    Ambiguous {
        /// The argument as given.
        prefix: String,
        /// The first [`MAX_LISTED_CANDIDATES`] matches, sorted.
        candidates: Vec<String>,
        /// How many sessions matched in total.
        total: usize,
    },
    /// The server's resolver answered that the reference names several
    /// sessions (`409`, SH-AREQ7): each candidate's id and handle.
    #[error(
        "session reference `{reference}` is ambiguous: it names {} sessions:\n{}\n\
         Use a full handle <qualifier>:<name> or the session id",
        .candidates.len(),
        render_candidates(.candidates, &.candidates.len())
    )]
    AmbiguousReference {
        /// The argument as given.
        reference: String,
        /// Each candidate as `<id>  <handle>`, as the server listed them.
        candidates: Vec<String>,
    },
    /// The server refused a `responsibility:<label>` reference
    /// (`specs/Session-Handles.md` SH-AREQ9): its label is bound to nothing,
    /// found in several sources, bound to a handle no live session holds, or
    /// names only a person. The server's message says which, with the last
    /// holder or every candidate.
    #[error("{message}")]
    Responsibility {
        /// The argument as given.
        reference: String,
        /// The rendered refusal.
        message: String,
    },
    /// The prefix is too short to be accepted, by policy.
    #[error(
        "session id prefix `{prefix}` is too short: a session id prefix needs at least \
         {MIN_PREFIX_LEN} characters (it matches {total} session(s) now, and would silently \
         change meaning as sessions are created). Type more characters of the id"
    )]
    TooShort {
        /// The argument as given.
        prefix: String,
        /// How many sessions it currently matches.
        total: usize,
    },
}

fn render_candidates(candidates: &[String], total: &usize) -> String {
    let total = *total;
    let mut lines: Vec<String> = candidates.iter().map(|id| format!("  {id}")).collect();
    if total > candidates.len() {
        lines.push(format!("  … and {} more", total - candidates.len()));
    }
    lines.join("\n")
}

/// Whether `id` already has the shape of a full session id: a canonical
/// hyphenated UUID, optionally followed by a non-empty `.<suffix>`.
///
/// Such an argument is used verbatim, without listing candidates: a full UUID
/// cannot be a prefix of a different UUID, so a lookup could only confirm it.
#[must_use]
pub fn is_full_session_id(id: &str) -> bool {
    let (head, suffix) = split_child(id);
    if suffix.is_some_and(str::is_empty) {
        return false;
    }
    let bytes = head.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// Split `id` into its parent head and the optional child suffix after the
/// first `.`.
fn split_child(id: &str) -> (&str, Option<&str>) {
    match id.split_once('.') {
        Some((head, suffix)) => (head, Some(suffix)),
        None => (id, None),
    }
}

/// How a (non-exact) prefix `arg` names a candidate id.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PrefixMatch {
    /// Not named.
    No,
    /// Named at the level the argument addresses: a dot-less argument and a
    /// top-level id, or a dotted argument matched segment by segment.
    Direct,
    /// A dot-less argument that prefixes a child id's parent segment. Counted
    /// only when no id matches [`PrefixMatch::Direct`] — see the module docs.
    Child,
}

/// Whether `arg_head` prefixes `candidate_head`. A head spelled only in hex
/// digits and `-` — an abbreviated UUID — compares ASCII-case-insensitively, as
/// git compares an abbreviated sha; any other head (`ses_1`, a branch name) is
/// case-sensitive, because nothing says its case is insignificant.
fn head_prefixes(arg_head: &str, candidate_head: &str) -> bool {
    let is_hex = |c: char| c.is_ascii_hexdigit() || c == '-';
    if arg_head.chars().all(is_hex) {
        candidate_head
            .get(..arg_head.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(arg_head))
    } else {
        candidate_head.starts_with(arg_head)
    }
}

fn prefix_match(arg: &str, candidate: &str) -> PrefixMatch {
    let (arg_head, arg_suffix) = split_child(arg);
    let (candidate_head, candidate_suffix) = split_child(candidate);
    if !head_prefixes(arg_head, candidate_head) {
        return PrefixMatch::No;
    }
    match (arg_suffix, candidate_suffix) {
        (None, None) => PrefixMatch::Direct,
        (None, Some(_)) => PrefixMatch::Child,
        (Some(wanted), Some(present)) if present.starts_with(wanted) => PrefixMatch::Direct,
        _ => PrefixMatch::No,
    }
}

/// Resolve the session id argument `arg` against the known `candidates`.
///
/// Returns `Ok(Some(id))` for an exact or unique-prefix match, `Ok(None)` when
/// nothing matches (the caller keeps `arg` and its own not-found path), and an
/// error for an ambiguous or too-short prefix. Duplicate candidates (the same
/// id from two sources) count once.
pub fn match_session_id<'a, I>(
    arg: &str,
    candidates: I,
) -> Result<Option<String>, SessionIdMatchError>
where
    I: IntoIterator<Item = &'a str>,
{
    let arg = arg.trim();
    if arg.is_empty() {
        return Ok(None);
    }
    let mut direct = BTreeSet::new();
    let mut children = BTreeSet::new();
    for candidate in candidates {
        if candidate == arg {
            return Ok(Some(candidate.to_string()));
        }
        match prefix_match(arg, candidate) {
            PrefixMatch::Direct => {
                direct.insert(candidate);
            }
            PrefixMatch::Child => {
                children.insert(candidate);
            }
            PrefixMatch::No => {}
        }
    }
    let matches = if direct.is_empty() { children } else { direct };
    let total = matches.len();
    if total == 0 {
        return Ok(None);
    }
    if split_child(arg).0.chars().count() < MIN_PREFIX_LEN {
        return Err(SessionIdMatchError::TooShort {
            prefix: arg.to_string(),
            total,
        });
    }
    if total == 1 {
        return Ok(matches.into_iter().next().map(str::to_string));
    }
    Err(SessionIdMatchError::Ambiguous {
        prefix: arg.to_string(),
        candidates: matches.into_iter().take(MAX_LISTED_CANDIDATES).map(str::to_string).collect(),
        total,
    })
}

/// The subject ids of every report in the report store at `dir`
/// (`<id>.json` files; see [`crate::session_report::reports_dir`]).
///
/// A missing or unreadable store yields no ids: it is one candidate source
/// among several, and its absence is not an error for the command.
#[must_use]
pub fn stored_report_ids(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            name.strip_suffix(".json").filter(|stem| !stem.is_empty()).map(str::to_string)
        })
        .collect()
}

/// How long a candidate *listing* (every session of this machine's daemon,
/// for a prefix the server's resolver could not name) may take before it is
/// abandoned.
///
/// The listing is an extra request the command would not otherwise make, so
/// a slow daemon must not stall the command for it: past this, the argument
/// is used as given and the command meets the daemon on its ordinary path.
/// The server's resolver is not bounded by it ([`resolve_rest_target`]): that
/// answer is the command's own path.
pub const CANDIDATE_LOOKUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Whether the argument, exactly as given, names a stored report
/// ([`probe_report_store`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OriginalLookup {
    /// It does: it is never rewritten, even if it also prefixes longer ids.
    Resolves,
    /// It definitively does not (a 404, no stored report): expansion may run.
    NotFound,
    /// The question could not be answered (no target, a network error, a
    /// timeout). The argument is kept, so the command behaves as it did before
    /// prefixes existed.
    Unknown,
}

/// What a REST target's resolver answered for an argument
/// ([`resolve_rest_target`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerResolution {
    /// The one session it names: its id.
    Resolved(String),
    /// Several sessions: each candidate's id and, when it has one, handle.
    Ambiguous(Vec<(String, Option<String>)>),
    /// No session the caller may address (`404`).
    NotFound,
    /// A `responsibility:<label>` the server refused (SH-AREQ9), rendered.
    Refused(String),
    /// The resolver could not be asked (no answer, an error status): the
    /// argument is kept and the command meets the server on its own path.
    Unknown,
}

/// The resolution policy, independent of where answers come from.
///
/// An argument that is a full id is returned without running either future.
/// Otherwise `resolution` is the server's reading of it: a session it names
/// is used by its id, an ambiguous one fails listing the candidates, and an
/// unanswerable one is kept. Only a definitive [`ServerResolution::NotFound`]
/// goes on to `candidates` and [`match_session_id`], for the sessions the
/// server cannot see.
pub async fn expand_through_server<R, L>(
    arg: &str,
    resolution: R,
    candidates: L,
) -> Result<String, SessionIdMatchError>
where
    R: std::future::Future<Output = ServerResolution>,
    L: std::future::Future<Output = CandidateListing>,
{
    if is_full_session_id(arg.trim()) {
        return Ok(arg.to_string());
    }
    match resolution.await {
        ServerResolution::Resolved(id) => {
            if id != arg {
                tracing::debug!("the server resolved session reference `{arg}` to `{id}`");
            }
            Ok(id)
        }
        ServerResolution::Ambiguous(candidates) => {
            let mut rendered: Vec<String> = candidates
                .into_iter()
                .map(|(id, handle)| match handle {
                    Some(handle) => format!("{id}  {handle}"),
                    None => id,
                })
                .collect();
            rendered.sort();
            Err(SessionIdMatchError::AmbiguousReference {
                reference: arg.to_string(),
                candidates: rendered,
            })
        }
        ServerResolution::Refused(message) => Err(SessionIdMatchError::Responsibility {
            reference: arg.to_string(),
            message,
        }),
        ServerResolution::Unknown => Ok(arg.to_string()),
        // A responsibility names a session through the server's binding
        // only; no client-side candidate can stand in for it.
        ServerResolution::NotFound
            if matches!(
                ah_domain_types::session_handle::SessionRef::parse(arg.trim()),
                ah_domain_types::session_handle::SessionRef::Responsibility { .. }
            ) =>
        {
            Err(SessionIdMatchError::Responsibility {
                reference: arg.to_string(),
                message: format!("{arg}: the server names no session for this responsibility"),
            })
        }
        ServerResolution::NotFound => resolve_against(arg, &candidates.await),
    }
}

/// The ids a prefix is matched against, together with whether the listing
/// that gathered them answered at all.
///
/// An answered listing with no ids means the prefix is genuinely unknown; a
/// listing that timed out or failed means only that nothing could be checked.
/// The two are kept apart so the command can tell the user which it was
/// ([`unresolved_prefix_hint`]) instead of letting a transient outage surface
/// as its ordinary not-found error.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CandidateListing {
    /// Every id gathered; a source that did not answer contributes none.
    pub ids: Vec<String>,
    /// Why the listing did not answer, when it did not.
    pub failure: Option<ListingFailure>,
}

impl CandidateListing {
    /// A listing that answered with `ids` (possibly none).
    #[must_use]
    pub fn answered(ids: Vec<String>) -> Self {
        Self { ids, failure: None }
    }

    /// A listing that did not answer.
    #[must_use]
    pub fn failed(failure: ListingFailure) -> Self {
        Self {
            ids: Vec::new(),
            failure: Some(failure),
        }
    }
}

/// Why a candidate listing did not answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListingFailure {
    /// It was abandoned after [`CANDIDATE_LOOKUP_TIMEOUT`].
    TimedOut,
    /// It failed outright; the rendered error.
    Failed(String),
}

/// The one-line stderr warning for an argument kept as given because the
/// candidate listing did not answer — as distinct from answering that nothing
/// matches, when the command's own not-found error is the whole story and
/// this is `None`.
#[must_use]
pub fn unresolved_prefix_hint(arg: &str, listing: &CandidateListing) -> Option<String> {
    let hint = match listing.failure.as_ref()? {
        ListingFailure::TimedOut => format!(
            "could not resolve session prefix `{arg}` within {}s (the session store is busy)",
            CANDIDATE_LOOKUP_TIMEOUT.as_secs()
        ),
        ListingFailure::Failed(error) => {
            format!("could not resolve session prefix `{arg}`: listing sessions failed: {error}")
        }
    };
    Some(format!("warning: {hint}; pass the full id or retry"))
}

/// Match `arg` against `listing`: the full id it names, or `arg` itself when
/// nothing matches — preceded on stderr by [`unresolved_prefix_hint`] when
/// that is because the listing did not answer.
#[allow(clippy::disallowed_methods)] // The hint is user-facing CLI output, not a log line.
pub fn resolve_against(
    arg: &str,
    listing: &CandidateListing,
) -> Result<String, SessionIdMatchError> {
    match match_session_id(arg, listing.ids.iter().map(String::as_str))? {
        Some(full) => {
            if full != arg {
                tracing::debug!("resolved session id prefix `{arg}` to `{full}`");
            }
            Ok(full)
        }
        None => {
            if let Some(hint) = unresolved_prefix_hint(arg, listing) {
                eprintln!("{hint}");
            }
            Ok(arg.to_string())
        }
    }
}

/// Whether the report store at `dir` holds a report for `id` exactly.
///
/// An id the store refuses as a path ([`crate::session_report::report_path`])
/// is [`OriginalLookup::Unknown`], so the command reports that refusal itself.
#[must_use]
pub fn probe_report_store(dir: &Path, id: &str) -> OriginalLookup {
    match crate::session_report::report_path(dir, id) {
        Ok(path) if path.is_file() => OriginalLookup::Resolves,
        Ok(_) => OriginalLookup::NotFound,
        Err(_) => OriginalLookup::Unknown,
    }
}

/// The session `target`'s resolver names for `reference`
/// (`GET /api/v1/sessions/resolve`, SH-AREQ7).
///
/// Not bounded by a timeout of its own: the answer is the command's first
/// request, and a server slower than a short bound is still a server that
/// holds the session. A transport failure or an error status is
/// [`ServerResolution::Unknown`], so the command reports the server's
/// condition on its own path rather than a missing session.
pub async fn resolve_rest_target(target: &RestTarget, reference: &str) -> ServerResolution {
    use ah_rest_client::SessionResolution;
    match target.rest_client().resolve_session_reference(reference).await {
        Ok(SessionResolution::Found(resolved)) => {
            ServerResolution::Resolved(resolved.view.session.id.clone())
        }
        Ok(SessionResolution::Ambiguous(candidates)) => ServerResolution::Ambiguous(
            candidates
                .into_iter()
                .map(|candidate| (candidate.id, candidate.handle.map(|handle| handle.display)))
                .collect(),
        ),
        Ok(SessionResolution::NotFound) => ServerResolution::NotFound,
        Ok(SessionResolution::ResponsibilityRefused(refusal)) => {
            ServerResolution::Refused(render_responsibility_refusal(&refusal))
        }
        Err(error) => {
            tracing::debug!("could not ask the server to resolve session `{reference}`: {error}");
            ServerResolution::Unknown
        }
    }
}

/// A refused `responsibility:<label>` as the CLI prints it
/// (`specs/Session-Handles.md` SH-AREQ9, SH-AREQ10): the server's message,
/// then every candidate of a label found in several sources.
#[must_use]
pub fn render_responsibility_refusal(
    refusal: &ah_rest_api_contract::ResponsibilityRefusal,
) -> String {
    let mut out = crate::session_report::inert_text(&refusal.message);
    for candidate in &refusal.candidates {
        let named = [
            candidate.handle.as_deref(),
            candidate.session_id.as_deref(),
            candidate.person.as_deref(),
            candidate.display_name.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("  ");
        out.push_str(&format!(
            "\n  {}: {}",
            crate::session_report::inert_text(&candidate.source),
            crate::session_report::inert_text(&named)
        ));
    }
    out
}

/// Every session id `target` lists, bounded by [`CANDIDATE_LOOKUP_TIMEOUT`].
/// A failure or timeout yields no candidates rather than an error, but is
/// recorded so that it is not mistaken for an unknown prefix.
pub async fn list_rest_target(target: &RestTarget) -> CandidateListing {
    match tokio::time::timeout(
        CANDIDATE_LOOKUP_TIMEOUT,
        crate::session_cmd::list_all_session_ids(target),
    )
    .await
    {
        Ok(Ok(ids)) => CandidateListing::answered(ids),
        Ok(Err(error)) => {
            tracing::debug!("could not list sessions to resolve a session id prefix: {error:#}");
            CandidateListing::failed(ListingFailure::Failed(format!("{error:#}")))
        }
        Err(_) => {
            tracing::debug!("listing sessions to resolve a session id prefix timed out");
            CandidateListing::failed(ListingFailure::TimedOut)
        }
    }
}

/// Number of leading characters of a session id that name per-session
/// runtime paths (socket directories, browser profiles) and that the WebUI
/// prints as the short form.
pub const SHORT_SESSION_ID_CHARS: usize = 8;

/// The short form of `session_id`: its first [`SHORT_SESSION_ID_CHARS`]
/// characters, or the whole id when it is shorter.
///
/// Counted in characters, not bytes, so an id with a multi-byte character in
/// its head yields a prefix instead of panicking on a char boundary. For the
/// ASCII ids Agent Harbor issues this equals the first eight bytes, so paths
/// derived from it do not move.
#[must_use]
pub fn short_session_id(session_id: &str) -> &str {
    match session_id.char_indices().nth(SHORT_SESSION_ID_CHARS) {
        Some((end, _)) => &session_id[..end],
        None => session_id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PARENT: &str = "a7342e21-62c3-45fc-9459-c1ae60dcfe47";
    const OTHER: &str = "22996810-0b1c-4d2e-8f3a-5b6c7d8e9f00";
    const SIBLING: &str = "a7342e99-0000-4000-8000-000000000000";

    fn ids() -> Vec<String> {
        vec![
            PARENT.to_string(),
            format!("{PARENT}.corner-cases"),
            format!("{PARENT}.correctness"),
            OTHER.to_string(),
            SIBLING.to_string(),
        ]
    }

    fn resolve(arg: &str) -> Result<Option<String>, SessionIdMatchError> {
        let ids = ids();
        match_session_id(arg, ids.iter().map(String::as_str))
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_exact_match_wins_even_when_it_prefixes_others() {
        // `ses_1` is a prefix of `ses_12`, and is also shorter than the
        // minimum: the exact match must still win.
        let ids = ["ses_1", "ses_12", "s"];
        assert_eq!(
            match_session_id("ses_1", ids).expect("exact"),
            Some("ses_1".to_string())
        );
        assert_eq!(
            match_session_id("s", ids).expect("exact"),
            Some("s".to_string())
        );
        assert_eq!(resolve(PARENT).expect("exact"), Some(PARENT.to_string()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_unique_prefix_resolves_to_the_full_id() {
        // The eight characters the WebUI task feed shows.
        assert_eq!(
            resolve("22996810").expect("unique"),
            Some(OTHER.to_string())
        );
        // The parent's short id is not ambiguous with its own children.
        assert_eq!(
            resolve("a7342e21").expect("unique"),
            Some(PARENT.to_string())
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_ambiguous_prefix_lists_the_candidates() {
        let error = resolve("a7342e").expect_err("ambiguous");
        assert_eq!(
            error,
            SessionIdMatchError::Ambiguous {
                prefix: "a7342e".to_string(),
                candidates: vec![PARENT.to_string(), SIBLING.to_string()],
                total: 2,
            }
        );
        let message = error.to_string();
        assert!(
            message.contains(PARENT) && message.contains(SIBLING),
            "{message}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_ambiguity_error_is_bounded() {
        let many: Vec<String> = (0..25).map(|n| format!("abcd{n:04}")).collect();
        let error =
            match_session_id("abcd", many.iter().map(String::as_str)).expect_err("ambiguous");
        let SessionIdMatchError::Ambiguous {
            candidates, total, ..
        } = &error
        else {
            panic!("expected ambiguity, got {error:?}");
        };
        assert_eq!(candidates.len(), MAX_LISTED_CANDIDATES);
        assert_eq!(*total, 25);
        assert!(error.to_string().contains("and 15 more"), "{error}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn no_match_leaves_the_argument_to_the_callers_not_found_path() {
        assert_eq!(resolve("ffffffff").expect("none"), None);
        assert_eq!(resolve("a7342e21.no-such-reviewer").expect("none"), None);
        assert_eq!(
            match_session_id("abcd", std::iter::empty()).expect("none"),
            None
        );
        assert_eq!(resolve("").expect("none"), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_child_id_resolves_from_a_short_parent_and_its_suffix() {
        let corner = format!("{PARENT}.corner-cases");
        assert_eq!(
            resolve("a7342e21.corner-cases").expect("child"),
            Some(corner.clone())
        );
        // A prefix of the child id, cut inside both segments.
        assert_eq!(
            resolve("a7342e21-62c3.corner").expect("child"),
            Some(corner.clone())
        );
        // With the parent absent, a dot-less prefix reaches its children...
        let only_children = [corner.as_str(), "22996810-0b1c-4d2e-8f3a-5b6c7d8e9f00.x"];
        assert_eq!(
            match_session_id("a7342e21", only_children).expect("child"),
            Some(corner.clone())
        );
        // ...but never when it also prefixes a top-level id.
        let with_parent = [corner.as_str(), PARENT];
        assert_eq!(
            match_session_id("a7342e21", with_parent).expect("parent"),
            Some(PARENT.to_string())
        );
        // A suffix prefix shared by two reviewers is ambiguous between them.
        let error = resolve("a7342e21.cor").expect_err("ambiguous");
        assert!(
            matches!(&error, SessionIdMatchError::Ambiguous { total: 2, .. }),
            "{error:?}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_prefix_below_the_minimum_length_is_refused_by_policy() {
        // Unique today, refused anyway.
        let error = resolve("229").expect_err("too short");
        assert_eq!(
            error,
            SessionIdMatchError::TooShort {
                prefix: "229".to_string(),
                total: 1,
            }
        );
        assert!(
            error.to_string().contains("at least 4 characters"),
            "{error}"
        );
        // The head of a child argument is what is measured.
        assert!(matches!(
            resolve("a73.corner-cases"),
            Err(SessionIdMatchError::TooShort { .. })
        ));
        // Exactly the minimum is accepted.
        assert_eq!(resolve("2299").expect("unique"), Some(OTHER.to_string()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn duplicate_candidates_from_two_sources_count_once() {
        let ids = [OTHER, OTHER];
        assert_eq!(
            match_session_id("2299", ids).expect("unique"),
            Some(OTHER.to_string())
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_a_canonical_uuid_skips_resolution() {
        assert!(is_full_session_id(PARENT));
        assert!(is_full_session_id(&format!("{PARENT}.corner-cases")));
        assert!(is_full_session_id(&PARENT.to_ascii_uppercase()));
        assert!(!is_full_session_id(&format!("{PARENT}.")));
        assert!(!is_full_session_id("a7342e21"));
        assert!(!is_full_session_id("a7342e21.corner-cases"));
        assert!(!is_full_session_id("ses_1"));
        assert!(!is_full_session_id("a7342e2162c345fc9459c1ae60dcfe47"));
        assert!(!is_full_session_id("g7342e21-62c3-45fc-9459-c1ae60dcfe47"));
    }

    /// A future that fails the test if it is ever polled: proves a lookup the
    /// policy must skip really is skipped.
    async fn never<T>() -> T {
        panic!("this lookup must not run")
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_servers_answer_decides_and_only_its_not_found_expands() {
        // The server names the session (an exact id, a handle, a prefix): its
        // id is used, and the candidates are not even fetched.
        let resolved = expand_through_server(
            "host-a:term@mgr",
            async { ServerResolution::Resolved("s-a-term".to_string()) },
            never(),
        )
        .await
        .expect("resolved");
        assert_eq!(resolved, "s-a-term");
        // `ses_1` is a session the server can `get` but does not list: kept.
        let kept = expand_through_server(
            "ses_1",
            async { ServerResolution::Resolved("ses_1".to_string()) },
            never(),
        )
        .await
        .expect("kept");
        assert_eq!(kept, "ses_1");
        // An unanswerable resolver keeps it too: the command meets the server
        // on its own path, and nothing is listed.
        let kept = expand_through_server("ses_1", async { ServerResolution::Unknown }, never())
            .await
            .expect("kept");
        assert_eq!(kept, "ses_1");
        // Only a definitive not-found consults the client-side candidates.
        let expanded =
            expand_through_server("ses_1", async { ServerResolution::NotFound }, async {
                CandidateListing::answered(vec!["ses_12".to_string()])
            })
            .await
            .expect("expanded");
        assert_eq!(expanded, "ses_12");
        // A listing that names nothing leaves the argument as given.
        let kept = expand_through_server("ses_1", async { ServerResolution::NotFound }, async {
            CandidateListing::answered(vec![])
        })
        .await
        .expect("kept");
        assert_eq!(kept, "ses_1");
        // An ambiguous reference fails, naming every candidate with its handle.
        let error = expand_through_server(
            "@term@mgr",
            async {
                ServerResolution::Ambiguous(vec![
                    ("s-b-term".to_string(), Some("host-b:term@mgr".to_string())),
                    ("s-a-term".to_string(), Some("host-a:term@mgr".to_string())),
                ])
            },
            never(),
        )
        .await
        .expect_err("ambiguous");
        let message = error.to_string();
        assert!(message.contains("`@term@mgr` is ambiguous"), "{message}");
        assert!(message.contains("s-a-term  host-a:term@mgr"), "{message}");
        assert!(message.contains("s-b-term  host-b:term@mgr"), "{message}");
        // A full id runs neither lookup.
        let kept = expand_through_server(PARENT, never(), never()).await.expect("full");
        assert_eq!(kept, PARENT);
    }

    /// A listing that did not answer is told apart from one that answered
    /// "nothing matches": only the former earns the stderr warning, and only
    /// when the prefix then stays unresolved.
    #[test]
    #[serial_test::parallel(env)]
    fn a_listing_that_did_not_answer_is_told_apart_from_no_match() {
        let none = CandidateListing::answered(vec![]);
        assert_eq!(unresolved_prefix_hint("a7342e21", &none), None);
        assert_eq!(
            resolve_against("a7342e21", &none).expect("kept"),
            "a7342e21"
        );

        let timed_out = CandidateListing::failed(ListingFailure::TimedOut);
        let hint = unresolved_prefix_hint("a7342e21", &timed_out).expect("a timeout is explained");
        assert!(hint.starts_with("warning: "), "{hint}");
        assert!(hint.contains("`a7342e21`"), "{hint}");
        assert!(
            hint.contains(&format!("within {}s", CANDIDATE_LOOKUP_TIMEOUT.as_secs())),
            "{hint}"
        );
        assert!(hint.contains("pass the full id or retry"), "{hint}");
        assert!(!hint.contains('\n'), "one line: {hint}");
        assert_eq!(
            resolve_against("a7342e21", &timed_out).expect("kept"),
            "a7342e21"
        );

        let failed = CandidateListing::failed(ListingFailure::Failed("403 Forbidden".into()));
        let hint = unresolved_prefix_hint("a7342e21", &failed).expect("a failure is explained");
        assert!(hint.contains("403 Forbidden"), "{hint}");

        // Candidates from another source still resolve a prefix even when the
        // listing itself did not answer.
        let partial = CandidateListing {
            ids: ids(),
            failure: Some(ListingFailure::TimedOut),
        };
        assert_eq!(
            resolve_against("a7342e21", &partial).expect("resolved"),
            PARENT
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_hex_prefix_matches_case_insensitively_and_other_ids_do_not() {
        assert_eq!(
            resolve("A7342E21").expect("unique"),
            Some(PARENT.to_string())
        );
        assert_eq!(
            resolve("A7342E21.corner-cases").expect("child"),
            Some(format!("{PARENT}.corner-cases"))
        );
        // The suffix and non-hex ids keep their case.
        assert_eq!(resolve("a7342e21.CORNER-CASES").expect("none"), None);
        let ids = ["ses_12"];
        assert_eq!(match_session_id("SES_1", ids).expect("none"), None);
        assert_eq!(
            match_session_id("ses_1", ids).expect("unique"),
            Some("ses_12".to_string())
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_report_store_probe_distinguishes_present_absent_and_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("ses_1.json"), "{}").expect("write");
        assert_eq!(
            probe_report_store(dir.path(), "ses_1"),
            OriginalLookup::Resolves
        );
        assert_eq!(
            probe_report_store(dir.path(), "ses_2"),
            OriginalLookup::NotFound
        );
        assert_eq!(
            probe_report_store(dir.path(), "../../etc/passwd"),
            OriginalLookup::Unknown
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_report_store_yields_its_subject_ids() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join(format!("{OTHER}.json")), "{}").expect("write");
        std::fs::write(dir.path().join("notes.txt"), "").expect("write");
        std::fs::write(dir.path().join(".json"), "").expect("write");
        assert_eq!(stored_report_ids(dir.path()), vec![OTHER.to_string()]);
        assert!(stored_report_ids(&dir.path().join("missing")).is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_short_form_counts_characters_and_never_splits_one() {
        assert_eq!(short_session_id("22996810-4865-47c2"), "22996810");
        assert_eq!(short_session_id("abc"), "abc");
        assert_eq!(short_session_id(""), "");
        // A byte slice at 8 would split `é` (bytes 7..9) and panic.
        assert_eq!(short_session_id("abcdefgé-rest"), "abcdefgé");
        assert_eq!(short_session_id("abcdefgé"), "abcdefgé");
    }
}
