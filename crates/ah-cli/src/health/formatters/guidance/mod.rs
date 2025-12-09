// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration guidance helpers

mod kitty;
mod zellij;

pub use kitty::get_kitty_configuration_guidance;
pub use zellij::get_zellij_version_guidance;
