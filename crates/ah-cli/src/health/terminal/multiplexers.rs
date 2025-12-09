// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Terminal multiplexer availability checks

use ah_mux::{ScreenMultiplexer, TmuxMultiplexer};
use ah_mux_core::Multiplexer;
use std::collections::HashMap;
use tracing::debug;

/// Get terminal multiplexer status with version information
pub fn get_multiplexer_status() -> HashMap<String, String> {
    debug!("Checking terminal multiplexer availability");
    let mut multiplexers = HashMap::new();

    // Check tmux
    let tmux_status = get_tmux_health_status();
    multiplexers.insert("tmux".to_string(), tmux_status);

    // Check zellij
    let zellij_status = get_zellij_health_status();
    multiplexers.insert("zellij".to_string(), zellij_status);

    // Check screen
    let screen_status = get_screen_health_status();
    multiplexers.insert("screen".to_string(), screen_status);

    debug!(multiplexers = ?multiplexers, "Multiplexer status check completed");
    multiplexers
}

/// Get tmux health status using the Tmux multiplexer implementation
fn get_tmux_health_status() -> String {
    debug!("Checking tmux multiplexer availability");

    match TmuxMultiplexer::new() {
        Ok(multiplexer) => {
            if multiplexer.is_available() {
                debug!("tmux is available");
                // Get version from the multiplexer trait
                if let Some(version) = multiplexer.version() {
                    format!("available:{}", version)
                } else {
                    "available".to_string()
                }
            } else {
                debug!("tmux is not available");
                "not_available".to_string()
            }
        }
        Err(e) => {
            debug!(error = %e, "Failed to initialize tmux multiplexer");
            "failed_to_initialize".to_string()
        }
    }
}

/// Get Zellij health status using the Zellij multiplexer implementation
fn get_zellij_health_status() -> String {
    debug!("Checking Zellij multiplexer availability");

    if which::which("zellij").is_ok() {
        debug!("zellij is available");
        // Get version from the multiplexer trait
        if let Ok(mux) = ah_mux::ZellijMultiplexer::new() {
            if let Some(version) = mux.version() {
                format!("available:{}", version)
            } else {
                "available".to_string()
            }
        } else {
            "available".to_string()
        }
    } else {
        debug!("zellij is not available");
        "not_available".to_string()
    }
}

/// Get GNU Screen health status using the Screen multiplexer implementation
fn get_screen_health_status() -> String {
    debug!("Checking GNU Screen multiplexer availability");

    match ScreenMultiplexer::new() {
        Ok(mux) => {
            if mux.is_available() {
                debug!("GNU Screen is available");
                // Get version from the multiplexer trait
                if let Some(version) = mux.version() {
                    format!("available:{}", version)
                } else {
                    "available".to_string()
                }
            } else {
                debug!("GNU Screen is not available");
                "not_available".to_string()
            }
        }
        Err(e) => {
            debug!(error = %e, "Failed to initialize GNU Screen multiplexer");
            "failed_to_initialize".to_string()
        }
    }
}
