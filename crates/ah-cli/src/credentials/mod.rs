// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Credentials-related helpers for the CLI glue layer.

pub mod acquisition_service;
pub mod adoption;
pub mod amp;
pub mod aws_provisioner_cmd;
pub mod cdp_consent;
pub mod commands;
pub mod custodian_sync;
pub mod custody;
pub mod dense_table;
pub mod device_code;
pub mod device_enrollment;
pub mod email_forwarding;
pub mod email_forwarding_agent;
pub mod email_forwarding_apple_mail;
pub mod email_forwarding_imap;
pub mod email_forwarding_manual;
pub mod email_forwarding_playbook;
pub mod email_login;
pub mod endpoint_accounts;
pub mod enroll;
pub mod enroll_token;
pub mod full_login;
pub mod hub_view;
pub mod import_browser;
pub mod import_opencode;
pub mod login;
pub mod mint;
pub mod muse;
pub mod passkey;
pub mod passphrase_change;
pub mod projection;
pub mod refresh;
pub mod refresh_adapter;
pub mod remote_refresh;
#[cfg(target_os = "linux")]
pub(crate) mod sandbox_hiding;
pub mod scan;
pub mod service_credentials;
pub mod service_oauth;
pub mod setup_agent_llm;
pub mod setup_browser;
pub mod share;
pub mod standing_cmd;
pub mod standing_hub;
pub mod status;
pub mod sync;
pub mod sync_policy;
pub mod usage_refresh;
pub mod vault_accounts;
pub mod vault_bridge;
pub mod vault_unlock;
pub mod web_reauth;

pub use acquisition_service::{AcquisitionService, StoredAcquisition};
pub use commands::{CredentialCommands, CredentialsArgs};
