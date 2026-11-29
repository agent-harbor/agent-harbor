// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `PresenceTracker`: where the user is now
//! (`specs/Notification-Routing.md` § Whereabouts).
//!
//! The tracker answers per user and organization. Its live input is the
//! client attention reports (UI-Broker § Client Attention Reports, built in
//! milestone A.10a), which [`InMemoryScreens`] holds; push devices come from
//! the store, and the chat channel the user last wrote from comes from
//! whatever owns `chat_user_bindings` (the rest server), through
//! [`ChannelPresence`].

use crate::store::NotificationStore;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

/// One client the user is at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenTarget {
    pub client_id: String,
    pub device_id: String,
    pub last_input_at: DateTime<Utc>,
}

/// Where the user is, as the presence-aware resolver asks it.
#[async_trait]
pub trait PresenceTracker: Send + Sync {
    /// Clients on devices the user is at now, most recent input first.
    async fn present_screens(
        &self,
        org_id: &str,
        user_id: &str,
        idle_limit: Duration,
    ) -> Vec<ScreenTarget>;
    /// Device ids with a live push subscription, most recently active first.
    async fn push_devices(&self, org_id: &str, user_id: &str) -> Vec<String>;
    /// The chat channel the user last wrote from (a channel type such as
    /// `telegram`), if any.
    async fn last_seen_channel(&self, org_id: &str, user_id: &str) -> Option<String>;
    /// The user's configured primary channel, if any.
    async fn primary_channel(&self, org_id: &str, user_id: &str) -> Option<String>;
}

/// The chat-channel half of presence, implemented by the owner of
/// `chat_user_bindings` (`specs/External-Conversation-Routing.md`).
#[async_trait]
pub trait ChannelPresence: Send + Sync {
    async fn last_seen_channel(&self, org_id: &str, user_id: &str) -> Option<String>;
    async fn primary_channel(&self, org_id: &str, user_id: &str) -> Option<String>;
}

/// One client's latest attention state, as its report gave it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientAttention {
    pub client_id: String,
    pub device_id: String,
    pub visible: bool,
    pub focused: bool,
    pub last_input_at: DateTime<Utc>,
    /// `None` where the client cannot tell.
    pub locked: Option<bool>,
    /// When the report stops holding.
    pub lease_until: DateTime<Utc>,
}

/// (org_id, user_id) → client_id → that client's latest attention.
type ScreenMap = HashMap<(String, String), HashMap<String, ClientAttention>>;

/// Live client state, kept in memory (spec § Whereabouts: after a restart
/// there are no present screens until clients re-report).
#[derive(Debug, Default, Clone)]
pub struct InMemoryScreens {
    inner: Arc<RwLock<ScreenMap>>,
}

impl InMemoryScreens {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record (or replace) a client's report.
    pub fn report(&self, org_id: &str, user_id: &str, attention: ClientAttention) {
        let mut map = self.inner.write().unwrap_or_else(|p| p.into_inner());
        map.entry((org_id.to_string(), user_id.to_string()))
            .or_default()
            .insert(attention.client_id.clone(), attention);
    }

    /// Forget a client (its `DELETE`, or the end of its lease).
    pub fn forget(&self, org_id: &str, user_id: &str, client_id: &str) {
        let mut map = self.inner.write().unwrap_or_else(|p| p.into_inner());
        if let Some(clients) = map.get_mut(&(org_id.to_string(), user_id.to_string())) {
            clients.remove(client_id);
        }
    }

    /// The clients the user is at, at `now`, most recent input first. A
    /// device is at the screen when one of its clients is visible, holds a
    /// live lease and is not known to be locked, and the device's most
    /// recent input is within `idle_limit`.
    pub fn present_at(
        &self,
        org_id: &str,
        user_id: &str,
        idle_limit: Duration,
        now: DateTime<Utc>,
    ) -> Vec<ScreenTarget> {
        let map = self.inner.read().unwrap_or_else(|p| p.into_inner());
        let Some(clients) = map.get(&(org_id.to_string(), user_id.to_string())) else {
            return Vec::new();
        };
        let live: Vec<&ClientAttention> =
            clients.values().filter(|c| c.lease_until > now).collect();
        // A device's last input is the latest among its live clients; a
        // locked report on any of them makes the device away.
        let mut device_input: HashMap<&str, DateTime<Utc>> = HashMap::new();
        let mut device_locked: HashMap<&str, bool> = HashMap::new();
        for c in &live {
            let e = device_input.entry(c.device_id.as_str()).or_insert(c.last_input_at);
            if c.last_input_at > *e {
                *e = c.last_input_at;
            }
            if c.locked == Some(true) {
                device_locked.insert(c.device_id.as_str(), true);
            }
        }
        let idle = chrono::Duration::from_std(idle_limit).unwrap_or(chrono::Duration::MAX);
        let mut out: Vec<ScreenTarget> = live
            .iter()
            .filter(|c| c.visible)
            .filter(|c| !device_locked.contains_key(c.device_id.as_str()))
            .filter(|c| device_input.get(c.device_id.as_str()).is_some_and(|t| now - *t <= idle))
            .map(|c| ScreenTarget {
                client_id: c.client_id.clone(),
                device_id: c.device_id.clone(),
                last_input_at: c.last_input_at,
            })
            .collect();
        out.sort_by(|a, b| {
            b.last_input_at.cmp(&a.last_input_at).then(a.client_id.cmp(&b.client_id))
        });
        out
    }
}

