// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The wire shape of the inbox items the WebUI's inbox page renders
//! (`specs/WebUI-PRD.md` WINBOX-AREQ1..3, `specs/Inbox-Prioritization.md`
//! § Inbox Items, `specs/REST-Service/API.md` § Inbox).
//!
//! - **Three more kinds.** `security_approval` (a sudo or egress gate),
//!   `areq_approval` (an AREQ awaiting approval, FM-AREQ40) and
//!   `interactive_command` (a command handed to a person, AAH-AREQ5) are
//!   kinds of [`InboxItem`], each with its own block: `security`, `areq`,
//!   `command`.
//! - **What the cards need.** An item names the request it waits on
//!   (`requestId`), an ended turn's item carries the agent's last message
//!   (`lastMessage`), and an item the Manager acted on carries its
//!   disposition (`managerDisposition`, FM-AREQ55).
//!
//! Each item below is written as the WebUI's client types
//! (`js-libs/rest-client/src/types.ts`, `InboxItem`, `lastMessage`
//! included) spell it, read into the contract type, and written back
//! unchanged.
//!
//! # Mocks
//!
//! None: serde over the contract types.

use ah_rest_api_contract::{
    InboxAreqApproval, InboxCallVerdict, InboxInteractiveCommand, InboxItem, InboxItemKind,
    InboxManagerDisposition, InboxNote, InboxSecurityApproval, InboxSecurityGate,
    ManagerDispositionKind,
};
use serde_json::{Value, json};

/// An item of `kind` with the fields every item has, plus `extra`.
fn item(kind: &str, extra: Value) -> Value {
    let mut item = json!({
        "id": "s-1@1764800000000",
        "kind": kind,
        "session": { "id": "s-1", "agent": "Claude", "status": "running" },
        "priority": "normal",
        "effectivePriority": "normal",
        "position": 1,
        "explanation": "waiting since 12:00",
        "enteredAt": "2026-12-04T12:00:00Z",
        "blockingLive": false
    });
    for (key, value) in extra.as_object().expect("an object") {
        item[key] = value.clone();
    }
    item
}

/// Reads `wire` as an [`InboxItem`] and checks it writes back unchanged.
fn round_trip(wire: &Value) -> InboxItem {
    let read: InboxItem = serde_json::from_value(wire.clone())
        .unwrap_or_else(|error| panic!("the contract reads {wire}: {error}"));
    let written = serde_json::to_value(&read).expect("write");
    assert_eq!(&written, wire, "written back unchanged");
    read
}

#[test]
fn a_sudo_or_egress_gate_is_a_security_approval_item() {
    let wire = item(
        "security_approval",
        json!({
            "requestId": "7",
            "security": { "gate": "sudo", "requestId": 7, "summary": "sudo apt-get install -y jq" }
        }),
    );
    let read = round_trip(&wire);
    assert_eq!(read.kind, InboxItemKind::SecurityApproval);
    assert_eq!(read.request_id.as_deref(), Some("7"));
    assert_eq!(
        read.security,
        Some(InboxSecurityApproval {
            gate: InboxSecurityGate::Sudo,
            request_id: 7,
            summary: "sudo apt-get install -y jq".to_string(),
        })
    );

    let egress = item(
        "security_approval",
        json!({ "security": { "gate": "egress", "requestId": 3, "summary": "registry.npmjs.org" } }),
    );
    assert_eq!(
        round_trip(&egress).security.expect("security").gate,
        InboxSecurityGate::Egress
    );
}

#[test]
fn an_areq_awaiting_approval_is_an_areq_approval_item() {
    let wire = item(
        "areq_approval",
        json!({ "areq": { "key": "agent-harbor:FM-AREQ40", "title": "AREQs need a person's approval" } }),
    );
    let read = round_trip(&wire);
    assert_eq!(read.kind, InboxItemKind::AreqApproval);
    assert_eq!(
        read.areq,
        Some(InboxAreqApproval {
            key: "agent-harbor:FM-AREQ40".to_string(),
            title: "AREQs need a person's approval".to_string(),
        })
    );
}

#[test]
fn a_calls_verdict_to_confirm_is_a_call_verdict_item() {
    let mut wire = item(
        "call_verdict",
        json!({ "call": { "callId": "call-1", "n": 1, "title": "A force-push to dev" } }),
    );
    wire["id"] = json!("verdict:call-1");
    let read = round_trip(&wire);
    assert_eq!(read.kind, InboxItemKind::CallVerdict);
    assert_eq!(read.id, "verdict:call-1");
    assert_eq!(
        read.call,
        Some(InboxCallVerdict {
            call_id: "call-1".to_string(),
            n: 1,
            title: "A force-push to dev".to_string(),
        })
    );
}

