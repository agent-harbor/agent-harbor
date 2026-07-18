// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! X3 verification — `activity-feed` (COMMERCIAL): an activity item renders on the
//! commercial platform (host-ordered, sanitized of escape/control/script content)
//! and is ABSENT — never fetched, never loaded — on an OSS deployment
//! (Plugin-Framework.md §"Extension Points" — activity-feed, §"Targeting is
//! explicit", §"Trust and Security Model" — sanitization).
//!
//! The gating is proven **structurally on two fronts**:
//!   - a `work-activity` (commercial) plugin is dropped from the loaded set on OSS
//!     (`DeploymentTier::admit_plugins`), so it is never iterated; and
//!   - the feed builder short-circuits BEFORE the item producer runs on OSS, so the
//!     payload is never fetched (mirroring the WebUI `createResource(promptFeed…)`).
//!
//! Sanitization feeds real ANSI/control/script payloads and asserts neutralization.

use ah_plugin_protocol::activity::{ActivityLimits, build_activity_feed};
use ah_plugin_protocol::extensions::{DeploymentTier, ExtensionPoint, PluginTargets, Tier};
use ah_plugin_protocol::messages::{ActivityFrame, ActivityItem};
use serde_json::json;
use std::cell::Cell;

/// A payload laced with every hazard class: an ANSI CSI color, an OSC window-title
/// sequence, a raw BEL + NUL control byte, and a live `<script>`/`<img onerror>`.
const HOSTILE_TITLE: &str = "\x1b[31mperformed\x1b]0;pwn\x07 a\x00 <script>steal()</script> review";
const HOSTILE_BODY: &str = "<img src=x onerror=alert(document.cookie)>\x1b[2Jbody\x07";

fn hostile_item(sort_key: i64, ts: u64) -> ActivityItem {
    ActivityItem {
        id: Some(format!("act-{ts}")),
        kind: "review.performed".to_string(),
        sort_key,
        ts,
        title: HOSTILE_TITLE.to_string(),
        body: HOSTILE_BODY.to_string(),
        links: Vec::new(),
        frame: Some(ActivityFrame {
            web: Some("<b>\x1b[31mframe</b>".to_string()),
            tui: Some("\x1b[31mframe\x07".to_string()),
            extra: Default::default(),
        }),
        extra: Default::default(),
    }
}

#[test]
fn test_activity_feed_item_gated_and_sanitized() {
    // --- Tier facts. activity-feed is the only commercial extension point. ---
    assert_eq!(ExtensionPoint::ActivityFeed.tier(), Tier::Commercial);
    assert!(!DeploymentTier::oss().admits(ExtensionPoint::ActivityFeed));
    assert!(DeploymentTier::commercial().admits(ExtensionPoint::ActivityFeed));

    // A `work-activity` plugin targets the commercial feed → it IS a commercial
    // plugin. `repo-stats` (inbox only) is OSS.
    let work_activity = json!({ "contributes": { "activityFeed": [{ "id": "user-activity" }] } });
    let repo_stats = json!({ "contributes": { "inboxItems": [{ "id": "review-waiting" }] } });
    assert!(PluginTargets::from_manifest(&work_activity).is_commercial());
    assert!(!PluginTargets::from_manifest(&repo_stats).is_commercial());

    // --- STRUCTURAL LOAD GATING. On OSS, the commercial plugin is dropped from the
    // loaded set entirely, so nothing downstream ever iterates it. ---
    let plugins = vec![
        ("repo-stats", &repo_stats),
        ("work-activity", &work_activity),
    ];
    let oss_loaded = DeploymentTier::oss().admit_plugins(plugins.clone());
    assert_eq!(
        oss_loaded.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
        vec!["repo-stats"],
        "OSS must never load the commercial work-activity plugin"
    );
    let commercial_loaded = DeploymentTier::commercial().admit_plugins(plugins);
    assert_eq!(commercial_loaded.len(), 2);

    // --- FETCH GATING. On OSS the feed builder returns None WITHOUT invoking the
    // producer: the payload is never fetched, not fetched-then-hidden. ---
    let oss_fetched = Cell::new(false);
    let oss_feed = build_activity_feed(DeploymentTier::oss(), &ActivityLimits::default(), || {
        oss_fetched.set(true); // would flip only if the payload were fetched
        vec![(
            "work-activity:user-activity".to_string(),
            hostile_item(1, 10),
        )]
    });
    assert!(oss_feed.is_none(), "no activity feed exists on OSS");
    assert!(
        !oss_fetched.get(),
        "OSS must NEVER fetch/load the commercial activity payload"
    );

    // --- COMMERCIAL RENDER: host-ordered + sanitized. ---
    let feed = build_activity_feed(
        DeploymentTier::commercial(),
        &ActivityLimits::default(),
        || {
            // Deliberately out of order: sort_key 5 before 1. Host must reorder.
            vec![
                (
                    "work-activity:user-activity".to_string(),
                    hostile_item(5, 20),
                ),
                (
                    "work-activity:user-activity".to_string(),
                    hostile_item(1, 10),
                ),
            ]
        },
    )
    .expect("commercial deployment builds the feed");
    assert_eq!(feed.len(), 2);

    // HOST-OWNED ORDERING: the sort_key=1 item leads regardless of producer order.
    assert_eq!(feed.items()[0].id, "act-10");
    assert_eq!(feed.items()[1].id, "act-20");

    // SANITIZATION: every rendered field is neutralized of escape/control/script.
    for it in feed.items() {
        for field in [&it.title, &it.body] {
            assert!(!field.contains('\x1b'), "ANSI ESC survived: {field:?}");
            assert!(!field.contains('\x07'), "BEL survived: {field:?}");
            assert!(!field.contains('\x00'), "NUL survived: {field:?}");
            assert!(
                !field.contains("<script>"),
                "live <script> survived: {field:?}"
            );
            assert!(
                !field.contains('<') && !field.contains('>'),
                "live markup survived: {field:?}"
            );
        }
        // The human-meaningful text is preserved (sanitized, not deleted wholesale).
        assert!(it.title.contains("performed"));
        assert!(it.title.contains("review"));
        // Optional per-item frame is sanitized on BOTH surfaces too.
        let web = it.frame_web.as_deref().unwrap();
        let tui = it.frame_tui.as_deref().unwrap();
        assert!(!web.contains('\x1b') && !web.contains('<') && !web.contains('>'));
        assert!(!tui.contains('\x1b') && !tui.contains('\x07'));
    }
}
