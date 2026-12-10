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
    /// The client's last user input; `None` where it cannot tell (for
    /// ah-background, a session whose idle time the OS cannot report). An
    /// unknown input time is never counted as input.
    pub last_input_at: Option<DateTime<Utc>>,
    /// `None` where the client cannot tell.
    pub locked: Option<bool>,
    /// When the report stops holding.
    pub lease_until: DateTime<Utc>,
    /// The OS login session ah-background handed the client, when it is
    /// linked (A.12; spec § Whereabouts, "Lock and idle from ah-background").
    pub os_session_id: Option<String>,
    /// ah-background's own report (`surface: "background"`): never a screen;
    /// its lock and input apply to the clients of its session.
    pub background: bool,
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
    ///
    /// ah-background's reports are never screens. Each applies only to the
    /// clients reporting its `os_session_id`: its `locked: true` makes them
    /// locked whatever they report, and its `last_input_at` (input anywhere
    /// in that login session) counts as their input too. A client outside
    /// the session, such as a TUI over SSH, keeps its own signals.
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
        // Per OS login session, from ah-background: locked or not, and the
        // session's last input.
        let mut session_locked: HashMap<&str, bool> = HashMap::new();
        let mut session_input: HashMap<&str, DateTime<Utc>> = HashMap::new();
        for c in live.iter().filter(|c| c.background) {
            let Some(session) = c.os_session_id.as_deref() else {
                continue;
            };
            if c.locked == Some(true) {
                session_locked.insert(session, true);
            }
            // An unknown idle time (`None`) gives the session no input.
            if let Some(at) = c.last_input_at {
                let e = session_input.entry(session).or_insert(at);
                if at > *e {
                    *e = at;
                }
            }
        }
        // A client's input: the later of its own and its session's, where
        // either is known.
        let input_of = |c: &ClientAttention| {
            let session = c.os_session_id.as_deref().and_then(|s| session_input.get(s)).copied();
            c.last_input_at.into_iter().chain(session).max()
        };
        let locked_of = |c: &ClientAttention| {
            c.locked == Some(true)
                || c.os_session_id.as_deref().is_some_and(|s| session_locked.contains_key(s))
        };
        let live: Vec<&ClientAttention> = live.into_iter().filter(|c| !c.background).collect();
        // A device's last input is the latest among its live clients; a
        // locked report on any of them makes the device away.
        let mut device_input: HashMap<&str, DateTime<Utc>> = HashMap::new();
        let mut device_locked: HashMap<&str, bool> = HashMap::new();
        for c in &live {
            if let Some(input) = input_of(c) {
                let e = device_input.entry(c.device_id.as_str()).or_insert(input);
                if input > *e {
                    *e = input;
                }
            }
            if locked_of(c) {
                device_locked.insert(c.device_id.as_str(), true);
            }
        }
        let idle = chrono::Duration::from_std(idle_limit).unwrap_or(chrono::Duration::MAX);
        let mut out: Vec<ScreenTarget> = live
            .iter()
            .filter(|c| c.visible)
            .filter(|c| !device_locked.contains_key(c.device_id.as_str()))
            .filter(|c| device_input.get(c.device_id.as_str()).is_some_and(|t| now - *t <= idle))
            .filter_map(|c| {
                // The device has input (filtered above); a client without its
                // own takes the device's.
                let last_input_at =
                    input_of(c).or_else(|| device_input.get(c.device_id.as_str()).copied())?;
                Some(ScreenTarget {
                    client_id: c.client_id.clone(),
                    device_id: c.device_id.clone(),
                    last_input_at,
                })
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
            last_input_at: Some(now - chrono::Duration::seconds(input_secs_ago)),
            locked,
            lease_until: now + chrono::Duration::seconds(60),
            os_session_id: None,
            background: false,
        }
    }

    /// A client linked to an OS login session.
    fn linked(
        client: &str,
        device: &str,
        session: &str,
        input_secs_ago: i64,
        now: DateTime<Utc>,
    ) -> ClientAttention {
        ClientAttention {
            os_session_id: Some(session.to_string()),
            ..report(client, device, true, input_secs_ago, None, now)
        }
    }

    /// ah-background's report for a session.
    fn background(
        session: &str,
        locked: Option<bool>,
        idle_secs: i64,
        now: DateTime<Utc>,
    ) -> ClientAttention {
        ClientAttention {
            os_session_id: Some(session.to_string()),
            background: true,
            ..report(
                &format!("bg-{session}"),
                &format!("bg-device-{session}"),
                false,
                idle_secs,
                locked,
                now,
            )
        }
    }

    fn ids(targets: Vec<ScreenTarget>) -> Vec<String> {
        let mut v: Vec<String> = targets.into_iter().map(|t| t.client_id).collect();
        v.sort();
        v
    }

    #[test]
    fn a_background_lock_makes_only_its_sessions_clients_away() {
        let s = InMemoryScreens::new();
        let now = Utc::now();
        s.report("o", "u", linked("tab", "browser", "s1", 5, now));
        s.report("o", "u", report("tui-ssh", "tui", true, 5, None, now));
        s.report(
            "o",
            "u",
            linked("other-session-tab", "browser-2", "s2", 5, now),
        );
        s.report("o", "u", background("s1", Some(true), 5, now));
        assert_eq!(
            ids(s.present_at("o", "u", Duration::from_secs(120), now)),
            vec!["other-session-tab".to_string(), "tui-ssh".to_string()]
        );
        // Unknown (`null`) and unlocked lock nobody.
        s.report("o", "u", background("s1", None, 5, now));
        assert_eq!(
            ids(s.present_at("o", "u", Duration::from_secs(120), now)).len(),
            3
        );
    }

    #[test]
    fn a_background_report_with_unknown_idle_raises_no_input() {
        let s = InMemoryScreens::new();
        let now = Utc::now();
        s.report("o", "u", linked("tab", "browser", "s1", 600, now));
        s.report(
            "o",
            "u",
            ClientAttention {
                last_input_at: None,
                ..background("s1", Some(false), 0, now)
            },
        );
        assert!(s.present_at("o", "u", Duration::from_secs(120), now).is_empty());
        // A client that reports no input of its own is never at the screen.
        s.report(
            "o",
            "u",
            ClientAttention {
                last_input_at: None,
                ..report("blind", "d9", true, 0, None, now)
            },
        );
        assert!(s.present_at("o", "u", Duration::from_secs(120), now).is_empty());
    }

    #[test]
    fn input_anywhere_in_the_session_keeps_its_clients_present() {
        let s = InMemoryScreens::new();
        let now = Utc::now();
        s.report("o", "u", linked("tab", "browser", "s1", 600, now));
        s.report("o", "u", report("tui-ssh", "tui", true, 600, None, now));
        s.report("o", "u", background("s1", Some(false), 5, now));
        let present = s.present_at("o", "u", Duration::from_secs(120), now);
        assert_eq!(ids(present.clone()), vec!["tab".to_string()]);
        assert_eq!(
            present[0].last_input_at,
            now - chrono::Duration::seconds(5),
            "the session's input is the client's"
        );
        // The background report is never a screen, and an expired one applies to nobody.
        let expired = ClientAttention {
            lease_until: now - chrono::Duration::seconds(1),
            ..background("s1", Some(true), 5, now)
        };
        s.report("o", "u", expired);
        assert!(
            ids(s.present_at("o", "u", Duration::from_secs(700), now))
                .iter()
                .all(|c| !c.starts_with("bg-"))
        );
        assert_eq!(
            ids(s.present_at("o", "u", Duration::from_secs(700), now)).len(),
            2
        );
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
