// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test modules use eprintln! for skip messages which is standard practice.
#![allow(clippy::disallowed_methods)]

//! Tests for the multiplexer session lifecycle trait methods
//! (`prepare_session`, `attach_or_switch_session`, `install_runtime_bindings`).
//!
//! Uses `rstest` parameterization to test both tmux and Zellij implementations
//! against the same behavioral expectations where they overlap, with
//! backend-specific assertions where they diverge.

use ah_mux_core::{AttachOutcome, Multiplexer, SessionSetupOptions, SessionSetupResult};
use rstest::rstest;

/// Backend discriminator for parameterized tests.
#[derive(Debug, Clone, Copy)]
enum MuxBackend {
    Tmux,
    Zellij,
}

/// Create a multiplexer instance for the given backend.
///
/// Returns `None` if the backend is not available on this system.
fn create_multiplexer(backend: MuxBackend) -> Option<Box<dyn Multiplexer>> {
    match backend {
        MuxBackend::Tmux => {
            let mux = ah_mux::TmuxMultiplexer::default();
            if mux.is_available() {
                Some(Box::new(mux))
            } else {
                None
            }
        }
        MuxBackend::Zellij => match ah_mux::ZellijMultiplexer::new() {
            Ok(mux) if mux.is_available() => Some(Box::new(mux)),
            _ => None,
        },
    }
}

// ============================================================================
// prepare_session tests
// ============================================================================

/// `prepare_session` with default options must return a valid result for
/// all backends without errors.
#[rstest]
#[case::tmux(MuxBackend::Tmux)]
#[case::zellij(MuxBackend::Zellij)]
fn test_prepare_session_default_options(#[case] backend: MuxBackend) {
    let Some(mux) = create_multiplexer(backend) else {
        eprintln!("Skipping {backend:?}: not available");
        return;
    };

    let opts = SessionSetupOptions::default();
    let result = mux.prepare_session("test-session", &opts);
    assert!(
        result.is_ok(),
        "{backend:?} prepare_session failed: {result:?}"
    );
}

/// Tmux `prepare_session` must call `install_truecolor_pre_attach`, which
/// starts the tmux server and sets `terminal-features` entries. After
/// `prepare_session`, no temp guards or extra env should be needed (tmux
/// does pre-attach truecolor at the server level).
#[test]
fn test_prepare_session_tmux_truecolor() {
    let mux = ah_mux::TmuxMultiplexer::default();
    if !mux.is_available() {
        eprintln!("Skipping: tmux not available");
        return;
    }

    let opts = SessionSetupOptions::default();
    let result = mux.prepare_session("test-truecolor", &opts).unwrap();

    // tmux prepare_session doesn't generate temp files or extra env.
    assert!(
        result.temp_guards.is_empty(),
        "tmux prepare_session should not generate temp guards"
    );
    assert!(
        result.extra_env.is_empty(),
        "tmux prepare_session should not set extra env vars"
    );
}

/// Zellij `prepare_session` must generate a KDL config temp file and
/// return the path in `extra_env` under `AH_ZELLIJ_CONFIG`.
#[test]
fn test_prepare_session_zellij_config_generation() {
    let Ok(mux) = ah_mux::ZellijMultiplexer::new() else {
        eprintln!("Skipping: zellij not available");
        return;
    };
    if !mux.is_available() {
        eprintln!("Skipping: zellij not available");
        return;
    }

    let opts = SessionSetupOptions::default();
    let result = mux.prepare_session("test-zellij-config", &opts).unwrap();

    // Zellij should produce exactly one temp guard (the KDL config).
    assert_eq!(
        result.temp_guards.len(),
        1,
        "Zellij prepare_session should generate one temp config file"
    );

    // Should set AH_ZELLIJ_CONFIG in extra_env.
    let config_env = result.extra_env.iter().find(|(k, _)| k == "AH_ZELLIJ_CONFIG");
    assert!(
        config_env.is_some(),
        "Zellij prepare_session should set AH_ZELLIJ_CONFIG in extra_env"
    );

    // The config file should exist and contain the F1 GoToTab binding.
    let config_path = &config_env.unwrap().1;
    let config_content = std::fs::read_to_string(config_path).unwrap();
    assert!(
        config_content.contains("GoToTab 1"),
        "Zellij config should contain GoToTab 1 binding, got: {config_content}"
    );
    assert!(
        config_content.contains("F1"),
        "Zellij config should bind F1, got: {config_content}"
    );
}

