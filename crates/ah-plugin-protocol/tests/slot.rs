// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! X3 verification — `slot`: a slot contribution renders in its host-managed
//! inline location within size limits on BOTH surfaces (web HTML + TUI ANSI)
//! (Plugin-Framework.md §"Extension Points" — slot).

use ah_plugin_protocol::extensions::{DeploymentTier, ExtensionPoint, Tier};
use ah_plugin_protocol::messages::{BoxSize, SlotFrameParams};
use ah_plugin_protocol::slot::{SlotLocation, place_slot};
use serde_json::Map;

fn slot_frame(location: &str, w: u16, h: u16, web: &str, tui: &str) -> SlotFrameParams {
    SlotFrameParams {
        contribution_id: "repo-stats:ci-badge".to_string(),
        location: location.to_string(),
        web: Some(web.to_string()),
        tui: Some(tui.to_string()),
        box_size: BoxSize::new(w, h),
        extra: Map::new(),
    }
}

#[test]
fn test_slot_contribution_renders_inline() {
    // slot is an OSS-tier surface: rendered on BOTH deployments.
    assert_eq!(ExtensionPoint::Slot.tier(), Tier::Oss);
    assert!(DeploymentTier::oss().admits(ExtensionPoint::Slot));
    assert!(DeploymentTier::commercial().admits(ExtensionPoint::Slot));

    // A task-card badge slot the plugin sizes within the location's limit, with
    // content for both surfaces.
    let placed = place_slot(&slot_frame("task-card-badge", 8, 1, "CI ok", "CI ok"))
        .expect("known location places");

    // Placed in the host-managed location, within its size limit, on both surfaces.
    assert_eq!(placed.location, SlotLocation::TaskCardBadge);
    assert!(
        placed.within_limit(),
        "slot content must fit its location box"
    );
    assert!(!placed.clamped, "an in-budget request is not clamped");
    assert_eq!(placed.web.as_deref(), Some("CI ok"));
    assert_eq!(placed.tui.as_deref(), Some("CI ok"));

    // HOST OWNS THE SIZE LIMIT. An oversized/hostile request is clamped to the
    // location max and its content is sanitized + width-truncated to fit — the
    // plugin can never disturb the surrounding inline layout.
    let oversized = place_slot(&slot_frame(
        "indicator",
        40,
        6,
        "\x1b[31mVERY LONG WEB\x07",
        "\x1b[31mVERY LONG TUI\x07",
    ))
    .expect("known location");
    assert!(oversized.clamped);
    assert_eq!(
        oversized.box_size,
        BoxSize::new(3, 1),
        "clamped to indicator max"
    );
    assert!(oversized.within_limit());
    // Sanitized: no escape/control bytes reach the surface.
    let web = oversized.web.as_deref().unwrap();
    let tui = oversized.tui.as_deref().unwrap();
    assert!(!web.contains('\x1b') && !web.contains('\x07'));
    assert!(!tui.contains('\x1b') && !tui.contains('\x07'));
    // Truncated to the 3-wide box (plus the ellipsis the truncator appends).
    assert!(web.starts_with("VER"));

    // Each of the three host-managed inline locations is placeable.
    for loc in ["status-bar", "task-card-badge", "indicator"] {
        let p = place_slot(&slot_frame(loc, 2, 1, "x", "x")).expect("placeable");
        assert!(p.within_limit());
        assert!(p.web.is_some() && p.tui.is_some());
    }

    // An unknown location is refused (the host owns the location catalog).
    assert!(place_slot(&slot_frame("floating-window", 3, 1, "x", "x")).is_none());
}
