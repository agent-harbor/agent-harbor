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
//!   what the user sees.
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

fn prefix_match(arg: &str, candidate: &str) -> PrefixMatch {
    let (arg_head, arg_suffix) = split_child(arg);
    let (candidate_head, candidate_suffix) = split_child(candidate);
    if !candidate_head.starts_with(arg_head) {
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

/// Resolve a session id argument to the full id, consulting the local report
/// store and, when given, the session list of `target`.
///
/// A full id is returned unchanged without consulting anything. A failure to
/// list sessions is logged and tolerated: the report store may still resolve
/// the prefix, and if nothing does, the argument is returned unchanged so the
/// command reports its usual not-found error.
pub async fn resolve_session_id_arg(
    arg: &str,
    target: Option<&RestTarget>,
) -> anyhow::Result<String> {
    if is_full_session_id(arg.trim()) {
        return Ok(arg.to_string());
    }
    let mut candidates: Vec<String> = match crate::session_report::reports_dir() {
        Ok(dir) => stored_report_ids(&dir),
        Err(error) => {
            tracing::debug!("no report store to resolve session id `{arg}` against: {error:#}");
            Vec::new()
        }
    };
    if let Some(target) = target {
        match crate::session_cmd::list_all_session_ids(target).await {
            Ok(ids) => candidates.extend(ids),
            Err(error) => {
                tracing::debug!("could not list sessions to resolve session id `{arg}`: {error:#}");
            }
        }
    }
    let resolved = match_session_id(arg, candidates.iter().map(String::as_str))?;
    if let Some(full) = &resolved {
        if full != arg {
            tracing::debug!("resolved session id prefix `{arg}` to `{full}`");
        }
    }
    Ok(resolved.unwrap_or_else(|| arg.to_string()))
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
    fn duplicate_candidates_from_two_sources_count_once() {
        let ids = [OTHER, OTHER];
        assert_eq!(
            match_session_id("2299", ids).expect("unique"),
            Some(OTHER.to_string())
        );
    }

    #[test]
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

    #[test]
    fn the_report_store_yields_its_subject_ids() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join(format!("{OTHER}.json")), "{}").expect("write");
        std::fs::write(dir.path().join("notes.txt"), "").expect("write");
        std::fs::write(dir.path().join(".json"), "").expect("write");
        assert_eq!(stored_report_ids(dir.path()), vec![OTHER.to_string()]);
        assert!(stored_report_ids(&dir.path().join("missing")).is_empty());
    }
}