/// An unreviewed rough note (`specs/REST-Service/API.md` § Inbox,
/// `unreviewed_note`): no session, its id `note:<note id>`, its `note` block,
/// and a `null` excerpt when transcription failed.
#[test]
fn an_unreviewed_note_is_an_item_without_a_session() {
    let mut wire = item(
        "unreviewed_note",
        json!({ "note": {
            "id": "0f8c2a4e-1111-4c3b-9d0e-2a1b3c4d5e6f",
            "capturedAt": "2026-12-07T10:00:00Z",
            "surface": "phone-app",
            "excerpt": null
        } }),
    );
    wire.as_object_mut().expect("an object").remove("session");
    wire["id"] = json!("note:0f8c2a4e-1111-4c3b-9d0e-2a1b3c4d5e6f");
    let read = round_trip(&wire);
    assert_eq!(read.kind, InboxItemKind::UnreviewedNote);
    assert!(read.session.is_none());
    assert_eq!(
        read.note,
        Some(InboxNote {
            id: "0f8c2a4e-1111-4c3b-9d0e-2a1b3c4d5e6f".to_string(),
            captured_at: "2026-12-07T10:00:00Z".parse().expect("time"),
            surface: "phone-app".to_string(),
            excerpt: None,
        })
    );
    // The excerpt is written as `null`, not left out: "null when
    // transcription failed".
    let written = serde_json::to_value(&read).expect("write");
    assert_eq!(written["note"]["excerpt"], Value::Null);
}

#[test]
fn a_command_handed_to_a_person_is_an_interactive_command_item() {
    let wire = item(
        "interactive_command",
        json!({
            "command": {
                "id": "cmd-18ee02943a5cd04b-d76",
                "commandLine": "gh auth login",
                "classification": "waiting_for_input",
                "reason": "It asks which account to use",
                "lastOutput": ["? What account do you want to log into?", "> GitHub.com"],
                "pty": "/api/v1/sessions/s-1/commands/cmd-18ee02943a5cd04b-d76/pty"
            }
        }),
    );
    let read = round_trip(&wire);
    assert_eq!(read.kind, InboxItemKind::InteractiveCommand);
    let command: InboxInteractiveCommand = read.command.expect("command");
    assert_eq!(command.command_line, "gh auth login");
    assert_eq!(command.last_output.len(), 2);
}

#[test]
fn an_ended_turn_carries_the_agent_s_last_message() {
    let wire = item(
        "ended_turn",
        json!({ "lastMessage": "Done: the branch is pushed." }),
    );
    let read = round_trip(&wire);
    assert_eq!(
        read.last_message.as_deref(),
        Some("Done: the branch is pushed.")
    );
}

#[test]
fn an_item_the_manager_acted_on_carries_its_disposition() {
    let wire = item(
        "blocked_question",
        json!({
            "question": "Which branch?",
            "requestId": "q-2",
            "managerDisposition": {
                "kind": "reframed",
                "at": "2026-12-04T12:01:00Z",
                "forkSessionId": "fork-1",
                "reason": "The agent's options leave out the one the spec requires",
                "specRefs": ["specs/Manager-Agent.md#fm-areq55"],
                "sources": ["session:s-1"],
                "reframedRequestId": "q-2r"
            }
        }),
    );
    let read = round_trip(&wire);
    let disposition: InboxManagerDisposition = read.manager_disposition.expect("disposition");
    assert_eq!(disposition.kind, ManagerDispositionKind::Reframed);
    assert_eq!(disposition.reframed_request_id.as_deref(), Some("q-2r"));

    // The other dispositions name no reframed request.
    for kind in ["answered", "passed_on", "proposed"] {
        let plain = item(
            "blocked_question",
            json!({
                "managerDisposition": {
                    "kind": kind,
                    "at": "2026-12-04T12:01:00Z",
                    "forkSessionId": "fork-1",
                    "reason": "r",
                    "specRefs": [],
                    "sources": []
                }
            }),
        );
        assert!(
            round_trip(&plain)
                .manager_disposition
                .expect(kind)
                .reframed_request_id
                .is_none()
        );
    }
}

#[test]
fn an_item_without_the_new_blocks_is_written_without_them() {
    let wire = item("ended_turn", json!({}));
    let read = round_trip(&wire);
    assert!(read.security.is_none() && read.areq.is_none() && read.command.is_none());
    assert!(read.call.is_none() && read.note.is_none());
    assert!(read.session.is_some());
    assert!(read.last_message.is_none() && read.manager_disposition.is_none());
}
