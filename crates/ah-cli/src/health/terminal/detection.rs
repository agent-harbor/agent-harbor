// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Terminal environment detection with version information

use crate::health::types::TerminalEnvironmentInfo;
use ah_mux::{ScreenMultiplexer, TmuxMultiplexer};

/// Get terminal environments with version information
pub fn get_terminal_environments_with_versions() -> Vec<TerminalEnvironmentInfo> {
    use ah_mux::detection::detect_terminal_environments;

    detect_terminal_environments()
        .iter()
        .map(|env| {
            let name = env.display_name().to_string();
            let version = get_terminal_version(env);
            TerminalEnvironmentInfo::new(name, version)
        })
        .collect()
}

/// Get version for a specific terminal environment using the multiplexer's version() method
fn get_terminal_version(env: &ah_mux::detection::TerminalEnvironment) -> Option<String> {
    use ah_mux::detection::TerminalEnvironment;
    use ah_mux_core::Multiplexer;

    match env {
        TerminalEnvironment::Tmux => {
            TmuxMultiplexer::new().ok().and_then(|mux| Multiplexer::version(&mux))
        }
        TerminalEnvironment::Zellij => {
            ah_mux::ZellijMultiplexer::new().ok().and_then(|mux| Multiplexer::version(&mux))
        }
        TerminalEnvironment::Screen => {
            ScreenMultiplexer::new().ok().and_then(|mux| Multiplexer::version(&mux))
        }
        TerminalEnvironment::Kitty => {
            let mux = ah_mux::KittyMultiplexer::default();
            Multiplexer::version(&mux)
        }
        TerminalEnvironment::Ghostty => ah_mux::GhosttyMultiplexer::new()
            .ok()
            .and_then(|mux| Multiplexer::version(&mux)),

        #[cfg(target_os = "linux")]
        TerminalEnvironment::Tilix => {
            ah_mux::TilixMultiplexer::new().ok().and_then(|mux| Multiplexer::version(&mux))
        }
        #[cfg(not(target_os = "linux"))]
        TerminalEnvironment::Tilix => None,

        TerminalEnvironment::WezTerm => ah_mux::WezTermMultiplexer::new()
            .ok()
            .and_then(|mux| Multiplexer::version(&mux)),
        TerminalEnvironment::Neovim => {
            ah_mux::NeovimMultiplexer::new().ok().and_then(|mux| Multiplexer::version(&mux))
        }
        TerminalEnvironment::Vim => {
            ah_mux::VimMultiplexer::new().ok().and_then(|mux| Multiplexer::version(&mux))
        }
        TerminalEnvironment::Emacs => {
            ah_mux::EmacsMultiplexer::new().ok().and_then(|mux| Multiplexer::version(&mux))
        }
        TerminalEnvironment::ITerm2 => {
            ah_mux::ITerm2Multiplexer::new().ok().and_then(|mux| Multiplexer::version(&mux))
        }
        TerminalEnvironment::WindowsTerminal => ah_mux::WindowsTerminalMultiplexer::new()
            .ok()
            .and_then(|mux| Multiplexer::version(&mux)),
    }
}
