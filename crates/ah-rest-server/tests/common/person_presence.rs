// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A stand-in for the operating system's confirmation of the person behind an
//! approval request's person credential (APR-AREQ6;
//! `ah_rest_server::person_credential`). It exists only in these tests: a test
//! builds the server state with it (`state.person_credentials`), and nothing
//! in a deployment's configuration can select it. The production service is
//! `ah_user_presence::person_presence()` (LocalAuthentication, Windows Hello,
//! polkit), which needs a person at the prompt.

#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ah_rest_server::person_credential::PersonCredentials;
use ah_rest_server::state::AppState;
use ah_user_presence::{Availability, PresenceError, PresenceOutcome, UserPresence};

/// A host whose operating-system prompt answers as the test says.
#[derive(Debug)]
pub struct ScriptedPresence {
    available: AtomicBool,
    /// The next answers; when they run out, `otherwise`.
    answers: Mutex<VecDeque<PresenceOutcome>>,
    otherwise: PresenceOutcome,
    prompts: AtomicUsize,
    reasons: Mutex<Vec<String>>,
}

impl ScriptedPresence {
    fn with(available: bool, otherwise: PresenceOutcome) -> Arc<Self> {
        Arc::new(Self {
            available: AtomicBool::new(available),
            answers: Mutex::new(VecDeque::new()),
            otherwise,
            prompts: AtomicUsize::new(0),
            reasons: Mutex::new(Vec::new()),
        })
    }

    /// The person confirms every prompt.
    pub fn confirming() -> Arc<Self> {
        Self::with(true, PresenceOutcome::Confirmed)
    }

    /// The person declines every prompt.
    pub fn declining() -> Arc<Self> {
        Self::with(
            true,
            PresenceOutcome::Declined("the person cancelled".into()),
        )
    }

    /// The host has no way to confirm the person.
    pub fn unavailable() -> Arc<Self> {
        Self::with(false, PresenceOutcome::Declined("unavailable".into()))
    }

    /// Make the host able, or no longer able, to confirm the person (the
    /// polkit action installed or removed, say).
    pub fn set_available(&self, available: bool) {
        self.available.store(available, Ordering::SeqCst);
    }

    /// Answer the next prompt with `outcome`.
    pub fn then(&self, outcome: PresenceOutcome) {
        self.answers.lock().unwrap().push_back(outcome);
    }

    /// How many prompts were shown.
    pub fn prompts(&self) -> usize {
        self.prompts.load(Ordering::SeqCst)
    }

    /// What each prompt said.
    pub fn reasons(&self) -> Vec<String> {
        self.reasons.lock().unwrap().clone()
    }

    /// The server's person credentials over this presence.
    pub fn credentials(self: &Arc<Self>) -> Arc<PersonCredentials> {
        Arc::new(PersonCredentials::new(self.clone()))
    }
}

#[async_trait::async_trait]
impl UserPresence for ScriptedPresence {
    fn availability(&self) -> Availability {
        if self.available.load(Ordering::SeqCst) {
            Availability::Available
        } else {
            Availability::Unavailable("no confirmation service in this test".into())
        }
    }

    async fn confirm(&self, reason: &str) -> Result<PresenceOutcome, PresenceError> {
        if !self.available.load(Ordering::SeqCst) {
            return Err(PresenceError::Unavailable(
                "no confirmation service in this test".into(),
            ));
        }
        self.prompts.fetch_add(1, Ordering::SeqCst);
        self.reasons.lock().unwrap().push(reason.to_string());
        Ok(self
            .answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| self.otherwise.clone()))
    }
}

/// Headers carrying a fresh UI credential of the person (the desktop app's
/// token, minted as the control socket mints it), for a handler a test calls
/// directly.
pub fn person_headers(state: &AppState) -> axum::http::HeaderMap {
    let token = state
        .ui_auth
        .mint(ah_rest_server::data_auth::UiCredentialKind::GuiToken)
        .expect("mint the person's UI token");
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::AUTHORIZATION,
        format!("AhUiToken {token}").parse().expect("header"),
    );
    headers
}
