// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Provisioning step implementations.
//!
//! This module contains all the concrete provisioning steps that can be
//! executed on remote hosts:
//!
//! - [`OsDetectionStep`]: Detects the remote operating system.
//! - [`NixInstallStep`]: Installs the Nix package manager.
//! - [`BuildPrerequisitesStep`]: Installs build prerequisites (git, curl, rsync).
//! - [`SshKeySetupStep`]: Configures SSH authorized keys.
//! - [`WorkspaceSetupStep`]: Creates the workspace directory structure.

pub mod build_prereqs;
pub mod nix_install;
pub mod os_detection;
pub mod ssh_key_setup;
pub mod workspace_setup;

pub use build_prereqs::BuildPrerequisitesStep;
pub use nix_install::NixInstallStep;
pub use os_detection::{DetectedOs, OsDetectionStep};
pub use ssh_key_setup::SshKeySetupStep;
pub use workspace_setup::WorkspaceSetupStep;
