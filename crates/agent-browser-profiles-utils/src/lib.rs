// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Utilities for agent browser profile management.
//!
//! This crate provides higher-level utilities built on top of
//! [`agent_browser_profiles`] (metadata spec) and
//! [`browser_credentials_migration`] (cookie I/O):
//!
//! - **Cookie verification** ([`cookie_check`]) — service-specific session
//!   cookie detection for ChatGPT, Claude, Gemini, and Grok.
//! - **Service domain mappings** — canonical domain lists for known AI chat
//!   services, shared between health diagnostics and migration.

pub mod cookie_check;