// ============================================================================
// attach_or_switch_session tests
// ============================================================================

/// In test environments (no real TTY or no session), both backends should
/// handle `attach_or_switch_session` without panicking.
///
/// - Tmux: may return `Skipped` (no TTY) or `CommandFailed` (no session).
///   Both are acceptable in CI/test where there's no real tmux session.
/// - Zellij: always returns `NotApplicable` (handles attach inside `start_session`).
#[rstest]
#[case::tmux(MuxBackend::Tmux)]
#[case::zellij(MuxBackend::Zellij)]
fn test_attach_or_switch_session_no_tty(#[case] backend: MuxBackend) {
    let Some(mux) = create_multiplexer(backend) else {
        eprintln!("Skipping {backend:?}: not available");
        return;
    };

    let result = mux.attach_or_switch_session("test-session", "test-session:0");
    match backend {
        MuxBackend::Tmux => {
            // In test environments without a real tmux session, the method may:
            // - Return Ok(Skipped) if no TTY is available
            // - Return Err(CommandFailed) if the session doesn't exist
            // Both are acceptable; the important thing is it doesn't panic.
            match result {
                Ok(AttachOutcome::Skipped(_)) => {} // Expected: no TTY
                Ok(AttachOutcome::Attached) => {}   // Unexpected but valid
                Err(_) => {}                        // Expected: no session to attach to
                other => panic!("Unexpected tmux attach outcome: {other:?}"),
            }
        }
        MuxBackend::Zellij => {
            let outcome = result.expect("Zellij attach should not fail");
            assert_eq!(
                outcome,
                AttachOutcome::NotApplicable,
                "Zellij should always return NotApplicable"
            );
        }
    }
}

/// Zellij `attach_or_switch_session` must always return `NotApplicable`
/// regardless of arguments, because Zellij handles attach inside
/// `start_session`.
#[test]
fn test_attach_zellij_always_not_applicable() {
    let Ok(mux) = ah_mux::ZellijMultiplexer::new() else {
        eprintln!("Skipping: zellij not available");
        return;
    };
    if !mux.is_available() {
        eprintln!("Skipping: zellij not available");
        return;
    }

    let result = mux.attach_or_switch_session("any-session", "any-target").unwrap();
    assert_eq!(result, AttachOutcome::NotApplicable);
}

// ============================================================================
// install_runtime_bindings tests
// ============================================================================

/// `install_runtime_bindings` with no active multiplexer session should not
/// error. Both backends handle this gracefully:
/// - tmux: installs bindings via `run_tmux_command` (may fail if no session exists,
///   but should not panic)
/// - Zellij: returns Ok if `$ZELLIJ_SESSION_NAME` is not set
#[rstest]
#[case::tmux(MuxBackend::Tmux)]
#[case::zellij(MuxBackend::Zellij)]
fn test_install_runtime_bindings_no_session(#[case] backend: MuxBackend) {
    let Some(mux) = create_multiplexer(backend) else {
        eprintln!("Skipping {backend:?}: not available");
        return;
    };

    match backend {
        MuxBackend::Tmux => {
            // tmux install_runtime_bindings may fail because no session exists,
            // but it should not panic.
            let _ = mux.install_runtime_bindings("test-session", "test-session:0");
        }
        MuxBackend::Zellij => {
            // Zellij should succeed (no-op when $ZELLIJ_SESSION_NAME is not set).
            let result = mux.install_runtime_bindings("test-session", "test-session:0");
            assert!(
                result.is_ok(),
                "Zellij install_runtime_bindings should succeed without active session: {result:?}"
            );
        }
    }
}

// ============================================================================
// SessionSetupResult tests
// ============================================================================

/// `SessionSetupResult::default()` should have empty temp_guards and extra_env.
#[test]
fn test_session_setup_result_default() {
    let result = SessionSetupResult::default();
    assert!(result.temp_guards.is_empty());
    assert!(result.extra_env.is_empty());
}

/// `AttachOutcome` variants should be comparable.
#[test]
fn test_attach_outcome_equality() {
    assert_eq!(AttachOutcome::Attached, AttachOutcome::Attached);
    assert_eq!(AttachOutcome::NotApplicable, AttachOutcome::NotApplicable);
    assert_eq!(
        AttachOutcome::Skipped("msg".to_string()),
        AttachOutcome::Skipped("msg".to_string())
    );
    assert_ne!(AttachOutcome::Attached, AttachOutcome::NotApplicable);
}
