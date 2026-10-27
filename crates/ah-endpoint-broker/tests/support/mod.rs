// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session gate the broker tests share.
//!
//! Mock justification: [`RecordingGate`] stands in for the daemon's session
//! gate (token issuer, session rows, policy decision log, Approval Bus). It
//! accepts one fixed token, records audit events in memory and answers
//! approvals as each test programs it. The subject of these tests is the
//! protocol brokers and their policy; the daemon's gate is driven end to end,
//! with the real token issuer, session store, audit chain and Approval Bus,
//! by `crates/ah-rest-server/tests/endpoint_broker_daemon.rs`.

#![allow(dead_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_endpoint_broker::{
    ApprovalOutcome, ApprovalRequest, AuditEvent, AuditKind, GateRefusal, SessionGate,
};

/// The session's capability token (an invented value; the real one is a
/// signed JWT the daemon checks).
pub const TOKEN: &str = "fixture-session-token-sds10";

/// Programmable approval answers.
#[derive(Clone, Copy)]
pub enum Approver {
    Answer(ApprovalOutcome),
    /// Never answers; the gate's own timeout (as the daemon's) fails it.
    Silent,
}

pub struct RecordingGate {
    pub events: Mutex<Vec<AuditEvent>>,
    pub approvals: Mutex<Vec<ApprovalRequest>>,
    pub approver: Mutex<Approver>,
    pub first_use_calls: AtomicUsize,
    pub refuse_first_use: bool,
}

impl RecordingGate {
    pub fn new(approver: Approver) -> Arc<Self> {
        Self::with_first_use(approver, false)
    }

    pub fn with_first_use(approver: Approver, refuse_first_use: bool) -> Arc<Self> {
        Arc::new(Self {
            events: Mutex::new(Vec::new()),
            approvals: Mutex::new(Vec::new()),
            approver: Mutex::new(approver),
            first_use_calls: AtomicUsize::new(0),
            refuse_first_use,
        })
    }

    pub fn events(&self) -> Vec<AuditEvent> {
        self.events.lock().unwrap().clone()
    }

    pub fn operations(&self) -> Vec<AuditEvent> {
        self.events().into_iter().filter(|e| e.kind == AuditKind::Operation).collect()
    }

    pub fn approvals(&self) -> Vec<ApprovalRequest> {
        self.approvals.lock().unwrap().clone()
    }

    pub fn first_uses(&self) -> usize {
        self.first_use_calls.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl SessionGate for RecordingGate {
    async fn authenticate(&self, token: &str) -> Result<(), GateRefusal> {
        if token == TOKEN {
            Ok(())
        } else {
            Err(GateRefusal::new(
                "data-auth-required",
                "the session token is not valid",
            ))
        }
    }

    async fn first_use(&self) -> Result<(), GateRefusal> {
        self.first_use_calls.fetch_add(1, Ordering::SeqCst);
        if self.refuse_first_use {
            Err(GateRefusal::new(
                "disjoint-data-source-policy",
                "the session's account is outside the endpoint's allowed accounts",
            ))
        } else {
            Ok(())
        }
    }

    async fn audit(&self, event: &AuditEvent) -> Result<(), GateRefusal> {
        self.events.lock().unwrap().push(event.clone());
        Ok(())
    }

    async fn approve(&self, request: &ApprovalRequest) -> ApprovalOutcome {
        self.approvals.lock().unwrap().push(request.clone());
        let approver = *self.approver.lock().unwrap();
        match approver {
            Approver::Answer(outcome) => outcome,
            Approver::Silent => {
                // The daemon bounds every approval with a timeout; so does
                // this stand-in.
                tokio::time::sleep(Duration::from_millis(300)).await;
                ApprovalOutcome::TimedOut
            }
        }
    }
}

/// Whether `needle` occurs in `haystack`.
pub fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|window| window == needle)
}
