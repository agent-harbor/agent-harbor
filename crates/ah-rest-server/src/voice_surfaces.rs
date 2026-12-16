// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The user's surfaces and their capabilities (`specs/Voice-Channel.md`
//! § Surface capabilities; `specs/REST-Service/API.md`
//! `PUT`/`GET /api/v1/voice/surfaces`).
//!
//! Every client that rings, holds or shows a call declares a surface: when it
//! declares or corrects it (`PUT /voice/surfaces/{surfaceId}`), in every
//! response it gives to a ring, and when it subscribes to the ring stream
//! naming it (`?surface=<id>`, which refreshes when it was last seen). The hub
//! keeps each surface's latest declaration, field by field: a capability a
//! declaration leaves out keeps the value declared before, so a client that
//! names its surface by id and label alone loses nothing the user corrected.
//!
//! A surface is **online** while at least one page is subscribed to the ring
//! stream as it ([`SurfaceRegistry::open`]). The subscriptions are counted
//! apart from the declarations, so a page that subscribes before its surface
//! is declared still counts once it is, and a closed stream uncounts itself.
//!
//! The registry lives in memory, per tenant, as the rings do
//! ([`crate::voice_rings`]); a restarted hub learns each surface again from
//! its next declaration.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// The most surfaces kept per tenant; beyond it the one seen longest ago is
/// forgotten. A user has a handful.
pub const MAX_SURFACES: usize = 128;

/// What kind of client a surface is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceKind {
    Browser,
    App,
    Pwa,
    Endpoint,
}

/// The surface's screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceScreen {
    None,
    Small,
    Desktop,
    Large,
}

/// One of a surface's inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceInput {
    Keyboard,
    Pointer,
    Touch,
    Dpad,
    Voice,
}

/// A surface's capabilities as a declaration gives them: each one absent
/// when the declaration leaves it out.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SurfaceCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<SurfaceKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mic: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen: Option<SurfaceScreen>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs: Option<Vec<SurfaceInput>>,
    /// A device someone other than the user may operate (a shared room's
    /// endpoint, a TV).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared: Option<bool>,
}

impl SurfaceCapabilities {
    /// `self` with every capability `newer` gives replaced by it.
    fn merged(mut self, newer: SurfaceCapabilities) -> Self {
        self.kind = newer.kind.or(self.kind);
        self.mic = newer.mic.or(self.mic);
        self.speaker = newer.speaker.or(self.speaker);
        self.screen = newer.screen.or(self.screen);
        self.inputs = newer.inputs.or(self.inputs);
        self.shared = newer.shared.or(self.shared);
        self
    }
}

/// A surface as the hub keeps it (`GET /voice/surfaces`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KnownSurface {
    pub id: String,
    pub label: String,
    #[serde(flatten)]
    pub capabilities: SurfaceCapabilities,
    pub last_seen_at: DateTime<Utc>,
    /// A page is subscribed to the ring stream as this surface now
    /// (`specs/Voice-Channel.md` § Surface capabilities). Worked out when the
    /// surface is listed or declared; the kept copy's is never read.
    pub online: bool,
}

/// Every tenant's surfaces (module docs).
#[derive(Debug, Default)]
pub struct SurfaceRegistry {
    tenants: Mutex<HashMap<String, HashMap<String, KnownSurface>>>,
    /// The ring-stream subscriptions open, per tenant and surface id. Locked
    /// after `tenants` when both are held, never before.
    open: Mutex<HashMap<String, HashMap<String, usize>>>,
}

/// One ring-stream subscription counted for its surface
/// ([`SurfaceRegistry::open`]); dropping it uncounts it.
#[derive(Debug)]
pub struct OpenSubscription {
    registry: Arc<SurfaceRegistry>,
    tenant: String,
    id: String,
}

impl Drop for OpenSubscription {
    fn drop(&mut self) {
        self.registry.close(&self.tenant, &self.id);
    }
}

impl SurfaceRegistry {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, HashMap<String, KnownSurface>>> {
        // Every step under the lock leaves the map consistent.
        self.tenants.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_open(&self) -> std::sync::MutexGuard<'_, HashMap<String, HashMap<String, usize>>> {
        // Every step under the lock leaves the counts consistent.
        self.open.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Counts a ring-stream subscription as surface `id` until the returned
    /// guard drops, which is when the subscriber's stream ends.
    pub fn open(self: &Arc<Self>, tenant: &str, id: &str) -> OpenSubscription {
        *self
            .lock_open()
            .entry(tenant.to_string())
            .or_default()
            .entry(id.to_string())
            .or_insert(0) += 1;
        OpenSubscription {
            registry: Arc::clone(self),
            tenant: tenant.to_string(),
            id: id.to_string(),
        }
    }

    /// Uncounts one subscription as surface `id`, forgetting a count at zero.
    fn close(&self, tenant: &str, id: &str) {
        let mut open = self.lock_open();
        let Some(surfaces) = open.get_mut(tenant) else {
            return;
        };
        if let Some(count) = surfaces.get_mut(id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                surfaces.remove(id);
            }
        }
        if surfaces.is_empty() {
            open.remove(tenant);
        }
    }

    /// A page is subscribed to the ring stream as surface `id` now.
    fn is_online(&self, tenant: &str, id: &str) -> bool {
        self.lock_open().get(tenant).is_some_and(|surfaces| surfaces.contains_key(id))
    }

