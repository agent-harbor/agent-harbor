// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Lowest-layer verification for Session-Sharing **M2** (Manager-Marked and
//! Channel-Participant Attribution): the pure Manager relay-through rendering
//! (nested attribution) and the group ambient-buffer rendering (a run of
//! per-sender attributed lines). These are the host-side rendering seams the
//! Manager delivery path and the channel dispatcher wire in; here we exercise
//! them directly with no session machinery.
//!
//! @tag session-sharing
//! @tag multi-participant
//! @tag unit
//! @spec specs/Multi-Participant-Sessions.md

use ah_rest_api_contract::{
    GROUP_AMBIENT_BUFFER_HEADER, GroupBufferMessage, Participant, ParticipantKind,
    ParticipantOrigin, ParticipantTrust, render_group_ambient_buffer, render_manager_relay,
};

fn channel_sender(name: &str, channel: &str, trust: ParticipantTrust) -> Participant {
    Participant {
        participant_id: name.to_string(),
        kind: ParticipantKind::ChannelParticipant,
        display_name: name.to_string(),
        ah_user_id: None,
        trust,
        origin: ParticipantOrigin {
            channel: Some(channel.to_string()),
            platform_handle: Some(name.to_string()),
            peer_session_id: None,
            peer_host: None,
        },
    }
}

/// A Manager relay-through carries **nested attribution**: an outer
/// `[from: Manager, relaying <name> from <Channel>]` frame plus the upstream
/// sender's own attributed message (untrusted stays wrapped as data).
#[test]
fn manager_relay_renders_nested_attribution() {
    // Untrusted upstream (unbound channel user): the inner frame stays wrapped,
    // and the header, host text outside that frame, names the upstream only by
    // a host-assigned label, never by the display name it chose.
    let alice = channel_sender("Alice", "slack", ParticipantTrust::Untrusted);
    let rendered = render_manager_relay(&alice, "please bump the version to 2.0");

    assert!(
        rendered
            .starts_with("[from: Manager, relaying a participant who is not trusted from Slack]\n"),
        "outer Manager relay header with title-cased channel; got: {rendered:?}"
    );
    // Inner frame is the upstream's own (untrusted) attributed message.
    assert!(rendered.contains("<participant_message"));
    assert!(rendered.contains("trust=\"untrusted\""));
    assert!(rendered.contains("please bump the version to 2.0"));

    // A trusted upstream nests the lightweight header form instead.
    let dana = channel_sender("Dana", "matrix", ParticipantTrust::Trusted);
    let rendered = render_manager_relay(&dana, "ship it");
    assert!(rendered.starts_with("[from: Manager, relaying Dana from Matrix]"));
    assert!(rendered.contains("[from: Dana (channel)]"));
    assert!(rendered.contains("ship it"));
    assert!(!rendered.contains("untrusted"));
}

/// An upstream sender with no channel origin still relays by name (no
/// `from <Channel>` clause).
#[test]
fn manager_relay_without_channel_origin() {
    let mut sender = channel_sender("Sam", "slack", ParticipantTrust::Trusted);
    sender.origin.channel = None;
    let rendered = render_manager_relay(&sender, "hello");
    assert!(rendered.starts_with("[from: Manager, relaying Sam]"));
    assert!(!rendered.contains(" from "));
}

/// The group ambient buffer renders a run of per-sender attributed lines under
/// the buffer header — each message individually attributed, not an anonymous
/// block. (M2 verification: `e2e_group_buffer_rendered_with_per_sender_attribution`
/// exercises this at the dispatcher layer; this is the rendering unit.)
#[test]
fn group_ambient_buffer_renders_per_sender_lines() {
    let msgs = vec![
        GroupBufferMessage::new(
            channel_sender("alice", "telegram", ParticipantTrust::Trusted),
            "let's go with Postgres",
        ),
        GroupBufferMessage::new(
            channel_sender("bob", "telegram", ParticipantTrust::Untrusted),
            "agreed, Postgres",
        ),
        GroupBufferMessage::new(
            channel_sender("carol", "telegram", ParticipantTrust::Trusted),
            "and pin the version",
        ),
    ];
    let rendered = render_group_ambient_buffer(&msgs);

    assert!(rendered.starts_with(GROUP_AMBIENT_BUFFER_HEADER));
    // Each sender is individually attributed.
    assert!(rendered.contains("[from: alice (channel)]"));
    assert!(rendered.contains("[from: carol (channel)]"));
    assert!(rendered.contains("bob")); // bob is untrusted → wrapped with from="bob"
    // The header shows an example block; bob's real envelope follows it.
    let messages = &rendered[GROUP_AMBIENT_BUFFER_HEADER.len()..];
    assert!(messages.contains("<participant_message nonce=\""));
    assert!(messages.contains("from=\"bob\""));
    // All three bodies present, in order.
    let a = rendered.find("let's go with Postgres").expect("alice body");
    let b = rendered.find("agreed, Postgres").expect("bob body");
    let c = rendered.find("and pin the version").expect("carol body");
    assert!(a < b && b < c, "messages render in order");

    // Empty input renders nothing.
    assert_eq!(render_group_ambient_buffer(&[]), "");
}
