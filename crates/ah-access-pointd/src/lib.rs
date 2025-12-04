// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Access point facade for fleet inventory resolution.
//!
//! This crate stays intentionally small for milestone M1: it converts
//! configuration-defined follower entries into runtime-ready `FleetHost`
//! descriptors that the controllers can consume. Future milestones can extend
//! it with real networking and enrollment persistence without breaking the
//! thin CLI contract established here.

use ah_config_types::fleetctl::{FleetFollowers, FollowerConfig};
use ah_domain_types::{FleetHost, OperatingSystem, TransportMethod};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Snapshot of the fleet inventory exposed by the access point.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct FleetInventory {
    pub fleet: String,
    pub hosts: Vec<FleetHost>,
    pub generated_at: DateTime<Utc>,
}

/// Convert configuration entries into fleet hosts, applying defaults where the
/// configuration is intentionally terse.
pub fn hosts_from_followers(fleet: &str, followers: &[FleetFollowers]) -> Vec<FleetHost> {
    let mut hosts = Vec::new();
    if let Some(entry) = followers.iter().find(|f| f.fleet == fleet) {
        for f in &entry.followers {
            hosts.push(host_from_config(f));
        }
    }

    // Ensure we always return something deterministic for harness consumption.
    if hosts.is_empty() {
        hosts.push(FleetHost {
            name: format!("{fleet}-leader"),
            os: OperatingSystem::Linux,
            tags: vec![],
            transports: TransportMethod::preference_order(),
        });
    }

    hosts
}

fn host_from_config(cfg: &FollowerConfig) -> FleetHost {
    FleetHost {
        name: cfg.name.clone(),
        os: cfg.os.unwrap_or(OperatingSystem::Linux),
        tags: cfg.tags.clone(),
        transports: if cfg.transports.is_empty() {
            TransportMethod::preference_order()
        } else {
            cfg.transports.clone()
        },
    }
}

/// Build an inventory snapshot from configuration.
pub fn inventory_snapshot(fleet: &str, followers: &[FleetFollowers]) -> FleetInventory {
    FleetInventory {
        fleet: fleet.to_string(),
        hosts: hosts_from_followers(fleet, followers),
        generated_at: std::time::SystemTime::now().into(),
    }
}
