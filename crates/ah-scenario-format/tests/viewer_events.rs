// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Read-Only Viewer (Session-Sharing **M4**) scenario-format parsing: the
//! `viewerAttach` / `viewerDetach` timeline events and the `assert.redacted`
//! assertion. These parse tests pin the wire surface the viewer harness drives
//! through the real read-only SSE / AHR-replay path and the server-side
//! content-redaction filter.
//!
//! @tag session-sharing
//! @tag scenario-format
//! @spec specs/Public/Scenario-Format.md

use ah_scenario_format::{Scenario, TimelineEvent, ViewerMode};

const SCENARIO: &str = r#"
name: read-only-viewer
participants:
  - id: owner
    kind: human
    displayName: Owner
  - id: guest
    kind: human
    displayName: Guest Viewer
timeline:
  - viewerAttach:
      as: guest
      mode: live
      via: share-1
      id: view-1
  - viewerAttach:
      as: guest
      mode: completed
      id: view-2
  - assert:
      redacted:
        as: guest
        notContains:
          - "AKIAIOSFODNN7EXAMPLE"
          - "ghp_secret"
        fields:
          - "env.AWS_SECRET_ACCESS_KEY"
  - viewerDetach:
      as: guest
      viewer: view-1
"#;

#[test]
fn parses_viewer_attach_detach_and_redacted_assertion() {
    let scenario: Scenario = serde_yaml::from_str(SCENARIO).expect("scenario parses");
    assert_eq!(scenario.participants.len(), 2);

    let mut attaches = Vec::new();
    let mut detaches = Vec::new();
    let mut redacted = None;
    for tagged in &scenario.timeline {
        match &tagged.event {
            TimelineEvent::ViewerAttach { viewer_attach } => attaches.push(viewer_attach.clone()),
            TimelineEvent::ViewerDetach { viewer_detach } => detaches.push(viewer_detach.clone()),
            TimelineEvent::Assert { assert } => {
                if let Some(r) = &assert.redacted {
                    redacted = Some(r.clone());
                }
            }
            _ => {}
        }
    }

    assert_eq!(attaches.len(), 2, "two viewerAttach events");
    let live = &attaches[0];
    assert_eq!(live.as_actor.as_deref(), Some("guest"));
    assert_eq!(live.mode, ViewerMode::Live);
    assert_eq!(live.via.as_deref(), Some("share-1"));
    assert_eq!(live.id.as_deref(), Some("view-1"));

    let completed = &attaches[1];
    assert_eq!(
        completed.mode,
        ViewerMode::Completed,
        "mode: completed parsed"
    );
    assert!(completed.via.is_none());

    assert_eq!(detaches.len(), 1, "one viewerDetach event");
    assert_eq!(detaches[0].as_actor.as_deref(), Some("guest"));
    assert_eq!(detaches[0].viewer.as_deref(), Some("view-1"));

    let redacted = redacted.expect("assert.redacted parsed");
    assert_eq!(redacted.as_actor.as_deref(), Some("guest"));
    assert_eq!(
        redacted.not_contains,
        vec!["AKIAIOSFODNN7EXAMPLE".to_string(), "ghp_secret".to_string()]
    );
    assert_eq!(
        redacted.fields,
        vec!["env.AWS_SECRET_ACCESS_KEY".to_string()]
    );
}

#[test]
fn viewer_mode_defaults_to_live() {
    // Omitting `mode` defaults to a live view.
    let yaml = r#"
name: viewer-default-mode
timeline:
  - viewerAttach:
      as: guest
"#;
    let scenario: Scenario = serde_yaml::from_str(yaml).expect("scenario parses");
    let attach = scenario.timeline.iter().find_map(|tagged| match &tagged.event {
        TimelineEvent::ViewerAttach { viewer_attach } => Some(viewer_attach.clone()),
        _ => None,
    });
    let attach = attach.expect("viewerAttach present");
    assert_eq!(attach.mode, ViewerMode::Live);
}
