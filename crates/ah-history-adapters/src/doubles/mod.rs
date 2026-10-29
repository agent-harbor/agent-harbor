// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The deterministic test doubles of each platform's API, behind the
//! `test-doubles` feature: scripted data served the way the platform pages
//! it, every call recorded, failures injectable
//! (`specs/External-Conversation-Routing.md` § "Adapter Mock impl
//! contract"). The real clients are tested against loopback HTTP servers
//! that answer as the platform documents (`wiremock`); the doubles exercise
//! the adapters' paging, threading, naming and extraction without a network.
//! The export and local-store adapters need no double: their tests write
//! invented export files and read them with the real parsers.

pub mod github;
pub mod gitlab;
pub mod gmail;
pub mod imap;
pub mod outlook;
pub mod slack;
