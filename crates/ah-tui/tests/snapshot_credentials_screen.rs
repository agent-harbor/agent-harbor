// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Acceptance test for the TUI Credentials screen (Credential-Automation
//! **M14**, TUI parity). Renders a realistic multi-account / multi-executor
//! fixture into a ratatui `TestBackend` and asserts the per-executor status
//! matrix, urgency coloring, and the three affordances (Refresh-now /
//! 2FA-enroll / reset recommendation). Also exercises the action paths and the
//! never-render-secret invariant.
//!
//! This mirrors the WebUI `CredentialsManager` (M13) and its viewmodel so the
//! two UIs present identical semantics.

use ah_tui::theme::Theme;
use ah_tui::view::credentials_view::render_credentials_screen;
use ah_tui::view_model::credentials_model::{
    CredentialHealthView, CredentialKind, CredentialsAction, CredentialsScreenModel,
    ExecutorHealthEntry, FactorView, RefreshUrgency, SECRET_FIELD_PATTERN,
};
use chrono::{DateTime, Duration, TimeZone, Utc};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Color;
use std::collections::HashMap;

const WIDTH: u16 = 100;
const HEIGHT: u16 = 44;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 15, 12, 0, 0).unwrap()
}

/// A realistic multi-account, multi-executor fixture:
/// - Claude rotating-token, two executors in different urgency states
///   (one re-login-soon, one reactively invalidated → reset recommended).
/// - Codex long-lived shared token, healthy.
/// - xAI static key, rotation due.
fn fixture() -> Vec<CredentialHealthView> {
    vec![
        CredentialHealthView {
            id: "cred-claude".into(),
            account: "work@anthropic".into(),
            agent: "claude".into(),
            kind: CredentialKind::RotatingToken,
            shared: false,
            executors: vec![
                ExecutorHealthEntry {
                    executor: Some("laptop".into()),
                    urgency: RefreshUrgency::ExpiryReLogin,
                    health: "healthy".into(),
                    expires_at: Some(now() + Duration::hours(2)),
                    last_refresh: Some(now() - Duration::minutes(30)),
                    mint_count: Some(4),
                    reactive_unauthorized: false,
                },
                ExecutorHealthEntry {
                    executor: Some("ci-runner".into()),
                    urgency: RefreshUrgency::ReactiveInvalidation,
                    health: "needs-attention".into(),
                    expires_at: Some(now() - Duration::hours(1)),
                    last_refresh: None,
                    mint_count: Some(1),
                    reactive_unauthorized: true,
                },
            ],
        },
        CredentialHealthView {
            id: "cred-codex".into(),
            account: "team@openai".into(),
            agent: "codex".into(),
            kind: CredentialKind::LongLivedIssuedToken,
            shared: true,
            executors: vec![ExecutorHealthEntry {
                executor: None,
                urgency: RefreshUrgency::None,
                health: "healthy".into(),
                expires_at: Some(now() + Duration::days(30)),
                last_refresh: Some(now() - Duration::days(2)),
                mint_count: Some(9),
                reactive_unauthorized: false,
            }],
        },
        CredentialHealthView {
            id: "cred-xai".into(),
            account: "ci@xai".into(),
            agent: "grok".into(),
            kind: CredentialKind::StaticKey,
            shared: true,
            executors: vec![ExecutorHealthEntry {
                executor: None,
                urgency: RefreshUrgency::RotationDue,
                health: "healthy".into(),
                expires_at: None,
                last_refresh: Some(now() - Duration::days(95)),
                mint_count: None,
                reactive_unauthorized: false,
            }],
        },
    ]
}

fn factors() -> HashMap<String, Vec<FactorView>> {
    let mut m = HashMap::new();
    m.insert(
        "cred-claude".to_string(),
        vec![FactorView {
            id: "factor-1".into(),
            kind: "totp".into(),
            autonomy: "prompt".into(),
            created_at: now() - Duration::days(10),
        }],
    );
    m
}

fn render(model: &CredentialsScreenModel) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    let area = ratatui::layout::Rect::new(0, 0, WIDTH, HEIGHT);
    terminal
        .draw(|f| render_credentials_screen(f, model, area, &Theme::default()))
        .expect("render");
    terminal.backend().buffer().clone()
}

