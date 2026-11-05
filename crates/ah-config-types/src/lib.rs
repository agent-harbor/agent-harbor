// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Distributed, strongly-typed configuration structs for Agent Harbor modules.
//!
//! This crate provides the individual configuration types that are used by different
//! parts of the agent-harbor system. These types are designed to be extracted from
//! the final merged configuration JSON.
//!
//! The `UiRoot` struct gets flattened into the main schema, while other structs
//! like `RepoConfig` remain as nested sections.

pub mod account_limits;
pub mod account_policy;
pub mod ask;
pub mod branch;
pub mod breakage_reports;
pub mod bundles;
pub mod command_execution;
pub mod credential_storage;
pub mod custom_llm_providers;
pub mod data_sources;
pub mod duration;
pub mod execution_profiles;
pub mod experimental;
pub mod extensions;
pub mod fleetctl;
pub mod history;
pub mod import;
pub mod inbound_email;
pub mod inbox;
pub mod llm_policy;
pub mod llm_provider;
pub mod llm_proxy;
pub mod milestones;
pub mod monitoring;
pub mod network;
pub mod org;
pub mod plugin_host;
pub mod policy_floor;
pub mod project_materializers;
pub mod rendezvous;
pub mod repo;
pub mod repositories;
pub mod research;
pub mod sandbox;
pub mod sandbox_defaults;
pub mod sandbox_profiles;
pub mod screen_activity;
pub mod secret_shielding;
pub mod server;
pub mod session_trust;
pub mod sharing;
pub mod starting_point;
pub mod sudo;
pub mod ui;