    /// Records a declaration of surface `id`: its label, and each capability
    /// it gives over the one declared before. Returns the surface as kept.
    pub fn declare(
        &self,
        tenant: &str,
        id: &str,
        label: &str,
        capabilities: SurfaceCapabilities,
        now: DateTime<Utc>,
    ) -> KnownSurface {
        let mut tenants = self.lock();
        let surfaces = tenants.entry(tenant.to_string()).or_default();
        let kept = match surfaces.remove(id) {
            Some(known) => KnownSurface {
                id: id.to_string(),
                label: label.to_string(),
                capabilities: known.capabilities.merged(capabilities),
                last_seen_at: now,
                online: false,
            },
            None => KnownSurface {
                id: id.to_string(),
                label: label.to_string(),
                capabilities,
                last_seen_at: now,
                online: false,
            },
        };
        while surfaces.len() >= MAX_SURFACES {
            let Some(oldest) = surfaces
                .values()
                .min_by(|a, b| a.last_seen_at.cmp(&b.last_seen_at).then(a.id.cmp(&b.id)))
                .map(|surface| surface.id.clone())
            else {
                break;
            };
            surfaces.remove(&oldest);
        }
        surfaces.insert(id.to_string(), kept.clone());
        drop(tenants);
        KnownSurface {
            online: self.is_online(tenant, id),
            ..kept
        }
    }

    /// Surface `id` was seen now (it subscribed to the ring stream naming
    /// itself). An unknown surface is not invented: it is declared first.
    pub fn seen(&self, tenant: &str, id: &str, now: DateTime<Utc>) -> bool {
        let mut tenants = self.lock();
        match tenants.get_mut(tenant).and_then(|surfaces| surfaces.get_mut(id)) {
            Some(surface) => {
                surface.last_seen_at = surface.last_seen_at.max(now);
                true
            }
            None => false,
        }
    }

    /// The tenant's surfaces, the one seen last first.
    pub fn list(&self, tenant: &str) -> Vec<KnownSurface> {
        let tenants = self.lock();
        let mut surfaces: Vec<KnownSurface> = tenants
            .get(tenant)
            .map(|surfaces| {
                surfaces
                    .values()
                    .map(|surface| KnownSurface {
                        online: self.is_online(tenant, &surface.id),
                        ..surface.clone()
                    })
                    .collect()
            })
            .unwrap_or_default();
        surfaces.sort_by(|a, b| b.last_seen_at.cmp(&a.last_seen_at).then(a.id.cmp(&b.id)));
        surfaces
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + secs, 0).expect("time")
    }

    #[test]
    fn tenants_see_only_their_surfaces() {
        let registry = SurfaceRegistry::default();
        registry.declare("org-a", "tv", "TV", SurfaceCapabilities::default(), at(0));
        assert_eq!(registry.list("org-a").len(), 1);
        assert!(registry.list("org-b").is_empty());
        assert!(
            !registry.seen("org-b", "tv", at(1)),
            "another tenant's surface is unknown"
        );
    }

    #[test]
    fn beyond_the_cap_the_surface_seen_longest_ago_is_forgotten() {
        let registry = SurfaceRegistry::default();
        for n in 0..MAX_SURFACES {
            registry.declare(
                "org",
                &format!("s{n}"),
                "s",
                SurfaceCapabilities::default(),
                at(n as i64),
            );
        }
        registry.declare(
            "org",
            "new",
            "new",
            SurfaceCapabilities::default(),
            at(10_000),
        );
        let listed = registry.list("org");
        assert_eq!(listed.len(), MAX_SURFACES);
        assert!(
            listed.iter().all(|surface| surface.id != "s0"),
            "s0 was seen longest ago"
        );
        assert_eq!(listed[0].id, "new", "the one seen last comes first");
    }

    #[test]
    fn a_surface_is_online_while_a_subscription_is_open() {
        let registry = Arc::new(SurfaceRegistry::default());
        let online = |registry: &SurfaceRegistry, id: &str| {
            registry
                .list("org")
                .into_iter()
                .find(|surface| surface.id == id)
                .map(|surface| surface.online)
                .expect("listed")
        };
        let early = registry.open("org", "tv");
        registry.declare("org", "tv", "TV", SurfaceCapabilities::default(), at(0));
        registry.declare("org", "desk", "Desk", SurfaceCapabilities::default(), at(1));
        assert!(
            online(&registry, "tv"),
            "a page subscribed before the surface was declared counts"
        );
        assert!(!online(&registry, "desk"), "no page is subscribed as desk");
        let second = registry.open("org", "tv");
        drop(early);
        assert!(online(&registry, "tv"), "one page is still subscribed");
        drop(second);
        assert!(!online(&registry, "tv"), "the last page closed");
        let _elsewhere = registry.open("org-b", "desk");
        assert!(
            !online(&registry, "desk"),
            "another tenant's page does not count"
        );
        let declared =
            registry.declare("org", "desk", "Desk", SurfaceCapabilities::default(), at(2));
        assert!(!declared.online, "a declaration reports it too");
    }

    #[test]
    fn a_surface_lists_its_capabilities_in_the_api_spelling() {
        let registry = SurfaceRegistry::default();
        let caps = SurfaceCapabilities {
            kind: Some(SurfaceKind::Pwa),
            screen: Some(SurfaceScreen::Small),
            inputs: Some(vec![SurfaceInput::Dpad]),
            ..SurfaceCapabilities::default()
        };
        let surface = registry.declare("org", "p", "Phone", caps, at(0));
        assert_eq!(
            serde_json::to_value(surface).expect("json"),
            serde_json::json!({
                "id": "p", "label": "Phone", "kind": "pwa", "screen": "small",
                "inputs": ["dpad"], "lastSeenAt": "2027-01-15T08:00:00Z", "online": false
            })
        );
    }
}