fn buffer_text(buffer: &Buffer) -> String {
    let mut out = String::new();
    for y in 0..buffer.area.height {
        let mut line = String::new();
        for x in 0..buffer.area.width {
            line.push_str(buffer[(x, y)].symbol());
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// Collect the foreground colors used on cells whose line contains `needle`.
fn fg_colors_on_line_with(buffer: &Buffer, needle: &str) -> Vec<Color> {
    for y in 0..buffer.area.height {
        let mut line = String::new();
        for x in 0..buffer.area.width {
            line.push_str(buffer[(x, y)].symbol());
        }
        if line.contains(needle) {
            let mut colors = Vec::new();
            for x in 0..buffer.area.width {
                colors.push(buffer[(x, y)].fg);
            }
            return colors;
        }
    }
    Vec::new()
}

#[test]
fn test_tui_credentials_screen_renders_matrix() {
    let creds = fixture();
    let mut model = CredentialsScreenModel::from_health(&creds, factors(), now());
    let buffer = render(&model);
    let text = buffer_text(&buffer);

    // ---- Screen chrome + every account renders -------------------------------
    assert!(
        text.contains("Credentials"),
        "screen title missing:\n{text}"
    );
    assert!(
        text.contains("work@anthropic"),
        "claude account missing:\n{text}"
    );
    assert!(
        text.contains("team@openai"),
        "codex account missing:\n{text}"
    );
    assert!(text.contains("ci@xai"), "xai account missing:\n{text}");

    // ---- Per-executor matrix: column header + executor rows ------------------
    assert!(text.contains("EXECUTOR"), "matrix header missing");
    assert!(text.contains("URGENCY"));
    assert!(text.contains("HEALTH"));
    assert!(text.contains("EXPIRES"));
    assert!(text.contains("LAST REFRESH"));
    assert!(text.contains("laptop"), "laptop executor row missing");
    assert!(text.contains("ci-runner"), "ci-runner executor row missing");
    assert!(
        text.contains("Shared (fleet-wide)"),
        "shared lineage label missing:\n{text}"
    );

    // ---- Urgency labels (per-executor, reactive-first) -----------------------
    assert!(
        text.contains("Re-login soon"),
        "expiry-re-login urgency missing"
    );
    assert!(text.contains("Needs attention"), "reactive urgency missing");
    assert!(
        text.contains("Rotation due"),
        "rotation-due urgency missing"
    );
    assert!(text.contains("Healthy"), "healthy urgency missing");

    // ---- Expiry + last-refresh columns ---------------------------------------
    assert!(text.contains("in 2h"), "laptop expiry missing");
    assert!(text.contains("Expired"), "ci-runner expired marker missing");
    assert!(text.contains("30m ago"), "laptop last-refresh missing");
    assert!(text.contains("Never"), "never-refreshed marker missing");

    // ---- Reset recommendation (reactive fault) + Refresh-now affordance ------
    assert!(
        text.contains("Reset recommended"),
        "reset recommendation banner missing:\n{text}"
    );
    assert!(
        text.contains("Refresh now"),
        "refresh-now recommendation missing"
    );
    assert!(text.contains("Rotate"), "rotate recommendation missing");
    // Footer advertises the three key actions.
    assert!(
        text.contains("Refresh now") && text.contains("2FA enroll") && text.contains("Use reset")
    );

    // ---- Urgency coloring: the critical row carries the theme error color ----
    let theme = Theme::default();
    let critical_line_colors = fg_colors_on_line_with(&buffer, "Needs attention");
    assert!(
        critical_line_colors.contains(&theme.error),
        "critical urgency row not colored with theme.error"
    );
    let ok_line_colors = fg_colors_on_line_with(&buffer, "Rotation due");
    assert!(
        ok_line_colors.contains(&theme.primary),
        "info (rotation-due) urgency row not colored with theme.primary"
    );

    // ---- NEVER-RENDER-SECRET invariant ---------------------------------------
    // The render path structurally cannot carry a secret (the view-model types
    // have no token/cookie/seed field — see `SECRET_FIELD_PATTERN`). As a
    // belt-and-braces runtime guard, assert no obvious secret VALUE sentinel
    // ever reaches the buffer. (We deliberately do NOT scan for the words
    // "token"/"cookie" themselves, which legitimately appear in kind labels
    // like "Long-lived token" / "Browser session".)
    let secret_value_sentinels = [
        "sk-ant-",    // Anthropic key prefix
        "ghp_",       // GitHub PAT prefix
        "Bearer ",    // bearer header
        "eyJ",        // JWT prefix
        "sessionid=", // cookie assignment
        "BEGIN PRIVATE",
    ];
    for sentinel in secret_value_sentinels {
        assert!(
            !text.contains(sentinel),
            "rendered Credentials screen leaked a secret value sentinel: {sentinel}\n{text}"
        );
    }
    // `SECRET_FIELD_PATTERN` is the shared field-name denylist (WebUI parity);
    // reference it so it stays wired into the invariant documentation.
    assert!(SECRET_FIELD_PATTERN.contains(&"token"));

    // ---- Action paths: Refresh-now / 2FA enroll / reset ----------------------
    // Default selection: first credential (claude), first executor (laptop).
    assert_eq!(
        model.refresh_selected(),
        Some(CredentialsAction::Refresh {
            credential_id: "cred-claude".into(),
            executor: Some("laptop".into()),
        })
    );
    // Move to the reactive ci-runner lineage → reset becomes available.
    model.select_next_executor();
    assert_eq!(
        model.refresh_selected(),
        Some(CredentialsAction::Refresh {
            credential_id: "cred-claude".into(),
            executor: Some("ci-runner".into()),
        })
    );
    assert_eq!(
        model.reset_selected(),
        Some(CredentialsAction::Reset {
            credential_id: "cred-claude".into(),
        })
    );
    assert_eq!(
        model.enroll_factor_selected("totp", "prompt"),
        Some(CredentialsAction::EnrollFactor {
            credential_id: "cred-claude".into(),
            kind: "totp".into(),
            autonomy: "prompt".into(),
        })
    );

    // Navigate to the healthy shared Codex credential: refresh omits executor,
    // and no reset is recommended.
    model.select_next_credential();
    assert_eq!(
        model.refresh_selected(),
        Some(CredentialsAction::Refresh {
            credential_id: "cred-codex".into(),
            executor: None,
        })
    );
    assert_eq!(model.reset_selected(), None);

    // The xAI static key recommends a Rotate (not a refresh).
    model.select_next_credential();
    assert_eq!(
        model.rotate_selected(),
        Some(CredentialsAction::Rotate {
            credential_id: "cred-xai".into(),
        })
    );

    // 2FA factor metadata is available but never exposes a seed/secret.
    assert_eq!(
        CredentialsScreenModel::from_health(&creds, factors(), now())
            .factors_for("cred-claude")
            .len(),
        1
    );
}