/// The hub's tracker: live screens in memory, push devices from the store,
/// chat channels from [`ChannelPresence`].
pub struct HubPresenceTracker {
    screens: InMemoryScreens,
    store: Arc<NotificationStore>,
    channels: Option<Arc<dyn ChannelPresence>>,
}

impl HubPresenceTracker {
    pub fn new(
        screens: InMemoryScreens,
        store: Arc<NotificationStore>,
        channels: Option<Arc<dyn ChannelPresence>>,
    ) -> Self {
        Self {
            screens,
            store,
            channels,
        }
    }

    /// The live-screen half, for the attention-report endpoint to feed.
    pub fn screens(&self) -> &InMemoryScreens {
        &self.screens
    }
}

#[async_trait]
impl PresenceTracker for HubPresenceTracker {
    async fn present_screens(
        &self,
        org_id: &str,
        user_id: &str,
        idle_limit: Duration,
    ) -> Vec<ScreenTarget> {
        self.screens.present_at(org_id, user_id, idle_limit, Utc::now())
    }

    async fn push_devices(&self, org_id: &str, user_id: &str) -> Vec<String> {
        let Ok(mut subs) = self.store.list_push_subscriptions(org_id, user_id).await else {
            return Vec::new();
        };
        // Most recently successful first; never-used ones after, newest first.
        subs.sort_by(|a, b| {
            b.last_success_at.cmp(&a.last_success_at).then(b.created_at.cmp(&a.created_at))
        });
        let mut devices: Vec<String> = Vec::new();
        for s in subs {
            if !devices.contains(&s.device_id) {
                devices.push(s.device_id);
            }
        }
        devices
    }

    async fn last_seen_channel(&self, org_id: &str, user_id: &str) -> Option<String> {
        self.channels.as_ref()?.last_seen_channel(org_id, user_id).await
    }

    async fn primary_channel(&self, org_id: &str, user_id: &str) -> Option<String> {
        self.channels.as_ref()?.primary_channel(org_id, user_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(
        client: &str,
        device: &str,
        visible: bool,
        input_secs_ago: i64,
        locked: Option<bool>,
        now: DateTime<Utc>,
    ) -> ClientAttention {
        ClientAttention {
            client_id: client.to_string(),
            device_id: device.to_string(),
            visible,
            focused: visible,
            last_input_at: now - chrono::Duration::seconds(input_secs_ago),
            locked,
            lease_until: now + chrono::Duration::seconds(60),
        }
    }

    #[test]
    fn a_visible_recent_client_is_present_and_ordering_is_by_last_input() {
        let s = InMemoryScreens::new();
        let now = Utc::now();
        s.report(
            "o",
            "u",
            report("tab-a", "laptop", true, 30, Some(false), now),
        );
        s.report("o", "u", report("tab-b", "desktop", true, 5, None, now));
        let present = s.present_at("o", "u", Duration::from_secs(120), now);
        assert_eq!(
            present.iter().map(|p| p.client_id.as_str()).collect::<Vec<_>>(),
            ["tab-b", "tab-a"]
        );
    }

    #[test]
    fn idle_locked_hidden_and_expired_clients_are_away() {
        let s = InMemoryScreens::new();
        let now = Utc::now();
        s.report("o", "u", report("idle", "d1", true, 600, None, now));
        s.report("o", "u", report("hidden", "d2", false, 1, None, now));
        s.report("o", "u", report("locked", "d3", true, 1, Some(true), now));
        let mut expired = report("expired", "d4", true, 1, None, now);
        expired.lease_until = now - chrono::Duration::seconds(1);
        s.report("o", "u", expired);
        assert!(s.present_at("o", "u", Duration::from_secs(120), now).is_empty());
    }

    #[test]
    fn a_hidden_client_with_recent_input_keeps_its_visible_sibling_present() {
        // Input on any client of a device counts for the device.
        let s = InMemoryScreens::new();
        let now = Utc::now();
        s.report(
            "o",
            "u",
            report("visible-tab", "laptop", true, 900, None, now),
        );
        s.report("o", "u", report("tui", "laptop", false, 3, None, now));
        let present = s.present_at("o", "u", Duration::from_secs(120), now);
        assert_eq!(present.len(), 1);
        assert_eq!(present[0].client_id, "visible-tab");
    }

    #[test]
    fn users_and_organizations_are_separate() {
        let s = InMemoryScreens::new();
        let now = Utc::now();
        s.report("o", "u", report("tab", "d", true, 1, None, now));
        assert!(s.present_at("o", "someone-else", Duration::from_secs(120), now).is_empty());
        assert!(s.present_at("other-org", "u", Duration::from_secs(120), now).is_empty());
        s.forget("o", "u", "tab");
        assert!(s.present_at("o", "u", Duration::from_secs(120), now).is_empty());
    }
}
