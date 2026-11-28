// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet scenarios (`specs/Scenario-Format.md` § Fleet scenarios, FES-M0;
//! FES-M1 of `milestones/2026-11-03-Front-End-Surfaces.milestones.org`).
//!
//! A fleet scenario describes several sessions, each with its own timeline in
//! the single-session format, and the fleet-level events around them, on one
//! clock in milliseconds from the start of playback. The mock server plays it
//! so a front-end's tests can watch a fleet appear, change and need input
//! without a real server or real agents.
//!
//! It is a file kind of its own, recognised by a top-level `sessions:` list
//! ([`is_fleet_scenario_document`]): every other scenario file keeps loading
//! as a [`crate::Scenario`], unchanged.

use std::collections::HashSet;
use std::path::Path;

use ah_domain_types::OriginFrontEnd;
use serde::{Deserialize, Serialize};
use serde_yaml::Value;

use crate::error::{Result, ScenarioError};
use crate::model::TaggedTimelineEvent;

/// One fleet scenario file.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FleetScenario {
    /// Equals the file's name without its extension.
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub sessions: Vec<FleetSession>,
    /// The fleet-level events, `[atMs, event]`, in any order; playback sorts
    /// them by time ([`FleetScenario::events_in_order`]).
    #[serde(default)]
    pub fleet: Vec<FleetEventEntry>,
}

/// One session of a fleet.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FleetSession {
    pub id: String,
    /// The front-end the session was started from
    /// (`specs/Session-Lifecycle.md` FES-AREQ10). Absent: `unknown`.
    #[serde(default)]
    pub origin_front_end: Option<OriginFrontEnd>,
    /// When the session appears, in ms of the fleet clock. Absent: it
    /// appears at its `sessionStarted` fleet event (a session started
    /// elsewhere).
    #[serde(default)]
    pub start_at_ms: Option<u64>,
    /// The agent the session lists, as the session list names it.
    #[serde(default)]
    pub agent: Option<String>,
    /// Registered as a direct session (another machine's), not created by
    /// the server.
    #[serde(default)]
    pub direct: bool,
    /// The session's own timeline, its times counted from when it appears.
    #[serde(default)]
    pub timeline: Vec<TaggedTimelineEvent>,
}

/// `[atMs, event]`. The event is written as a one-key map
/// (`{ statusChanged: {...} }`), which serde_yaml reads only through its
/// `singleton_map` adapter (it otherwise expects a `!statusChanged` tag).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetEventEntry(
    pub u64,
    #[serde(with = "serde_yaml::with::singleton_map")] pub FleetEvent,
);

impl FleetEventEntry {
    pub fn at_ms(&self) -> u64 {
        self.0
    }

    pub fn event(&self) -> &FleetEvent {
        &self.1
    }
}

/// A fleet-level event. Later milestones add their own kinds (initiative
/// progress, test-run events) without changing these.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum FleetEvent {
    /// A session started elsewhere appears (one listed with no `startAtMs`).
    SessionStarted { session: String },
    /// A session's status changes; `status` is spelled as the REST API
    /// spells it (`running`, `completed`, ...).
    StatusChanged { session: String, status: String },
    /// A session is deleted.
    SessionRemoved { session: String },
    /// An inbox item is added for a session.
    InboxItem {
        session: String,
        kind: String,
        text: String,
    },
    /// A session's open inbox item is answered.
    InboxItemAnswered { session: String },
}

impl FleetEvent {
    /// The session the event is about.
    pub fn session(&self) -> &str {
        match self {
            FleetEvent::SessionStarted { session }
            | FleetEvent::StatusChanged { session, .. }
            | FleetEvent::SessionRemoved { session }
            | FleetEvent::InboxItem { session, .. }
            | FleetEvent::InboxItemAnswered { session } => session,
        }
    }
}

/// Whether a parsed YAML document is a fleet scenario: a mapping with a
/// top-level `sessions:` list.
pub fn is_fleet_scenario_document(doc: &Value) -> bool {
    doc.as_mapping()
        .and_then(|map| map.get(Value::String("sessions".to_string())))
        .is_some_and(Value::is_sequence)
}

/// Whether the YAML file at `path` is a fleet scenario. A file that cannot be
/// read or parsed is not one (its own loader reports why).
pub fn is_fleet_scenario_file(path: impl AsRef<Path>) -> bool {
    std::fs::read_to_string(path.as_ref())
        .ok()
        .and_then(|text| serde_yaml::from_str::<Value>(&text).ok())
        .is_some_and(|doc| is_fleet_scenario_document(&doc))
}

