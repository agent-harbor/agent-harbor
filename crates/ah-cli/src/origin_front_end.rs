// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The front-end a launch from this process is started from
//! (`specs/Session-Lifecycle.md` § Every Session on the Lifecycle Feed,
//! FES-AREQ10).
//!
//! A command typed in a terminal is `cli`. A program that runs `ah` on the
//! operator's behalf says what it is in [`ORIGIN_FRONT_END_ENV`]: the
//! operator's `ai --ah-lite` wrapper sets `ah-lite`. The value is the origin
//! of the launch it was handed to and nothing else: `main` takes it out of the
//! environment ([`take_at_process_start`]) before anything is started, so a
//! session the agent starts with its own `ah` launcher records `cli` rather
//! than inheriting `ah-lite`. The one exception is `manager`, which is kept in
//! the environment, so every worker a Manager's agent starts, with whichever
//! launcher, records `manager`.
//!
//! [`ORIGIN_FRONT_END_ENV`]: ah_domain_types::ORIGIN_FRONT_END_ENV

use std::sync::OnceLock;

use ah_domain_types::{ORIGIN_FRONT_END_ENV, OriginFrontEnd};

/// What [`take_at_process_start`] read: the variable's value (`None` when it
/// was unset).
static TAKEN: OnceLock<Option<String>> = OnceLock::new();

/// Read [`ORIGIN_FRONT_END_ENV`] for this process and remove it from the
/// environment unless it says `manager`, so nothing this process starts
/// inherits another front-end's origin.
///
/// Call it in `main` while the process has one thread and has started
/// nothing, as `std::env::remove_var` requires.
///
/// [`ORIGIN_FRONT_END_ENV`]: ah_domain_types::ORIGIN_FRONT_END_ENV
pub fn take_at_process_start() {
    let value = std::env::var(ORIGIN_FRONT_END_ENV).ok();
    if !kept_for_children(value.as_deref()) {
        // SAFETY: the caller is `main` before any thread exists.
        unsafe { std::env::remove_var(ORIGIN_FRONT_END_ENV) };
    }
    let _ = TAKEN.set(value);
}

/// Whether a value of the variable stays in the environment for this
/// process's children: only `manager`.
fn kept_for_children(value: Option<&str>) -> bool {
    value.map(str::trim) == Some(OriginFrontEnd::Manager.as_str())
}

/// The origin of a launch from this process: what [`take_at_process_start`]
/// read (the environment itself in a process that did not call it, a test or
/// an embedding), else `cli`. A value that does not parse is logged as a
/// warning and ignored, so a misspelled variable never stops a launch.
pub fn from_environment() -> OriginFrontEnd {
    let value = match TAKEN.get() {
        Some(value) => value.clone(),
        None => std::env::var(ORIGIN_FRONT_END_ENV).ok(),
    };
    let (origin, problem) = resolve(value.as_deref());
    if let Some(problem) = problem {
        tracing::warn!(event = "origin_front_end_ignored", "{problem}");
    }
    origin
}

/// [`from_environment`] over `value`, the variable's value (`None` when
/// unset), and the warning an unusable one gets. An empty value is unset.
/// `unknown` is not a front-end a launch can be started from, so it reads
/// `cli` like an unset variable.
pub fn resolve(value: Option<&str>) -> (OriginFrontEnd, Option<String>) {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return (OriginFrontEnd::Cli, None);
    };
    match value.parse::<OriginFrontEnd>() {
        Ok(OriginFrontEnd::Unknown) => (OriginFrontEnd::Cli, None),
        Ok(origin) => (origin, None),
        Err(error) => (
            OriginFrontEnd::Cli,
            Some(format!(
                "ignoring {ORIGIN_FRONT_END_ENV}: {error}; the session records `cli`"
            )),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unset, empty and `unknown` read `cli`; a built-in front-end and an
    /// extension's id are taken as they are; a malformed value reads `cli`
    /// with a warning that names the variable.
    ///
    /// @tag front-end-surfaces
    /// @spec specs/Session-Lifecycle.md#every-session-on-the-lifecycle-feed-fes-m0
    #[test]
    fn test_launch_origin_from_the_environment() {
        assert_eq!(resolve(None), (OriginFrontEnd::Cli, None));
        assert_eq!(resolve(Some("  ")), (OriginFrontEnd::Cli, None));
        assert_eq!(resolve(Some("unknown")), (OriginFrontEnd::Cli, None));
        assert_eq!(resolve(Some("ah-lite")), (OriginFrontEnd::AhLite, None));
        assert_eq!(resolve(Some("manager")), (OriginFrontEnd::Manager, None));
        assert_eq!(
            resolve(Some("ah-background")),
            (OriginFrontEnd::Extension("ah-background".to_string()), None)
        );
        let (origin, warning) = resolve(Some("Not Valid"));
        assert_eq!(origin, OriginFrontEnd::Cli);
        assert!(
            warning.as_deref().is_some_and(|warning| warning.contains(ORIGIN_FRONT_END_ENV)),
            "{warning:?}"
        );
    }

    /// Only `manager` stays in the environment for this process's children:
    /// a session an `ai --ah-lite` agent starts records `cli`, a worker a
    /// Manager's agent starts records `manager` (Note 368, 2026-11-26).
    ///
    /// @tag front-end-surfaces
    /// @spec specs/Session-Lifecycle.md#every-session-on-the-lifecycle-feed-fes-m0
    #[test]
    fn test_only_manager_is_inherited_by_children() {
        assert!(kept_for_children(Some("manager")));
        for scrubbed in [
            None,
            Some("ah-lite"),
            Some("cli"),
            Some("webui"),
            Some("x.ext"),
        ] {
            assert!(!kept_for_children(scrubbed), "{scrubbed:?} kept");
        }
    }
}
