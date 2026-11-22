// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fail-soft outcome of a focus request and the throttle in front of it
//! (Handling-AH-URL-Scheme.md, "Fail-soft" and "Security of surface links").
//!
//! Delivery never depends on focus: the link reaches the dashboard first, and
//! focus is a best effort whose outcome is reported in one notification. The
//! throttle keeps a web page that fires links in a loop from pulling the window
//! forward over and over.

use std::collections::{HashMap, VecDeque};

/// Two identical links within this many milliseconds are dropped.
pub const DUPLICATE_WINDOW_MS: u64 = 2_000;
/// At most one raise per this many milliseconds.
pub const MIN_RAISE_INTERVAL_MS: u64 = 10_000;
/// The window in which raises are counted.
pub const BURST_WINDOW_MS: u64 = 60_000;
/// Raises allowed in one burst window. The next one needs the user's consent,
/// and the default answer is no, so it is not made.
pub const BURST_LIMIT: usize = 3;

/// The result of a focus request, reported to the user in one notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusOutcome {
    /// The dashboard's window came to the front.
    Focused,
    /// The application came forward, but its window could not be chosen (L7).
    AppActivated,
    /// No window of the dashboard's host was found.
    NotFound,
    /// The operating system declined the raise.
    Refused,
    /// Accessibility permission is missing on macOS; names the remedy.
    NoPermission,
    /// This desktop has no interface that lets an application raise another's window.
    Unsupported,
    /// The throttle did not allow a raise. The link was still delivered.
    SkippedRateLimited,
}

impl FocusOutcome {
    /// The spec's name for the outcome.
    pub fn as_str(self) -> &'static str {
        match self {
            FocusOutcome::Focused => "focused",
            FocusOutcome::AppActivated => "app-activated",
            FocusOutcome::NotFound => "not-found",
            FocusOutcome::Refused => "refused",
            FocusOutcome::NoPermission => "no-permission",
            FocusOutcome::Unsupported => "unsupported",
            FocusOutcome::SkippedRateLimited => "skipped-rate-limited",
        }
    }

    /// Whether the window did not come forward as asked.
    pub fn is_failure(self) -> bool {
        self != FocusOutcome::Focused
    }

    /// The sentence the user reads. It says that the link was delivered where
    /// the outcome says the window did not come forward.
    pub fn user_message(self) -> &'static str {
        match self {
            FocusOutcome::Focused => "The dashboard window came to the front.",
            FocusOutcome::AppActivated => {
                "The terminal came forward, but Agent Harbor could not tell which window is the dashboard. The link is in the dashboard."
            }
            FocusOutcome::NotFound => {
                "Agent Harbor could not find the window that hosts the dashboard. The link is in the dashboard."
            }
            FocusOutcome::Refused => {
                "The system refused to bring the dashboard window forward. The link is in the dashboard."
            }
            FocusOutcome::NoPermission => {
                "Agent Harbor needs the Accessibility permission to bring the window forward; run `ah health fix-accessibility`. The link is in the dashboard."
            }
            FocusOutcome::Unsupported => {
                "Your desktop does not let applications raise other windows. The link is in the dashboard."
            }
            FocusOutcome::SkippedRateLimited => {
                "Several links came in quickly, so the window was not brought forward again. The link is in the dashboard."
            }
        }
    }
}

/// What the throttle decides for one link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    /// Raise the window now.
    Raise,
    /// Too soon after a raise, or the burst limit is reached: the link is
    /// delivered and the outcome is `skipped-rate-limited`.
    RateLimited,
    /// The same link again within [`DUPLICATE_WINDOW_MS`]: dropped.
    Duplicate,
    /// The link did not arrive by OS activation (a page did not open it through
    /// the operating system), so it does not move the window.
    NotByActivation,
    /// The screen is locked: no raise.
    ScreenLocked,
}

/// Decides whether a link may raise the dashboard window.
///
/// Only a raise that is admitted is counted; a refused raise is not retried.
#[derive(Debug, Default)]
pub struct FocusThrottle {
    raises: VecDeque<u64>,
    last_seen: HashMap<String, u64>,
}

impl FocusThrottle {
    /// Admits or refuses one link at `now_ms`. `link_key` identifies the link
    /// (its target and surface); two admitted links with the same key within
    /// [`DUPLICATE_WINDOW_MS`] are duplicates.
    pub fn admit(
        &mut self,
        now_ms: u64,
        link_key: &str,
        by_os_activation: bool,
        screen_locked: bool,
    ) -> Admission {
        if let Some(&seen) = self.last_seen.get(link_key) {
            if now_ms.saturating_sub(seen) <= DUPLICATE_WINDOW_MS {
                return Admission::Duplicate;
            }
        }
        self.last_seen.insert(link_key.to_string(), now_ms);

        if !by_os_activation {
            return Admission::NotByActivation;
        }
        if screen_locked {
            return Admission::ScreenLocked;
        }

        while let Some(&oldest) = self.raises.front() {
            if now_ms.saturating_sub(oldest) >= BURST_WINDOW_MS {
                self.raises.pop_front();
            } else {
                break;
            }
        }
        if let Some(&last) = self.raises.back() {
            if now_ms.saturating_sub(last) < MIN_RAISE_INTERVAL_MS {
                return Admission::RateLimited;
            }
        }
        if self.raises.len() >= BURST_LIMIT {
            return Admission::RateLimited;
        }
        self.raises.push_back(now_ms);
        Admission::Raise
    }
}