impl FleetScenario {
    /// Load and validate the fleet scenario at `path`. Every error names the
    /// file, and the entry at fault.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path)?;
        let doc: Value = serde_yaml::from_str(&text)?;
        if !is_fleet_scenario_document(&doc) {
            return Err(invalid(
                path,
                "is not a fleet scenario: it has no `sessions:` list",
            ));
        }
        let scenario: FleetScenario = serde_yaml::from_str(&text)
            .map_err(|error| invalid(path, &format!("does not parse: {error}")))?;
        scenario.validate(path)?;
        Ok(scenario)
    }

    /// The rules `specs/Scenario-Format.md` § Fleet scenarios states: the
    /// name matches the file, session ids are unique, every fleet event names
    /// a listed session and comes no earlier than it appears, a session
    /// without `startAtMs` has exactly one `sessionStarted`, and a direct
    /// session names its front-end.
    pub fn validate(&self, path: &Path) -> Result<()> {
        if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
            if self.name != stem {
                return Err(invalid(
                    path,
                    &format!("name {:?} must equal the file name {stem:?}", self.name),
                ));
            }
        }
        if self.sessions.is_empty() {
            return Err(invalid(path, "lists no sessions"));
        }
        let mut ids = HashSet::new();
        for session in &self.sessions {
            if session.id.trim().is_empty() {
                return Err(invalid(path, "has a session without an id"));
            }
            if !ids.insert(session.id.as_str()) {
                return Err(invalid(
                    path,
                    &format!("lists session {:?} twice", session.id),
                ));
            }
            if session.direct && session.origin_front_end.is_none() {
                return Err(invalid(
                    path,
                    &format!(
                        "session {:?} is direct but names no originFrontEnd",
                        session.id
                    ),
                ));
            }
        }
        for session in &self.sessions {
            let started: Vec<u64> = self
                .fleet
                .iter()
                .filter(|entry| {
                    matches!(entry.event(), FleetEvent::SessionStarted { session: s } if *s == session.id)
                })
                .map(FleetEventEntry::at_ms)
                .collect();
            match (session.start_at_ms, started.as_slice()) {
                (Some(_), []) | (None, [_]) => {}
                (Some(_), [_, ..]) => {
                    return Err(invalid(
                        path,
                        &format!(
                            "session {:?} has a startAtMs and a sessionStarted event",
                            session.id
                        ),
                    ));
                }
                (None, []) => {
                    return Err(invalid(
                        path,
                        &format!(
                            "session {:?} has neither a startAtMs nor a sessionStarted event",
                            session.id
                        ),
                    ));
                }
                (None, [_, _, ..]) => {
                    return Err(invalid(
                        path,
                        &format!(
                            "session {:?} has more than one sessionStarted event",
                            session.id
                        ),
                    ));
                }
            }
        }
        for (index, entry) in self.fleet.iter().enumerate() {
            let id = entry.event().session();
            let Some(start) = self.appears_at_ms(id) else {
                return Err(invalid(
                    path,
                    &format!("fleet event {index} names unknown session {id:?}"),
                ));
            };
            if entry.at_ms() < start {
                return Err(invalid(
                    path,
                    &format!(
                        "fleet event {index} at {} ms comes before session {id:?} starts at {start} ms",
                        entry.at_ms()
                    ),
                ));
            }
        }
        Ok(())
    }

    /// When session `id` appears on the fleet clock: its `startAtMs`, else
    /// its `sessionStarted` event's time; `None` for an unknown session.
    pub fn appears_at_ms(&self, id: &str) -> Option<u64> {
        let session = self.sessions.iter().find(|session| session.id == id)?;
        session.start_at_ms.or_else(|| {
            self.fleet.iter().find_map(|entry| match entry.event() {
                FleetEvent::SessionStarted { session } if session == id => Some(entry.at_ms()),
                _ => None,
            })
        })
    }

    /// The sessions in the order they appear (by time, then as listed), with
    /// the time each appears.
    pub fn sessions_in_order(&self) -> Vec<(u64, &FleetSession)> {
        let mut sessions: Vec<(u64, &FleetSession)> = self
            .sessions
            .iter()
            .filter_map(|session| Some((self.appears_at_ms(&session.id)?, session)))
            .collect();
        sessions.sort_by_key(|(at, _)| *at);
        sessions
    }

    /// The fleet events in time order (stable for equal times).
    pub fn events_in_order(&self) -> Vec<&FleetEventEntry> {
        let mut events: Vec<&FleetEventEntry> = self.fleet.iter().collect();
        events.sort_by_key(|entry| entry.at_ms());
        events
    }
}

fn invalid(path: &Path, what: &str) -> ScenarioError {
    ScenarioError::Validation(format!("fleet scenario {}: {what}", path.display()))
}
