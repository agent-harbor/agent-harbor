// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-url-handler`: the handler the operating system runs for an
//! `agent-harbor://` link (`specs/Handling-AH-URL-Scheme.md` § The URL handler
//! and `ah open`, AUL-AREQ4 to AUL-AREQ6).
//!
//! It decides nothing itself. It runs `ah open <url>` (the one resolver, with
//! origin `os`; `specs/Intents.md` § Where the layer runs) with no terminal,
//! reads the one JSON line `ah open` prints, logs what happened and, when the
//! link opened nothing, shows a notification saying why
//! ([`handoff`], [`notify`]). With no terminal, `ah open` cannot ask for a
//! confirmation that has nowhere else to be shown, so such a link is refused
//! (AUL-AREQ5).
//!
//! `ah-url-handler register | unregister | status` registers it as the user's
//! handler of the scheme, per user and without elevation, on Linux (an XDG
//! desktop entry), macOS (a helper bundle declaring `CFBundleURLTypes`) and
//! Windows (`HKCU\Software\Classes\agent-harbor`) ([`register`]). The plans
//! each system's registration writes are pure functions tested on every
//! system; applying them is tested on the system itself.

pub mod handoff;
#[cfg(target_os = "macos")]
pub mod macos_events;
pub mod notify;
pub mod register;

/// The URL scheme handled.
pub const SCHEME: &str = "agent-harbor";
