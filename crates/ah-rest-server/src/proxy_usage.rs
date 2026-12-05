// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How the hub forwards the remote proxy's usage records
//! (`specs/LLM-Request-Capture.md` LRC-AREQ1, "remote proxy";
//! `specs/REST-Service/API.md` `POST /api/v1/llm-proxy/usage`).
//!
//! In remote mode only the proxy host holds the plaintext of a session's
//! requests. The proxy posts one usage record per request (no body) with its
//! service token. [`ProxyUsageBus`] keeps the records per organization and
//! Agent Harbor session, and the session's event stream
//! (`GET /api/v1/sessions/{id}/events`) carries them as `llm_usage` events.
//! The device's recorder reads them there.
//!
//! **Ownership.** Every item names the device proxy token its capture session
//! is bound to (`token_sha256`), which the proxy authenticated. The posting
//! handler resolves that token to the user who issued it, and the device it
//! was issued for ([`UsageOwner`]). For a session the hub holds a row for,
//! the handler accepts items only from the session's launcher on record (the
//! creator of its task). For a session with no row, the first item binds the
//! session to its owner. Either way, an item that names another owner is not
//! attached, so no other user's device can write into the session's records.
//! A session with no row is served only to the user it is bound to
//! ([`UsageOwner::may_read`]). A session with a row is served under that
//! row's ordinary ownership rules, and only when its binding is its
//! launcher's.
//!
//! **Bounds.** Each record is size-checked ([`validate`]), and a record with
//! no request id is refused (readers could not count it once). Each session
//! keeps a bounded backlog. Each owner keeps a bounded number of sessions and
//! bytes in each organization, and an owner over its quota drops its own least
//! recently used session: one user's traffic never evicts or replaces another
//! user's binding. A binding lasts until its owner has posted nothing for
//! [`SESSION_IDLE_TTL`]. An organization, its live channel's buffer included,
//! and the store as a whole have byte caps past which new items are refused
//! rather than evicting anyone.
//!
//! **Re-posts.** A record whose request id the session's backlog already
//! holds is the same request posted again: a proxy re-posting a batch it got
//! no answer for, whether or not the hub took that batch. It is taken
//! ([`Accepted::Duplicate`], which the proxy is told as accepted) but not
//! queued or sent again, so a retried post never duplicates a record
//! (LRC-AREQ1: records are de-duplicated by provider request id). A record
//! already dropped off the backlog's front is no longer known; readers still
//! count each request id once.
//!
//! **Delivery.** Each organization has its own live channel, so one
//! organization's traffic cannot make another's subscribers fall behind. A
//! subscriber that does fall behind, or that opens a session whose backlog
//! was cut, is sent a gap marker (`source: gap`, which marks its figures
//! partial). After falling behind it is also sent the session's backlog
//! again, so it loses only what the backlog no longer holds. Readers count
//! each request once by its request id (`ah_llm_cost::live_usage::UsageLedger`).
//!
//! **Restarts.** The bus holds records in memory only. They are not the
//! session's durable record: the device writes every record it receives to
//! the session's recording, which its daemon uploads. The bindings are
//! stored in the hub's database too (`ah_local_db::ProxyUsageBindingStore`;
//! LRC-AREQ1, "A binding outlasts a hub restart"), because the proxy
//! announces a capture session only once: a restarted hub that forgot them
//! refused every idle session's stream until its agent's next request. The
//! bus marks a session's row pending when its binding is made, changes owner
//! or capture session, is refreshed past [`BINDING_STORE_REFRESH`], or leaves
//! the bus (expiry, its owner's quota, a takeover). One writer per bus
//! ([`run_binding_writer`]) brings each pending row in line with the bus as it
//! is when the row is written: it writes the current binding, or deletes the
//! row of a session that is no longer bound. Writes are serial and always
//! carry the bus's current state, so no write can overwrite a newer one, and
//! the posting handler never waits for the database. [`reload_stored_bindings`]
//! replays the rows of the past day into a new bus when the server starts.

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{BuildHasher as _, RandomState};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use ah_local_db::{ProxyUsageBinding, ProxyUsageBindingStore};

use ah_rest_api_contract::{
    LLM_USAGE_RAW_USAGE_BYTES_MAX, LLM_USAGE_RECORD_BYTES_MAX, LLM_USAGE_SOURCE_GAP,
    LLM_USAGE_TEXT_MAX, LLM_USAGE_WINDOW_HEADERS_BYTES_MAX, LLM_USAGE_WINDOW_HEADERS_MAX,
    LlmProxyUsageItem, SessionEvent, SessionLlmUsageEvent,
};
use futures::StreamExt;
use tokio::sync::broadcast;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::wrappers::errors::BroadcastStreamRecvError;

/// The most records a session's backlog keeps; older ones are dropped, and
/// the backlog marked cut.
pub const SESSION_BACKLOG_MAX: usize = 4096;
/// The most bytes a session's backlog keeps.
pub const SESSION_BYTES_MAX: usize = 4 * 1024 * 1024;
/// The most sessions one owner (a user, or a device for tokens issued without
/// a user) keeps bound in one organization. Past it the owner's own least
/// recently used session goes; no other owner's binding is ever evicted.
pub const OWNER_SESSIONS_MAX: usize = 1024;
/// The most bytes one owner keeps in one organization; past it the owner's
/// own other sessions go first.
pub const OWNER_BYTES_MAX: usize = 16 * 1024 * 1024;
/// The most bytes one organization keeps, its live channel's buffer included.
/// Past it the organization's new items are refused (no one else's records
/// are evicted).
pub const ORG_BYTES_MAX: usize = 64 * 1024 * 1024;
/// The most organizations the bus keeps at once.
pub const ORGS_MAX: usize = 4096;
/// The most bytes the bus keeps in all. Past it new items are refused: no
/// organization's records are evicted to make room for another's.
pub const TOTAL_BYTES_MAX: usize = 512 * 1024 * 1024;
/// How long a session's binding and records are kept after its owner's last
/// item. Only the owner's items refresh it: neither readers nor anyone
/// else's posts do.
pub const SESSION_IDLE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// How often a binding's stored time of its owner's last item is refreshed
/// while the owner keeps posting. A binding reloaded after a restart can
/// therefore expire up to this much early. A new binding, a new owner and a
/// new capture session are written at once.
pub const BINDING_STORE_REFRESH: Duration = Duration::from_secs(10 * 60);
/// Each organization's live channel capacity. A subscriber that falls this
/// far behind is sent a gap marker and the session's backlog again. The
/// channel holds a copy of each of its last `LIVE_CAPACITY` records, which
/// the organization's and the bus's byte bounds count.
const LIVE_CAPACITY: usize = 256;
/// The longest session, capture session or device id accepted.
const MAX_ID_LEN: usize = 256;
/// What a session's entry costs besides its records' bytes.
const SESSION_OVERHEAD_BYTES: usize = 512;

/// Who a session's records belong to: the user who issued the device proxy
/// token its capture session is bound to, and that token's device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageOwner {
    /// The issuing user; `None` for a token issued without a user (the
    /// single-user owner key).
    pub user_id: Option<String>,
    /// The token's device.
    pub device_id: String,
}

impl UsageOwner {
    /// The owner's identity: the user, or, for a token issued without a
    /// user, the device. Two items of the same key may attach to the same
    /// session, and the key's quotas are its own.
    fn key(&self) -> String {
        match &self.user_id {
            Some(user) => format!("user:{user}"),
            None => format!("device:{}", self.device_id),
        }
    }

    /// Whether an item of `other` may attach to a session bound to `self`:
    /// the same user, or, for tokens issued without a user, the same device.
    fn same_owner(&self, other: &UsageOwner) -> bool {
        self.key() == other.key()
    }

    /// Whether a caller authenticated as `user_id` may read the records of a
    /// session the hub holds no row for: only the user the session is bound
    /// to. A session bound without a user is the single-user owner's, whose
    /// requests carry no user either.
    pub fn may_read(&self, user_id: Option<&str>) -> bool {
        self.user_id.as_deref() == user_id
    }
}

/// What [`ProxyUsageBus::accept`] did with an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Accepted {
    /// Attached to the session (and its record, if any, sent to subscribers).
    Attached,
    /// The session is bound to another owner: not attached.
    OtherOwner,
    /// The bus is at its total bound: not attached.
    NoRoom,
    /// The session already holds a record of the item's request id: the item
    /// is a re-post, taken without being queued or sent again.
    Duplicate,
}

/// Why an item was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UsageItemError {
    /// An id is empty, too long, or holds a control character.
    #[error("{0} must be 1-256 printable characters")]
    BadId(&'static str),
    /// The token digest is not 64 lowercase hexadecimal characters.
    #[error("token_sha256 must be 64 lowercase hexadecimal characters")]
    BadTokenDigest,
    /// The record names another session than the item.
    #[error("the record's session_id differs from ah_session_id")]
    SessionMismatch,
    /// A field of the record is over its bound.
    #[error("the record's {0} is over its bound")]
    Oversized(&'static str),
    /// The record carries no request id: readers could not count it once.
    #[error("the record's requestId must not be empty")]
    EmptyRequestId,
    /// The record's window headers are not a JSON object of strings.
    #[error("the record's windowHeaders must be a JSON object of strings")]
    BadWindowHeaders,
}

fn valid_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_ID_LEN && !value.chars().any(char::is_control)
}

fn check_len(value: &[u8], field: &'static str) -> Result<(), UsageItemError> {
    if value.len() > LLM_USAGE_TEXT_MAX {
        return Err(UsageItemError::Oversized(field));
    }
    Ok(())
}

/// The record of `item` as the hub holds and forwards it: with the item's
/// number and the capture session that scopes it, so a reader tells a lost
/// record from one that never existed; the hub keeps nothing else for them
/// (LRC-AREQ1, "Record numbers"). Whatever number a proxy put in the record
/// itself is replaced by the item's; an item without one (a proxy that
/// predates them) gives a record without one. `None` for an opening notice.
/// Takes the record out of `item`.
fn forwarded_record(item: &mut LlmProxyUsageItem) -> Option<SessionLlmUsageEvent> {
    item.record.take().map(|mut record| {
        record.number = item.seq.map(|seq| {
            Box::new(ah_rest_api_contract::UsageRecordNumber {
                capture_session_id: item.capture_session_id.clone().into_bytes(),
                seq,
            })
        });
        record
    })
}

/// The record of `item` as the hub stores and forwards it
/// ([`forwarded_record`], from a copy), with the row's keys: `None` for a
/// notice (an item without a record), which is never a usage row.
pub fn stored_record(
    org_id: &str,
    owner: &UsageOwner,
    item: &LlmProxyUsageItem,
    written_at_ms: i64,
) -> Option<ah_local_db::StoredUsageRecord> {
    let record = forwarded_record(&mut item.clone())?;
    Some(ah_local_db::StoredUsageRecord {
        org_id: org_id.to_string(),
        ah_session_id: item.ah_session_id.clone(),
        request_id: String::from_utf8_lossy(&record.request_id).into_owned(),
        seq: item.seq.and_then(|seq| i64::try_from(seq).ok()),
        capture_session_id: item.capture_session_id.clone(),
        user_id: owner.user_id.clone(),
        device_id: owner.device_id.clone(),
        record_json: serde_json::to_string(&record).ok()?,
        written_at_ms,
    })
}

/// The pool a session's stored usage records are read from: the read pool,
/// when the hub stores them (`llm-proxy.persist-usage`, LRC-AREQ7), else
/// `None`.
pub fn stored_usage_pool(state: &crate::state::AppState) -> Option<sqlx::AnyPool> {
    state.config.llm_proxy_persist_usage.then(|| state.db.read_pool().clone())
}

/// Unix milliseconds now, the time a stored record is written at.
pub fn now_wall_ms() -> i64 {
    wall_ms()
}

/// The bytes a record takes in its JSON form (what the bus accounts).
fn record_bytes(record: &SessionLlmUsageEvent) -> usize {
    serde_json::to_vec(record).map(|bytes| bytes.len()).unwrap_or(usize::MAX)
}

/// Check one item: its ids are present, bounded and printable, its token
/// digest well formed, and its record (when it has one) names no other
/// session and keeps every field within its bound
/// (`ah_rest_api_contract::LLM_USAGE_*_MAX`).
pub fn validate(item: &LlmProxyUsageItem) -> Result<(), UsageItemError> {
    for (field, value) in [
        ("ah_session_id", &item.ah_session_id),
        ("capture_session_id", &item.capture_session_id),
        ("device_id", &item.device_id),
    ] {
        if !valid_id(value) {
            return Err(UsageItemError::BadId(field));
        }
    }
    if item.token_sha256.len() != 64
        || !item.token_sha256.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(UsageItemError::BadTokenDigest);
    }
    let Some(record) = &item.record else {
        return Ok(());
    };
    if record
        .session_id
        .as_deref()
        .is_some_and(|id| id != item.ah_session_id.as_bytes())
    {
        return Err(UsageItemError::SessionMismatch);
    }
    // A record readers could not match on a replay would be counted twice.
    if record.request_id.is_empty() {
        return Err(UsageItemError::EmptyRequestId);
    }
    check_len(&record.request_id, "requestId")?;
    check_len(&record.role, "role")?;
    check_len(&record.source, "source")?;
    check_len(&record.model, "model")?;
    check_len(record.account.as_deref().unwrap_or_default(), "account")?;
    check_len(
        record.provider_host.as_deref().unwrap_or_default(),
        "providerHost",
    )?;
    if let Some(windows) = &record.window_headers {
        if windows.len() > LLM_USAGE_WINDOW_HEADERS_BYTES_MAX {
            return Err(UsageItemError::Oversized("windowHeaders"));
        }
        let map = serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(windows)
            .map_err(|_| UsageItemError::BadWindowHeaders)?;
        if map.len() > LLM_USAGE_WINDOW_HEADERS_MAX {
            return Err(UsageItemError::Oversized("windowHeaders"));
        }
        if !map.values().all(serde_json::Value::is_string) {
            return Err(UsageItemError::BadWindowHeaders);
        }
    }
    if record
        .usage
        .as_deref()
        .and_then(|usage| usage.raw_provider_usage_json.as_ref())
        .is_some_and(|raw| raw.len() > LLM_USAGE_RAW_USAGE_BYTES_MAX)
    {
        return Err(UsageItemError::Oversized("usage.raw_provider_usage_json"));
    }
    if record_bytes(record) > LLM_USAGE_RECORD_BYTES_MAX {
        return Err(UsageItemError::Oversized("record"));
    }
    Ok(())
}

/// One record on its way to an organization's subscribers.
#[derive(Debug, Clone)]
struct Update {
    session_id: String,
    /// The user of the owner the session was bound to when this was sent: a
    /// stream forwards only its pinned owner's updates.
    owner_user: Option<String>,
    /// The record; `None` when the session's binding was removed (evicted by
    /// its owner's quota, expired, or replaced by the session's launcher).
    event: Option<SessionEvent>,
}

struct Backlog {
    owner: UsageOwner,
    /// The capture session of the proxy that posted the session's latest item:
    /// where that proxy holds the session's request bodies, which the hub names
    /// when it asks for a context breakdown (LRC-AREQ4). Not text of a request.
    capture_session_id: String,
    events: VecDeque<(SessionEvent, usize)>,
    /// How many of `events` carry each request id hash (by the bus's
    /// `ProxyUsageBus::hasher`): a hit is confirmed against the
    /// records themselves, so a hash collision never drops a record.
    request_ids: HashMap<u64, u32>,
    bytes: usize,
    /// How many records were dropped off the front (count or byte bound).
    cut: u64,
    /// The owner's last item, in nanoseconds on the bus's clock
    /// ([`ProxyUsageBus::now`]). A binding reloaded from the database can
    /// predate the bus, so it may be negative.
    touched: i64,
    /// The owner's last item, in Unix milliseconds: what the database stores.
    touched_wall_ms: i64,
    /// What the database was last given for this binding, `None` until its
    /// first write succeeded.
    stored: Option<Stored>,
}

/// What a binding's row holds, as far as the bus knows.
#[derive(Clone)]
struct Stored {
    /// The owner's last item as written, on the bus's clock.
    touched: i64,
    capture_session_id: String,
}

/// A binding whose row is due (new, of a new owner or capture session, or
/// with a stored time [`BINDING_STORE_REFRESH`] old). The writer writes
/// [`Self::binding`], then reports the write with
/// [`ProxyUsageBus::binding_stored`].
#[derive(Debug, Clone)]
pub struct DueBinding {
    binding: ProxyUsageBinding,
    /// The owner's last item the row records, on the bus's clock.
    touched: i64,
}

impl DueBinding {
    /// The row to write.
    pub fn binding(&self) -> &ProxyUsageBinding {
        &self.binding
    }
}

/// What a session's row should be, as the writer finds the bus.
#[derive(Debug)]
enum RowState {
    /// The binding's row is due: write it.
    Write(DueBinding),
    /// The row holds the binding already.
    Current,
    /// The session is not bound: delete its row.
    Unbound,
}

impl Backlog {
    fn cost(&self) -> usize {
        self.bytes + SESSION_OVERHEAD_BYTES
    }

    /// Whether the backlog holds a record of `request_id`, whose hash is
    /// `hash`.
    fn holds(&self, hash: u64, request_id: &[u8]) -> bool {
        self.request_ids.contains_key(&hash)
            && self.events.iter().any(|(event, _)| {
                matches!(event, SessionEvent::LlmUsage(record) if record.request_id == request_id)
            })
    }

    fn push(&mut self, hash: u64, event: SessionEvent, cost: usize) {
        *self.request_ids.entry(hash).or_default() += 1;
        self.events.push_back((event, cost));
        self.bytes += cost;
    }

    /// Drop the oldest record; its cost.
    fn pop_front(&mut self, hasher: &RandomState) -> Option<usize> {
        let (event, cost) = self.events.pop_front()?;
        if let SessionEvent::LlmUsage(record) = &event {
            let hash = hasher.hash_one(&record.request_id);
            if let Some(count) = self.request_ids.get_mut(&hash) {
                *count -= 1;
                if *count == 0 {
                    self.request_ids.remove(&hash);
                }
            }
        }
        self.bytes -= cost;
        Some(cost)
    }
}

/// One owner's use of an organization's store.
#[derive(Default)]
struct OwnerUsage {
    sessions: usize,
    bytes: usize,
}

struct OrgUsage {
    sessions: HashMap<String, Backlog>,
    owners: HashMap<String, OwnerUsage>,
    /// The organization's bytes: its sessions' and its live channel's.
    bytes: usize,
    live: broadcast::Sender<Update>,
    /// The sizes of the records the live channel still holds a copy of
    /// (its last [`LIVE_CAPACITY`]), and their sum.
    /// The owner each copy is charged to, by its key ("" for a binding's
    /// removal notice, which holds no record).
    live_sizes: VecDeque<(String, usize)>,
    live_bytes: usize,
    /// Sessions whose binding left the bus since the writer last looked: their
    /// rows are to be deleted (or replaced, if they were bound again).
    removed: Vec<String>,
}

impl OrgUsage {
    fn new() -> Self {
        let (live, _) = broadcast::channel(LIVE_CAPACITY);
        Self {
            sessions: HashMap::new(),
            owners: HashMap::new(),
            bytes: 0,
            live,
            live_sizes: VecDeque::new(),
            live_bytes: 0,
            removed: Vec::new(),
        }
    }

    /// Drop session `id` (binding and records), and tell its streams the
    /// binding is gone; the bytes the organization's total dropped by.
    fn remove_session(&mut self, id: &str) -> usize {
        let Some(backlog) = self.sessions.remove(id) else {
            return 0;
        };
        self.removed.push(id.to_string());
        let freed = backlog.cost();
        let key = backlog.owner.key();
        if let Some(usage) = self.owners.get_mut(&key) {
            usage.sessions = usage.sessions.saturating_sub(1);
            usage.bytes = usage.bytes.saturating_sub(freed);
        }
        self.forget_idle_owner(&key);
        self.bytes = self.bytes.saturating_sub(freed);
        let notice = Update {
            session_id: id.to_string(),
            owner_user: backlog.owner.user_id.clone(),
            event: None,
        };
        let delta = self.send_live(notice, "", 0);
        freed.saturating_add_signed(-delta)
    }

    /// Drop `key`'s usage entry once it holds no session and no live copy.
    fn forget_idle_owner(&mut self, key: &str) {
        if self
            .owners
            .get(key)
            .is_some_and(|usage| usage.sessions == 0 && usage.bytes == 0)
        {
            self.owners.remove(key);
        }
    }

    /// Drop `owner_key`'s own least recently used session other than
    /// `keep`; the bytes freed, `None` when it has none to drop.
    fn evict_owners_lru(&mut self, owner_key: &str, keep: &str) -> Option<usize> {
        let oldest = self
            .sessions
            .iter()
            .filter(|(id, backlog)| id.as_str() != keep && backlog.owner.key() == owner_key)
            .min_by_key(|(_, backlog)| backlog.touched)
            .map(|(id, _)| id.clone())?;
        Some(self.remove_session(&oldest))
    }

    fn owner_usage(&self, owner_key: &str) -> (usize, usize) {
        self.owners
            .get(owner_key)
            .map(|usage| (usage.sessions, usage.bytes))
            .unwrap_or((0, 0))
    }

    /// Send `update` on the live channel, counting the copy it keeps against
    /// the organization and against `owner_key` (the owner who posted it);
    /// the change in the organization's bytes.
    fn send_live(&mut self, update: Update, owner_key: &str, cost: usize) -> isize {
        let _ = self.live.send(update);
        self.live_sizes.push_back((owner_key.to_string(), cost));
        if let Some(usage) = self.owners.get_mut(owner_key) {
            usage.bytes += cost;
        }
        let mut delta = cost as isize;
        while self.live_sizes.len() > LIVE_CAPACITY {
            if let Some((key, size)) = self.live_sizes.pop_front() {
                delta -= size as isize;
                if let Some(usage) = self.owners.get_mut(&key) {
                    usage.bytes = usage.bytes.saturating_sub(size);
                }
                self.forget_idle_owner(&key);
            }
        }
        self.live_bytes = (self.live_bytes as isize + delta) as usize;
        self.bytes = (self.bytes as isize + delta) as usize;
        delta
    }
}

#[derive(Default)]
struct State {
    orgs: HashMap<String, OrgUsage>,
    bytes: usize,
    /// The `(organization, session)` rows the writer is to bring in line with
    /// the bus ([`run_binding_writer`]). Bounded by the bindings the bus holds
    /// and those it dropped since the writer last ran.
    pending: HashSet<(String, String)>,
}

impl State {
    /// Drop sessions whose owner posted nothing for [`SESSION_IDLE_TTL`], and
    /// organizations left with none and no subscriber.
    fn expire(&mut self, now: i64) {
        let mut freed = 0;
        for org in self.orgs.values_mut() {
            let idle: Vec<String> = org
                .sessions
                .iter()
                .filter(|(_, backlog)| now.saturating_sub(backlog.touched) >= ttl_ns())
                .map(|(id, _)| id.clone())
                .collect();
            for id in idle {
                freed += org.remove_session(&id);
            }
        }
        let mut dropped = 0;
        let pending = &mut self.pending;
        self.orgs.retain(|org_id, org| {
            let keep = !org.sessions.is_empty() || org.live.receiver_count() > 0;
            if !keep {
                dropped += org.bytes;
                // Its expired sessions' rows are still to be deleted.
                for session_id in org.removed.drain(..) {
                    pending.insert((org_id.clone(), session_id));
                }
            }
            keep
        });
        self.bytes = self.bytes.saturating_sub(freed + dropped);
    }
}

/// [`SESSION_IDLE_TTL`] in milliseconds, for times in Unix milliseconds.
fn ttl_ms() -> i64 {
    SESSION_IDLE_TTL.as_millis() as i64
}

/// `duration` in nanoseconds, for times on the bus's clock.
fn nanos(duration: Duration) -> i64 {
    i64::try_from(duration.as_nanos()).unwrap_or(i64::MAX)
}

/// [`SESSION_IDLE_TTL`] on the bus's clock.
fn ttl_ns() -> i64 {
    nanos(SESSION_IDLE_TTL)
}

/// The time now in Unix milliseconds: what the database stores.
fn wall_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Bind `session_id` in `org` to `backlog.owner`, making room within the
/// owner's own quota from its own least recently used sessions; `false`, with
/// nothing bound, when the organization or the bus (`total`) is at its byte
/// bound. The caller has checked that the session is not bound.
fn insert_binding(
    org: &mut OrgUsage,
    total: &mut usize,
    session_id: &str,
    backlog: Backlog,
) -> bool {
    let owner_key = backlog.owner.key();
    while org.owner_usage(&owner_key).0 >= OWNER_SESSIONS_MAX {
        let Some(freed) = org.evict_owners_lru(&owner_key, session_id) else {
            break;
        };
        *total = total.saturating_sub(freed);
    }
    if org.bytes + SESSION_OVERHEAD_BYTES > ORG_BYTES_MAX
        || *total + SESSION_OVERHEAD_BYTES > TOTAL_BYTES_MAX
    {
        return false;
    }
    org.sessions.insert(session_id.to_string(), backlog);
    let usage = org.owners.entry(owner_key).or_default();
    usage.sessions += 1;
    usage.bytes += SESSION_OVERHEAD_BYTES;
    org.bytes += SESSION_OVERHEAD_BYTES;
    *total += SESSION_OVERHEAD_BYTES;
    true
}

/// The per-organization session backlogs and live channels (see the module
/// documentation).
pub struct ProxyUsageBus {
    state: Mutex<State>,
    /// Hashes the request ids each backlog indexes (randomly keyed per bus).
    hasher: RandomState,
    /// The start of the bus's clock ([`Self::now`]).
    origin: Instant,
    /// Wakes the writer ([`run_binding_writer`]) when a row becomes pending.
    wake: tokio::sync::Notify,
    /// The usage posts that may write their records at once when the hub
    /// stores them (LRC-AREQ7; [`Self::try_usage_writer`]).
    usage_writers: tokio::sync::Semaphore,
}

/// How many usage posts may commit their records at once when the hub stores
/// them (`llm-proxy.persist-usage`, LRC-AREQ7). A post that finds none free is
/// answered `429` with `Retry-After` without trying: the database takes one
/// writer at a time on SQLite, so posts queued behind more than a few would
/// wait past the commit bound and be answered `503` anyway.
pub const USAGE_WRITERS_MAX: usize = 4;

impl Default for ProxyUsageBus {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            origin: Instant::now(),
            wake: tokio::sync::Notify::new(),
            hasher: RandomState::new(),
            usage_writers: tokio::sync::Semaphore::new(USAGE_WRITERS_MAX),
        }
    }
}

impl std::fmt::Debug for ProxyUsageBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyUsageBus").finish_non_exhaustive()
    }
}

/// The gap marker of `session_id` (`source: gap`): records of the session may
/// have been lost on the way to this subscriber.
fn gap_marker(session_id: &str) -> SessionEvent {
    SessionEvent::LlmUsage(SessionLlmUsageEvent {
        source: LLM_USAGE_SOURCE_GAP.as_bytes().to_vec(),
        session_id: Some(session_id.as_bytes().to_vec()),
        ..Default::default()
    })
}

impl ProxyUsageBus {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The bus's clock: nanoseconds since it was made (as fine as the
    /// [`Instant`]s it replaces, so the least recently used of an owner's
    /// sessions is still told apart). A signed count rather than an
    /// [`Instant`], so a binding reloaded from the database can be dated
    /// before the bus (and before the host booted).
    fn now(&self) -> i64 {
        nanos(self.origin.elapsed())
    }

    /// Take one validated item the proxy of `org_id` posted for `owner` (the
    /// user and device of the token its capture session is bound to). The
    /// session is bound to `owner` on its first item, and the item's record
    /// is queued and sent to the organization's subscribers. An item of a
    /// session bound to another owner is not attached. The caller decides
    /// first whether `owner` may post for the session at all (a session with
    /// a hub row: only its launcher, `handlers::llm_proxy::post_usage`).
    ///
    /// With `takeover` (the poster is the launcher on record of the
    /// session's hub row), a binding held by anyone else is replaced: its
    /// records are dropped and its streams told, then the session is bound
    /// to `owner`.
    pub fn accept_with(
        &self,
        org_id: &str,
        owner: &UsageOwner,
        item: LlmProxyUsageItem,
        takeover: bool,
    ) -> Accepted {
        let session_id = item.ah_session_id.clone();
        let accepted = self.attach(org_id, owner, item, takeover);
        // The binding's row may be due (it was made, changed owner or capture
        // session, or its stored time is old), and any binding this item's
        // quota evicted or took over is to be deleted.
        if self.collect_pending(org_id, &session_id) {
            self.wake.notify_one();
        }
        accepted
    }

    /// [`Self::accept_with`]'s work on the bus, without the row bookkeeping.
    fn attach(
        &self,
        org_id: &str,
        owner: &UsageOwner,
        mut item: LlmProxyUsageItem,
        takeover: bool,
    ) -> Accepted {
        let now = self.now();
        let now_wall = wall_ms();
        let owner_key = owner.key();
        let record = forwarded_record(&mut item);
        let session_id = item.ah_session_id;
        let capture_session_id = item.capture_session_id;
        let cost = record.as_ref().map(record_bytes).unwrap_or(0);
        let mut guard = self.lock();
        let state = &mut *guard;
        state.expire(now);
        if !state.orgs.contains_key(org_id) && state.orgs.len() >= ORGS_MAX {
            return Accepted::NoRoom;
        }
        let org = state.orgs.entry(org_id.to_string()).or_insert_with(OrgUsage::new);
        if org
            .sessions
            .get(&session_id)
            .is_some_and(|backlog| !backlog.owner.same_owner(owner))
        {
            if !takeover {
                return Accepted::OtherOwner;
            }
            let freed = org.remove_session(&session_id);
            state.bytes = state.bytes.saturating_sub(freed);
        }
        if !org.sessions.contains_key(&session_id) {
            // A new binding: room for it within the owner's own quota, from
            // the owner's own least recently used sessions only. Its row is
            // due at once (`stored: None`).
            let backlog = Backlog {
                owner: owner.clone(),
                capture_session_id: capture_session_id.clone(),
                events: VecDeque::new(),
                request_ids: HashMap::new(),
                bytes: 0,
                cut: 0,
                touched: now,
                touched_wall_ms: now_wall,
                stored: None,
            };
            if !insert_binding(org, &mut state.bytes, &session_id, backlog) {
                return Accepted::NoRoom;
            }
        }
        let Some(record) = record else {
            if let Some(backlog) = org.sessions.get_mut(&session_id) {
                backlog.touched = now;
                backlog.touched_wall_ms = now_wall;
                backlog.capture_session_id = capture_session_id;
            }
            return Accepted::Attached;
        };
        // A re-post of a record the session holds (see the module
        // documentation, "Re-posts"): taken, neither queued nor sent again.
        let request_hash = self.hasher.hash_one(&record.request_id);
        if let Some(backlog) = org.sessions.get_mut(&session_id) {
            if backlog.holds(request_hash, &record.request_id) {
                backlog.touched = now;
                backlog.touched_wall_ms = now_wall;
                backlog.capture_session_id = capture_session_id;
                return Accepted::Duplicate;
            }
        }
        // Room within the owner's own byte quota, from the owner's own other
        // sessions first.
        // A record costs the owner its backlog copy and its live channel copy.
        while org.owner_usage(&owner_key).1 + 2 * cost > OWNER_BYTES_MAX {
            let Some(freed) = org.evict_owners_lru(&owner_key, &session_id) else {
                break;
            };
            state.bytes = state.bytes.saturating_sub(freed);
        }
        // ... then from the front of this session's own backlog.
        let owner_bytes = org.owner_usage(&owner_key).1;
        let Some(backlog) = org.sessions.get_mut(&session_id) else {
            return Accepted::NoRoom;
        };
        backlog.touched = now;
        backlog.touched_wall_ms = now_wall;
        backlog.capture_session_id = capture_session_id;
        let mut freed = 0;
        while !backlog.events.is_empty()
            && (backlog.events.len() >= SESSION_BACKLOG_MAX
                || backlog.bytes + cost > SESSION_BYTES_MAX
                || owner_bytes - freed + 2 * cost > OWNER_BYTES_MAX)
        {
            if let Some(bytes) = backlog.pop_front(&self.hasher) {
                freed += bytes;
                backlog.cut += 1;
            }
        }
        // The record costs its backlog copy and its live channel copy; an
        // organization or bus at its bound refuses it.
        if org.bytes - freed + 2 * cost > ORG_BYTES_MAX
            || state.bytes - freed + 2 * cost > TOTAL_BYTES_MAX
            || owner_bytes - freed + 2 * cost > OWNER_BYTES_MAX
        {
            // What was trimmed for it stays trimmed (the session's backlog
            // was cut, which its readers are told).
            org.bytes -= freed;
            state.bytes -= freed;
            if let Some(usage) = org.owners.get_mut(&owner_key) {
                usage.bytes -= freed;
            }
            return Accepted::NoRoom;
        }
        let event = SessionEvent::LlmUsage(record);
        backlog.push(request_hash, event.clone(), cost);
        if let Some(usage) = org.owners.get_mut(&owner_key) {
            usage.bytes = usage.bytes - freed + cost;
        }
        org.bytes = org.bytes - freed + cost;
        state.bytes = state.bytes - freed + cost;
        // Sent under the lock, so a subscriber that snapshots the backlog
        // under it sees each record once: in the snapshot or on the channel.
        let update = Update {
            session_id,
            owner_user: owner.user_id.clone(),
            event: Some(event),
        };
        let delta = org.send_live(update, &owner_key, cost);
        state.bytes = (state.bytes as isize + delta) as usize;
        Accepted::Attached
    }

    /// Whether [`Self::accept_with`] would attach an item of `owner` for
    /// `session_id` rather than refuse it as another owner's: the session is
    /// unbound, bound to `owner`, or `takeover` replaces its binding. The hub
    /// asks before it stores a record (LRC-AREQ7), so no row is written for an
    /// item the bus would refuse.
    pub fn would_take(
        &self,
        org_id: &str,
        owner: &UsageOwner,
        session_id: &str,
        takeover: bool,
    ) -> bool {
        takeover
            || self
                .lock()
                .orgs
                .get(org_id)
                .and_then(|org| org.sessions.get(session_id))
                .is_none_or(|backlog| backlog.owner.same_owner(owner))
    }

    /// A permit to commit a usage post's records (LRC-AREQ7), or `None` when
    /// [`USAGE_WRITERS_MAX`] posts already hold one.
    pub fn try_usage_writer(&self) -> Option<tokio::sync::SemaphorePermit<'_>> {
        self.usage_writers.try_acquire().ok()
    }

    /// [`Self::stream`], preceded by the session's stored records when the hub
    /// stores them (`pool`, with `llm-proxy.persist-usage` on; LRC-AREQ7,
    /// "Readers resume from the rows"): the rows of the pinned owner, by
    /// capture session and `seq`, then the backlog and the live records. A
    /// record the rows already carried is not sent again from the backlog or
    /// the live channel. The stream subscribes before it reads the rows, so a
    /// record committed between the two is in one or the other. A read that
    /// fails is logged and sent as a gap marker: the reader marks its figures
    /// partial instead of missing records silently.
    pub fn stream_with_stored(
        self: &std::sync::Arc<Self>,
        pool: Option<sqlx::AnyPool>,
        org_id: &str,
        session_id: &str,
        pinned: Option<String>,
        end_on_unbind: bool,
    ) -> futures::stream::BoxStream<'static, SessionEvent> {
        let bus = self.stream(org_id, session_id, pinned.clone(), end_on_unbind);
        let Some(pool) = pool else {
            return bus;
        };
        let sent = std::sync::Arc::new(Mutex::new(HashSet::<Vec<u8>>::new()));
        let stored = {
            let (org_id, session_id, sent) = (
                org_id.to_string(),
                session_id.to_string(),
                std::sync::Arc::clone(&sent),
            );
            futures::stream::once(async move {
                let rows = ah_local_db::ProxyUsageRecordStore::new(&pool)
                    .session_records(&org_id, &session_id)
                    .await;
                let events: Vec<SessionEvent> = match rows {
                    Ok(rows) => rows
                        .into_iter()
                        .filter(|row| row.user_id == pinned)
                        .filter_map(|row| {
                            serde_json::from_str::<SessionLlmUsageEvent>(&row.record_json).ok()
                        })
                        .map(SessionEvent::LlmUsage)
                        .collect(),
                    Err(error) => {
                        tracing::warn!(
                            error = %error,
                            "could not read a session's stored usage records; the stream \
                             starts with a gap marker"
                        );
                        vec![gap_marker(&session_id)]
                    }
                };
                let mut sent = sent.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                for event in &events {
                    if let SessionEvent::LlmUsage(record) = event {
                        if !record.request_id.is_empty() {
                            sent.insert(record.request_id.clone());
                        }
                    }
                }
                futures::stream::iter(events)
            })
            .flatten()
        };
        let rest = bus.filter(move |event| {
            let repeat = match event {
                SessionEvent::LlmUsage(record) if !record.request_id.is_empty() => sent
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .contains(&record.request_id),
                _ => false,
            };
            futures::future::ready(!repeat)
        });
        stored.chain(rest).boxed()
    }

    /// [`Self::accept_with`] without a takeover: a session bound to another
    /// owner refuses the item.
    pub fn accept(&self, org_id: &str, owner: &UsageOwner, item: LlmProxyUsageItem) -> Accepted {
        self.accept_with(org_id, owner, item, false)
    }

    /// Whether `binding`'s row is due: never written, of another capture
    /// session, or with a stored time [`BINDING_STORE_REFRESH`] old.
    fn row_is_due(backlog: &Backlog) -> bool {
        let refresh = nanos(BINDING_STORE_REFRESH);
        match &backlog.stored {
            None => true,
            Some(stored) => {
                stored.capture_session_id != backlog.capture_session_id
                    || backlog.touched.saturating_sub(stored.touched) >= refresh
            }
        }
    }

    /// Mark pending the row of `session_id` in `org_id` when it is due, and
    /// the rows of every binding the bus dropped since it last looked. Returns
    /// whether anything became pending.
    fn collect_pending(&self, org_id: &str, session_id: &str) -> bool {
        let mut guard = self.lock();
        let state = &mut *guard;
        let before = state.pending.len();
        let mut due = false;
        if let Some(org) = state.orgs.get_mut(org_id) {
            due = org.sessions.get(session_id).is_some_and(Self::row_is_due);
        }
        for (id, org) in &mut state.orgs {
            for removed in org.removed.drain(..) {
                state.pending.insert((id.clone(), removed));
            }
        }
        if due {
            state.pending.insert((org_id.to_string(), session_id.to_string()));
        }
        state.pending.len() > before
    }

    /// Run the expiry sweep (which the bus otherwise runs only when an item
    /// arrives) and mark the rows of the bindings it dropped pending.
    fn expire_now(&self) {
        let now = self.now();
        let mut guard = self.lock();
        let state = &mut *guard;
        state.expire(now);
        for (id, org) in &mut state.orgs {
            for removed in org.removed.drain(..) {
                state.pending.insert((id.clone(), removed));
            }
        }
    }

    /// Take every pending row.
    fn take_pending(&self) -> Vec<(String, String)> {
        self.lock().pending.drain().collect()
    }

    /// Mark a row pending again after its write failed; the writer retries it
    /// on its next round.
    fn repend(&self, key: (String, String)) {
        self.lock().pending.insert(key);
    }

    /// What `session_id`'s row in `org_id` should be now: the binding to
    /// write when it is due, [`RowState::Current`] when it is stored already,
    /// or [`RowState::Unbound`] when the session is not bound (its row is to
    /// be deleted).
    fn row_state(&self, org_id: &str, session_id: &str) -> RowState {
        let state = self.lock();
        let Some(backlog) = state.orgs.get(org_id).and_then(|org| org.sessions.get(session_id))
        else {
            return RowState::Unbound;
        };
        if !Self::row_is_due(backlog) {
            return RowState::Current;
        }
        RowState::Write(DueBinding {
            binding: ProxyUsageBinding {
                org_id: org_id.to_string(),
                ah_session_id: session_id.to_string(),
                user_id: backlog.owner.user_id.clone(),
                device_id: backlog.owner.device_id.clone(),
                capture_session_id: backlog.capture_session_id.clone(),
                last_item_at_ms: backlog.touched_wall_ms,
            },
            touched: backlog.touched,
        })
    }

    /// Record that `due` was written. It counts only for the binding it was
    /// taken from: when the session has since been bound to another owner,
    /// that binding's own row is still due.
    fn binding_stored(&self, due: &DueBinding) {
        let mut state = self.lock();
        let Some(backlog) = state
            .orgs
            .get_mut(&due.binding.org_id)
            .and_then(|org| org.sessions.get_mut(&due.binding.ah_session_id))
        else {
            return;
        };
        let written = UsageOwner {
            user_id: due.binding.user_id.clone(),
            device_id: due.binding.device_id.clone(),
        };
        if !backlog.owner.same_owner(&written)
            || backlog.stored.as_ref().is_some_and(|stored| stored.touched > due.touched)
        {
            return;
        }
        backlog.stored = Some(Stored {
            touched: due.touched,
            capture_session_id: due.binding.capture_session_id.clone(),
        });
    }

    /// Bind a session again from its stored row, when the hub starts
    /// ([`reload_stored_bindings`]): dated `binding.last_item_at_ms`, so it
    /// expires a day after its owner's last stored item, and counted against
    /// its owner's quota like any binding. Returns whether it was bound:
    /// not when it is past its day (at `now_wall_ms`), when the session is
    /// bound already, or when a bound has no room for it.
    pub fn restore(&self, binding: ProxyUsageBinding, now_wall_ms: i64) -> bool {
        let idle = now_wall_ms.saturating_sub(binding.last_item_at_ms).max(0);
        if idle >= ttl_ms() {
            return false;
        }
        let touched = self.now().saturating_sub(idle.saturating_mul(1_000_000));
        let mut guard = self.lock();
        let state = &mut *guard;
        if !state.orgs.contains_key(&binding.org_id) && state.orgs.len() >= ORGS_MAX {
            return false;
        }
        let org = state.orgs.entry(binding.org_id).or_insert_with(OrgUsage::new);
        if org.sessions.contains_key(&binding.ah_session_id) {
            return false;
        }
        let backlog = Backlog {
            owner: UsageOwner {
                user_id: binding.user_id,
                device_id: binding.device_id,
            },
            capture_session_id: binding.capture_session_id.clone(),
            events: VecDeque::new(),
            request_ids: HashMap::new(),
            bytes: 0,
            cut: 0,
            touched,
            touched_wall_ms: binding.last_item_at_ms,
            stored: Some(Stored {
                touched,
                capture_session_id: binding.capture_session_id,
            }),
        };
        insert_binding(org, &mut state.bytes, &binding.ah_session_id, backlog)
    }

    /// The capture session a remote proxy of `org_id` last posted for
    /// `session_id`: where the proxy holds the session's request bodies, which
    /// a context-breakdown ask names (LRC-AREQ4). `None` when no proxy has
    /// posted for the session.
    pub fn capture_session_of(&self, org_id: &str, session_id: &str) -> Option<String> {
        self.lock()
            .orgs
            .get(org_id)
            .and_then(|org| org.sessions.get(session_id))
            .map(|backlog| backlog.capture_session_id.clone())
    }

    /// The owner a remote proxy of `org_id` bound `session_id` to, if any.
    pub fn owner_of(&self, org_id: &str, session_id: &str) -> Option<UsageOwner> {
        self.lock()
            .orgs
            .get(org_id)
            .and_then(|org| org.sessions.get(session_id))
            .map(|backlog| backlog.owner.clone())
    }

    /// The session's backlog for a new or lagging subscriber pinned to
    /// `pinned` (the user it was admitted for): a gap marker first when the
    /// backlog was cut, then its records; nothing when the session is bound
    /// to any other owner.
    fn snapshot(
        state: &State,
        org_id: &str,
        session_id: &str,
        pinned: Option<&str>,
    ) -> Vec<SessionEvent> {
        let Some(backlog) = state.orgs.get(org_id).and_then(|org| org.sessions.get(session_id))
        else {
            return Vec::new();
        };
        if backlog.owner.user_id.as_deref() != pinned {
            return Vec::new();
        }
        let gap = (backlog.cut > 0).then(|| gap_marker(session_id));
        gap.into_iter()
            .chain(backlog.events.iter().map(|(event, _)| event.clone()))
            .collect()
    }

    /// What [`Self::stream`] sends first, as a snapshot: the records the bus
    /// holds of `session_id` for a caller of `org_id` pinned to `pinned`
    /// (a gap marker first when the backlog was cut); nothing when the session
    /// is bound to any other owner or to none. A reader that wants the figures
    /// of those records once (the usage summary's one-shot read) takes this
    /// instead of subscribing.
    pub fn backlog(
        &self,
        org_id: &str,
        session_id: &str,
        pinned: Option<&str>,
    ) -> Vec<SessionEvent> {
        Self::snapshot(&self.lock(), org_id, session_id, pinned)
    }

    /// The records of `session_id` for a caller of `org_id`, pinned to the
    /// records of `pinned` (the user the stream was admitted for: the
    /// session's bound owner for a session with no row, its launcher for a
    /// session with one). The stream sends the backlog, then every later
    /// record of that owner as it arrives. Records of any other owner are
    /// never sent, live or in a re-sent backlog. When the subscriber falls
    /// behind the organization's channel, it gets a gap marker and the backlog
    /// again. When the pinned owner's binding is removed, the subscriber gets a
    /// gap marker; with `end_on_unbind` (a stream of a session with no row,
    /// whose readers are decided by that binding) the stream then ends, so the
    /// client reconnects and is admitted afresh, or refused. An organization
    /// the bus has no room to track (past [`ORGS_MAX`]) gets a gap marker and
    /// nothing else.
    pub fn stream(
        self: &std::sync::Arc<Self>,
        org_id: &str,
        session_id: &str,
        pinned: Option<String>,
        end_on_unbind: bool,
    ) -> futures::stream::BoxStream<'static, SessionEvent> {
        let subscribed = {
            let mut state = self.lock();
            if !state.orgs.contains_key(org_id) && state.orgs.len() >= ORGS_MAX {
                None
            } else {
                let org = state.orgs.entry(org_id.to_string()).or_insert_with(OrgUsage::new);
                let receiver = org.live.subscribe();
                Some((
                    Self::snapshot(&state, org_id, session_id, pinned.as_deref()),
                    receiver,
                ))
            }
        };
        let Some((backlog, receiver)) = subscribed else {
            return futures::stream::iter([gap_marker(session_id)])
                .chain(futures::stream::pending())
                .boxed();
        };
        /// One step of the live part: an event to send, or the end.
        enum Step {
            Send(Box<SessionEvent>),
            End,
        }
        let bus = std::sync::Arc::clone(self);
        let (org_id, session_id) = (org_id.to_string(), session_id.to_string());
        let live = BroadcastStream::new(receiver)
            .flat_map(move |update| {
                let steps = match update {
                    Ok(update) if update.session_id != session_id => Vec::new(),
                    // Another owner's: never this stream's.
                    Ok(update) if update.owner_user != pinned => Vec::new(),
                    Ok(Update {
                        event: Some(event), ..
                    }) => vec![Step::Send(Box::new(event))],
                    // The pinned owner's binding is gone.
                    Ok(Update { event: None, .. }) => {
                        let mut steps = vec![Step::Send(Box::new(gap_marker(&session_id)))];
                        if end_on_unbind {
                            steps.push(Step::End);
                        }
                        steps
                    }
                    // Fell behind: say so, and send what the backlog holds
                    // again (readers count each request once).
                    Err(BroadcastStreamRecvError::Lagged(_)) => {
                        let state = bus.lock();
                        std::iter::once(gap_marker(&session_id))
                            .chain(Self::snapshot(
                                &state,
                                &org_id,
                                &session_id,
                                pinned.as_deref(),
                            ))
                            .map(|event| Step::Send(Box::new(event)))
                            .collect()
                    }
                };
                futures::stream::iter(steps)
            })
            .take_while(|step| futures::future::ready(matches!(step, Step::Send(_))))
            .filter_map(|step| {
                futures::future::ready(match step {
                    Step::Send(event) => Some(*event),
                    Step::End => None,
                })
            });
        futures::stream::iter(backlog).chain(live).boxed()
    }

    /// The bytes the bus holds (for tests and metrics).
    pub fn bytes(&self) -> usize {
        self.lock().bytes
    }
}

/// How often [`run_usage_retention_sweep`] deletes the stored usage records
/// past their retention.
pub const USAGE_RETENTION_SWEEP_EVERY: Duration = Duration::from_secs(60 * 60);

/// Delete the stored usage records written more than `retention_days` days
/// before `now_ms` (LRC-AREQ7, "A retention bound"); the number deleted.
pub async fn sweep_stored_usage(
    pool: &sqlx::AnyPool,
    retention_days: std::num::NonZeroU32,
    now_ms: i64,
) -> ah_local_db::Result<u64> {
    let retention_ms = i64::from(retention_days.get()) * 24 * 60 * 60 * 1000;
    ah_local_db::ProxyUsageRecordStore::new(pool)
        .delete_written_before(now_ms.saturating_sub(retention_ms))
        .await
}

/// Run [`sweep_stored_usage`] at start and every
/// [`USAGE_RETENTION_SWEEP_EVERY`] after, for a hub that stores usage records
/// (`llm-proxy.persist-usage`). A failed sweep is logged and tried again at
/// the next.
pub async fn run_usage_retention_sweep(pool: sqlx::AnyPool, retention_days: std::num::NonZeroU32) {
    let mut every = tokio::time::interval(USAGE_RETENTION_SWEEP_EVERY);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        match sweep_stored_usage(&pool, retention_days, wall_ms()).await {
            Ok(0) => {}
            Ok(deleted) => tracing::info!(
                event = "llm_usage_records_expired",
                deleted,
                retention_days = retention_days.get(),
                "deleted stored usage records past their retention"
            ),
            Err(error) => tracing::warn!(
                event = "llm_usage_records_sweep_failed",
                error = %error,
                "could not delete the stored usage records past their retention; retrying at \
                 the next sweep"
            ),
        }
    }
}

/// What [`reload_stored_bindings`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reloaded {
    /// Rows bound again.
    pub bound: usize,
    /// Rows within their day that were not bound (no room, or the session
    /// was bound already); the writer deletes their rows.
    pub skipped: usize,
    /// Rows past their day, deleted.
    pub deleted: u64,
}

/// Bind every stored binding of the past day into `bus`, oldest first so an
/// owner over its quota keeps its newest, and delete the rows past their day
/// (LRC-AREQ1, "A binding outlasts a hub restart"). A row within its day that
/// does not bind, and a reloaded binding a newer one evicted from its owner's
/// quota, is left pending, so the writer deletes it: the stored rows follow
/// the bus. The server calls it once, before it serves its first request and
/// before it starts the writer.
pub async fn reload_stored_bindings(
    bus: &ProxyUsageBus,
    pool: &sqlx::AnyPool,
) -> ah_local_db::Result<Reloaded> {
    let store = ProxyUsageBindingStore::new(pool);
    let now_wall = wall_ms();
    let cutoff = now_wall.saturating_sub(ttl_ms());
    let deleted = store.delete_before(cutoff).await?;
    let mut reloaded = Reloaded {
        deleted,
        ..Reloaded::default()
    };
    for binding in store.load_since(cutoff).await? {
        let key = (binding.org_id.clone(), binding.ah_session_id.clone());
        if bus.restore(binding, now_wall) {
            reloaded.bound += 1;
        } else {
            reloaded.skipped += 1;
            bus.repend(key);
        }
    }
    // The bindings the quotas evicted while reloading.
    bus.expire_now();
    Ok(reloaded)
}

/// Bring each of `bus`'s pending rows in line with the bus, once
/// ([`run_binding_writer`]'s round): write the current binding when its row
/// is due, delete the row of a session that is no longer bound. A failed
/// write or delete stays pending for the next round. Returns how many rows
/// failed.
pub async fn write_pending_bindings(bus: &ProxyUsageBus, pool: &sqlx::AnyPool) -> usize {
    let store = ProxyUsageBindingStore::new(pool);
    let mut failed = 0;
    for key in bus.take_pending() {
        let result = match bus.row_state(&key.0, &key.1) {
            RowState::Current => continue,
            RowState::Write(due) => store.upsert(due.binding()).await.map(|()| {
                bus.binding_stored(&due);
            }),
            RowState::Unbound => store.delete(&key.0, &key.1).await,
        };
        if let Err(error) = result {
            failed += 1;
            tracing::warn!(
                event = "llm_usage_binding_not_stored",
                org_id = %key.0,
                error = %error,
                "could not store a remote-proxy usage binding; retrying on the \
                 writer's next round"
            );
            bus.repend(key);
        }
    }
    failed
}

/// How soon the writer retries rows whose write or delete failed.
const BINDING_STORE_RETRY: Duration = Duration::from_secs(5);

/// The writer of `bus`'s stored bindings (LRC-AREQ1, "A binding outlasts a
/// hub restart"): runs [`write_pending_bindings`] at once (for the rows the
/// reload left pending), then whenever a row becomes pending, and every
/// [`BINDING_STORE_REFRESH`] runs the bus's expiry sweep first, so the rows of
/// bindings that expired while no item arrived are deleted too. A round with
/// failures is retried after [`BINDING_STORE_RETRY`]. Runs until aborted.
///
/// There must be one writer per bus (the server starts one per state it
/// serves): a second could delete a row the first has just rewritten.
pub async fn run_binding_writer(bus: std::sync::Arc<ProxyUsageBus>, pool: sqlx::AnyPool) {
    let mut failed = write_pending_bindings(&bus, &pool).await;
    loop {
        let wait = if failed > 0 {
            BINDING_STORE_RETRY
        } else {
            BINDING_STORE_REFRESH
        };
        let woken = tokio::time::timeout(wait, bus.wake.notified()).await;
        if woken.is_err() && failed == 0 {
            bus.expire_now();
        }
        failed = write_pending_bindings(&bus, &pool).await;
    }
}

#[cfg(test)]
mod tests {
    //! The bus alone: no mocks, its own types.

    use super::*;
    use futures::Stream;
    use std::sync::Arc;

    fn owner(user: &str) -> UsageOwner {
        UsageOwner {
            user_id: Some(user.to_string()),
            device_id: format!("dev-{user}"),
        }
    }

    fn item(session: &str, request_id: Option<&str>) -> LlmProxyUsageItem {
        LlmProxyUsageItem {
            capture_session_id: "cs-1".into(),
            ah_session_id: session.into(),
            device_id: "dev".into(),
            token_sha256: "ab".repeat(32),
            seq: None,
            record: request_id.map(|id| SessionLlmUsageEvent {
                request_id: id.as_bytes().to_vec(),
                source: b"remote-proxy".to_vec(),
                ..Default::default()
            }),
        }
    }

    fn ids(events: &[SessionEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|event| match event {
                SessionEvent::LlmUsage(record) if record.source == b"gap" => Some("<gap>".into()),
                SessionEvent::LlmUsage(record) => Some(record.request_id_str().into_owned()),
                _ => None,
            })
            .collect()
    }

    async fn take(
        stream: &mut (impl Stream<Item = SessionEvent> + Unpin),
        n: usize,
    ) -> Vec<SessionEvent> {
        let mut got = Vec::new();
        for _ in 0..n {
            got.push(
                tokio::time::timeout(Duration::from_secs(5), stream.next())
                    .await
                    .expect("in time")
                    .expect("event"),
            );
        }
        got
    }

    #[tokio::test]
    async fn a_subscriber_gets_the_backlog_then_the_live_records_of_its_session_only() {
        let bus = Arc::new(ProxyUsageBus::default());
        let alice = owner("alice");
        assert!(bus.owner_of("org", "s1").is_none());
        assert_eq!(
            bus.accept("org", &alice, item("s1", None)),
            Accepted::Attached
        );
        assert_eq!(bus.owner_of("org", "s1"), Some(alice.clone()));
        bus.accept("org", &alice, item("s1", Some("r1")));
        let mut stream = Box::pin(bus.stream("org", "s1", Some("alice".into()), false));
        bus.accept("org", &alice, item("s2", Some("other-session")));
        bus.accept("other-org", &alice, item("s1", Some("other-org")));
        bus.accept("org", &alice, item("s1", Some("r2")));
        assert_eq!(ids(&take(&mut stream, 2).await), vec!["r1", "r2"]);
    }

    /// A session is bound to the owner of its first item: another user's
    /// device cannot attach to it, nor read it; a token issued without a user
    /// binds by its device.
    #[test]
    fn a_session_is_bound_to_its_first_owner() {
        let bus = ProxyUsageBus::default();
        let alice = owner("alice");
        let bob = owner("bob");
        assert_eq!(
            bus.accept("org", &alice, item("s1", None)),
            Accepted::Attached
        );
        assert_eq!(
            bus.accept("org", &bob, item("s1", Some("forged"))),
            Accepted::OtherOwner
        );
        // Alice's other device is hers.
        let alice_laptop = UsageOwner {
            device_id: "dev-laptop".into(),
            ..alice.clone()
        };
        assert_eq!(
            bus.accept("org", &alice_laptop, item("s1", Some("r1"))),
            Accepted::Attached
        );
        let owner_of = bus.owner_of("org", "s1").expect("bound");
        assert!(owner_of.may_read(Some("alice")));
        assert!(!owner_of.may_read(Some("bob")));
        assert!(!owner_of.may_read(None));
        let keyless = |device: &str| UsageOwner {
            user_id: None,
            device_id: device.into(),
        };
        assert_eq!(
            bus.accept("org", &keyless("d1"), item("s2", None)),
            Accepted::Attached
        );
        assert_eq!(
            bus.accept("org", &keyless("d2"), item("s2", None)),
            Accepted::OtherOwner
        );
        assert!(bus.owner_of("org", "s2").expect("bound").may_read(None));
    }

    #[test]
    fn malformed_and_oversized_items_are_refused() {
        let mut empty = item("", None);
        assert_eq!(
            validate(&empty),
            Err(UsageItemError::BadId("ah_session_id"))
        );
        empty.ah_session_id = "s1".into();
        empty.token_sha256 = "XYZ".into();
        assert_eq!(validate(&empty), Err(UsageItemError::BadTokenDigest));
        let mut mismatched = item("s1", Some("r"));
        if let Some(record) = mismatched.record.as_mut() {
            record.session_id = Some(b"s2".to_vec());
        }
        assert_eq!(validate(&mismatched), Err(UsageItemError::SessionMismatch));
        assert_eq!(
            validate(&item("s1", Some(""))),
            Err(UsageItemError::EmptyRequestId)
        );
        let long = vec![b'm'; LLM_USAGE_TEXT_MAX + 1];
        for (field, set) in [
            (
                "model",
                Box::new(|r: &mut SessionLlmUsageEvent, v: Vec<u8>| r.model = v)
                    as Box<dyn Fn(&mut SessionLlmUsageEvent, Vec<u8>)>,
            ),
            ("account", Box::new(|r, v| r.account = Some(v))),
            ("providerHost", Box::new(|r, v| r.provider_host = Some(v))),
            ("requestId", Box::new(|r, v| r.request_id = v)),
        ] {
            let mut oversized = item("s1", Some("r"));
            set(oversized.record.as_mut().expect("record"), long.clone());
            assert_eq!(validate(&oversized), Err(UsageItemError::Oversized(field)));
        }
        let mut windows = item("s1", Some("r"));
        let many: serde_json::Map<String, serde_json::Value> = (0..=LLM_USAGE_WINDOW_HEADERS_MAX)
            .map(|i| (format!("x-codex-{i}"), serde_json::Value::from("1")))
            .collect();
        windows.record.as_mut().expect("record").window_headers =
            Some(serde_json::to_vec(&many).expect("json"));
        assert_eq!(
            validate(&windows),
            Err(UsageItemError::Oversized("windowHeaders"))
        );
        windows.record.as_mut().expect("record").window_headers = Some(br#"{"a":1}"#.to_vec());
        assert_eq!(validate(&windows), Err(UsageItemError::BadWindowHeaders));
        let mut raw = item("s1", Some("r"));
        raw.record.as_mut().expect("record").usage =
            Some(Arc::new(ah_rest_api_contract::TokenUsage {
                raw_provider_usage_json: Some(vec![b'1'; LLM_USAGE_RAW_USAGE_BYTES_MAX + 1]),
                ..Default::default()
            }));
        assert_eq!(
            validate(&raw),
            Err(UsageItemError::Oversized("usage.raw_provider_usage_json"))
        );
        assert_eq!(validate(&item("s1", Some("r"))), Ok(()));
    }

    /// One owner's traffic never evicts or replaces another owner's binding:
    /// an owner over its session quota drops its own least recently used
    /// session, and cannot then take over the session it flooded around.
    #[test]
    fn an_owner_evicts_only_its_own_bindings() {
        let bus = ProxyUsageBus::default();
        let alice = owner("alice");
        let mallory = owner("mallory");
        assert_eq!(
            bus.accept("org", &alice, item("victim", Some("r1"))),
            Accepted::Attached
        );
        for index in 0..=OWNER_SESSIONS_MAX {
            bus.accept("org", &mallory, item(&format!("m{index}"), None));
        }
        assert_eq!(
            bus.owner_of("org", "victim"),
            Some(alice.clone()),
            "still Alice's"
        );
        assert!(
            bus.owner_of("org", "m0").is_none(),
            "Mallory's own oldest went"
        );
        assert!(bus.owner_of("org", &format!("m{OWNER_SESSIONS_MAX}")).is_some());
        assert_eq!(
            bus.accept("org", &mallory, item("victim", Some("forged"))),
            Accepted::OtherOwner
        );
        assert_eq!(
            bus.accept("org", &alice, item("victim", Some("r2"))),
            Accepted::Attached
        );
        // Another organization's sessions are untouched too.
        bus.accept("quiet-org", &alice, item("theirs", Some("keep")));
        for index in 0..=OWNER_SESSIONS_MAX {
            bus.accept("org", &mallory, item(&format!("n{index}"), None));
        }
        assert!(bus.owner_of("quiet-org", "theirs").is_some());
    }

    /// The live channel's copies count against the bounds: the bus's bytes
    /// grow by a record's backlog copy and its channel copy, and the channel
    /// copies stop growing at the channel's capacity.
    #[test]
    fn the_live_channels_copies_are_counted() {
        let bus = ProxyUsageBus::default();
        let alice = owner("alice");
        bus.accept("org", &alice, item("s1", None));
        let before = bus.bytes();
        bus.accept("org", &alice, item("s1", Some("r1")));
        let one = record_bytes(&forwarded_record(&mut item("s1", Some("r1"))).expect("record"));
        assert_eq!(bus.bytes() - before, 2 * one);
        for index in 0..(LIVE_CAPACITY * 2) {
            bus.accept("org", &alice, item("s1", Some(&format!("r{index:04}"))));
        }
        let state = bus.lock();
        let org = state.orgs.get("org").expect("org");
        assert_eq!(org.live_sizes.len(), LIVE_CAPACITY);
        assert_eq!(
            org.live_bytes,
            org.live_sizes.iter().map(|(_, size)| size).sum::<usize>()
        );
        let sessions: usize = org.sessions.values().map(Backlog::cost).sum();
        assert_eq!(org.bytes, sessions + org.live_bytes);
        assert_eq!(state.bytes, org.bytes);
    }

    /// A stream is pinned to the owner it was admitted for (review 3, X1):
    /// when that owner's own quota evicts the session and another owner binds
    /// the same id, the open stream gets a gap marker and ends (a stream of a
    /// rowless session), and never carries the new owner's records; a stream
    /// that does not end on the unbinding still drops them.
    /// LRC-AREQ1, "Record numbers": the hub forwards each record with the
    /// item's `seq` and the capture session that scopes it, live and in the
    /// backlog a reconnecting reader gets, and replaces whatever the proxy
    /// put in those fields of the record. Control: an item without a number
    /// (a proxy that predates it) is forwarded without one.
    #[tokio::test]
    async fn a_record_is_forwarded_with_its_number_and_capture_session() {
        let bus = Arc::new(ProxyUsageBus::default());
        let alice = owner("alice");
        let mut live = Box::pin(bus.stream("org", "s1", Some("alice".into()), false));
        let mut numbered = item("s1", Some("r3"));
        numbered.seq = Some(3);
        if let Some(record) = numbered.record.as_mut() {
            record.number = Some(Box::new(ah_rest_api_contract::UsageRecordNumber {
                capture_session_id: b"forged".to_vec(),
                seq: 99,
            }));
        }
        assert_eq!(bus.accept("org", &alice, numbered), Accepted::Attached);
        assert_eq!(
            bus.accept("org", &alice, item("s1", Some("old"))),
            Accepted::Attached
        );
        let numbers = |events: &[SessionEvent]| -> Vec<Option<(u64, Vec<u8>)>> {
            events
                .iter()
                .filter_map(|event| match event {
                    SessionEvent::LlmUsage(record) => Some(
                        record
                            .number
                            .as_ref()
                            .map(|number| (number.seq, number.capture_session_id.clone())),
                    ),
                    _ => None,
                })
                .collect()
        };
        let expected = vec![Some((3, b"cs-1".to_vec())), None];
        assert_eq!(numbers(&take(&mut live, 2).await), expected, "live");
        let mut again = Box::pin(bus.stream("org", "s1", Some("alice".into()), false));
        assert_eq!(numbers(&take(&mut again, 2).await), expected, "the backlog");
    }

    #[tokio::test]
    async fn an_open_stream_never_carries_a_rebound_sessions_records() {
        let bus = Arc::new(ProxyUsageBus::default());
        let alice = owner("alice");
        let mallory = owner("mallory");
        bus.accept("org", &alice, item("victim", Some("r1")));
        let mut ending = Box::pin(bus.stream("org", "victim", Some("alice".into()), true));
        let mut staying = Box::pin(bus.stream("org", "victim", Some("alice".into()), false));
        for index in 0..=OWNER_SESSIONS_MAX {
            bus.accept("org", &alice, item(&format!("own{index}"), None));
        }
        assert!(
            bus.owner_of("org", "victim").is_none(),
            "Alice's own quota evicted it"
        );
        assert_eq!(
            bus.accept("org", &mallory, item("victim", Some("forged"))),
            Accepted::Attached
        );
        assert_eq!(ids(&take(&mut ending, 2).await), vec!["r1", "<gap>"]);
        let end = tokio::time::timeout(Duration::from_secs(5), ending.next()).await.expect("ends");
        assert!(
            end.is_none(),
            "the rowless stream ends when its binding goes"
        );
        bus.accept("org", &alice, item("s-other", Some("later")));
        assert_eq!(ids(&take(&mut staying, 2).await), vec!["r1", "<gap>"]);
        // Mallory's record never comes; her later ones neither.
        bus.accept("org", &mallory, item("victim", Some("forged-2")));
        let next = tokio::time::timeout(Duration::from_millis(300), staying.next()).await;
        assert!(
            next.is_err(),
            "nothing of Mallory's reaches Alice: {next:?}"
        );
        // A new stream pinned to Alice gets no backlog of Mallory's either.
        let mut fresh = Box::pin(bus.stream("org", "victim", Some("alice".into()), false));
        let first = tokio::time::timeout(Duration::from_millis(300), fresh.next()).await;
        assert!(
            first.is_err(),
            "Mallory's backlog is not Alice's: {first:?}"
        );
    }

    /// A launcher's item replaces a binding anyone else made before the row
    /// existed (review 3, X2): the previous owner's records go with it.
    #[test]
    fn the_launchers_item_replaces_another_owners_binding() {
        let bus = ProxyUsageBus::default();
        let alice = owner("alice");
        let mallory = owner("mallory");
        bus.accept("org", &mallory, item("later-row", Some("forged")));
        assert_eq!(
            bus.accept("org", &alice, item("later-row", Some("real"))),
            Accepted::OtherOwner
        );
        assert_eq!(
            bus.accept_with("org", &alice, item("later-row", Some("real")), true),
            Accepted::Attached
        );
        assert_eq!(bus.owner_of("org", "later-row"), Some(alice.clone()));
        let state = bus.lock();
        let backlog = state.orgs["org"].sessions.get("later-row").expect("bound");
        let kept: Vec<_> = backlog
            .events
            .iter()
            .map(|(event, _)| ids(std::slice::from_ref(event)))
            .collect();
        assert_eq!(kept, vec![vec!["real".to_string()]]);
        // Mallory's footprint went with her binding (her live copy remains
        // charged to her until the channel overwrites it).
        let (sessions, _) = state.orgs["org"].owner_usage(&mallory.key());
        assert_eq!(sessions, 0);
    }

    /// An owner's footprint counts its live channel copies: records plus
    /// copies stay within the owner's quota.
    #[test]
    fn an_owners_live_copies_are_charged_to_it() {
        let bus = ProxyUsageBus::default();
        let alice = owner("alice");
        bus.accept("org", &alice, item("s1", None));
        let record = item("s1", Some("r1"));
        let one = record_bytes(&forwarded_record(&mut record.clone()).expect("record"));
        let before = bus.lock().orgs["org"].owner_usage(&alice.key()).1;
        bus.accept("org", &alice, record);
        let after = bus.lock().orgs["org"].owner_usage(&alice.key()).1;
        assert_eq!(
            after - before,
            2 * one,
            "the backlog copy and the live copy"
        );
    }

    /// A record posted again (a proxy's re-post of a batch it got no answer
    /// for) is taken as a duplicate: the backlog and the bytes are unchanged
    /// and no live copy is sent. Another request id is still attached, and a
    /// request id whose record was cut off the backlog's front is no longer
    /// known, so it is attached again (readers count it once).
    #[tokio::test]
    async fn a_reposted_record_is_taken_once() {
        let bus = Arc::new(ProxyUsageBus::default());
        let alice = owner("alice");
        assert_eq!(
            bus.accept("org", &alice, item("s1", Some("r1"))),
            Accepted::Attached
        );
        let bytes = bus.bytes();
        let mut stream = bus.stream("org", "s1", Some("alice".into()), false);
        assert_eq!(ids(&take(&mut stream, 1).await), vec!["r1"], "the backlog");
        assert_eq!(
            bus.accept("org", &alice, item("s1", Some("r1"))),
            Accepted::Duplicate
        );
        assert_eq!(
            bus.accept("org", &alice, item("s1", None)),
            Accepted::Attached
        );
        assert_eq!(bus.bytes(), bytes, "a duplicate costs nothing");
        assert_eq!(ids(&bus.backlog("org", "s1", Some("alice"))), vec!["r1"]);
        assert_eq!(
            bus.accept("org", &alice, item("s1", Some("r2"))),
            Accepted::Attached
        );
        // The next live record is r2: the duplicate was not sent.
        assert_eq!(ids(&take(&mut stream, 1).await), vec!["r2"], "live");
        // The same request id in another session is that session's own.
        assert_eq!(
            bus.accept("org", &alice, item("s2", Some("r1"))),
            Accepted::Attached
        );
        assert_eq!(
            ids(&bus.backlog("org", "s1", Some("alice"))),
            vec!["r1", "r2"]
        );
        // Fill the backlog past its bound: r1 is cut off its front, and its
        // index entry with it.
        for index in 0..SESSION_BACKLOG_MAX {
            let id = format!("fill-{index}");
            bus.accept("org", &alice, item("s1", Some(&id)));
        }
        let held = ids(&bus.backlog("org", "s1", Some("alice")));
        assert!(!held.contains(&"r1".to_string()), "r1 was cut");
        assert_eq!(
            bus.accept("org", &alice, item("s1", Some("r1"))),
            Accepted::Attached
        );
        let state = bus.lock();
        let backlog = &state.orgs["org"].sessions["s1"];
        let indexed: u32 = backlog.request_ids.values().sum();
        assert_eq!(
            indexed as usize,
            backlog.events.len(),
            "one index entry per record"
        );
    }

    /// A reader of an organization the bus has no room to track is told its
    /// figures are partial, and no organization entry is made for it.
    #[tokio::test]
    async fn a_reader_past_the_organization_bound_makes_no_entry() {
        let bus = Arc::new(ProxyUsageBus::default());
        {
            let mut state = bus.lock();
            for index in 0..ORGS_MAX {
                let mut org = OrgUsage::new();
                org.sessions.insert(
                    "s".into(),
                    Backlog {
                        owner: owner("alice"),
                        capture_session_id: "cs".into(),
                        events: VecDeque::new(),
                        request_ids: HashMap::new(),
                        bytes: 0,
                        cut: 0,
                        touched: 0,
                        touched_wall_ms: 0,
                        stored: None,
                    },
                );
                state.orgs.insert(format!("org{index}"), org);
            }
        }
        let mut stream = bus.stream("one-too-many", "s1", Some("alice".into()), false);
        assert_eq!(ids(&take(&mut stream, 1).await), vec!["<gap>"]);
        assert!(!bus.lock().orgs.contains_key("one-too-many"));
    }

    /// A session whose backlog was cut, and a subscriber that falls behind
    /// its organization's channel, get a gap marker; the lagging one gets
    /// the backlog again. Another organization's burst does not make it lag.
    #[tokio::test]
    async fn a_cut_backlog_or_a_lagging_subscriber_gets_a_gap_marker() {
        let bus = Arc::new(ProxyUsageBus::default());
        let alice = owner("alice");
        for index in 0..=SESSION_BACKLOG_MAX {
            bus.accept("org", &alice, item("s1", Some(&format!("r{index}"))));
        }
        let mut stream = Box::pin(bus.stream("org", "s1", Some("alice".into()), false));
        let first = take(&mut stream, 2).await;
        assert_eq!(
            ids(&first),
            vec!["<gap>", "r1"],
            "the backlog was cut by one"
        );

        // A subscriber of another session of the same organization...
        bus.accept("org", &alice, item("s2", Some("before")));
        let mut lagging = Box::pin(bus.stream("org", "s2", Some("alice".into()), false));
        assert_eq!(ids(&take(&mut lagging, 1).await), vec!["before"]);
        // ... is not made to lag by another organization's burst...
        for index in 0..(LIVE_CAPACITY * 2) {
            bus.accept("other-org", &alice, item("x", Some(&format!("o{index}"))));
        }
        bus.accept("org", &alice, item("s2", Some("after-other")));
        assert_eq!(ids(&take(&mut lagging, 1).await), vec!["after-other"]);
        // ... but is told when its own organization's burst overruns it.
        for index in 0..(LIVE_CAPACITY * 2) {
            bus.accept("org", &alice, item("s1", Some(&format!("burst{index}"))));
        }
        bus.accept("org", &alice, item("s2", Some("late")));
        let after = take(&mut lagging, 4).await;
        assert_eq!(ids(&after), vec!["<gap>", "before", "after-other", "late"]);
    }

    #[test]
    fn the_total_bound_refuses_rather_than_evicting_another_organization() {
        let bus = ProxyUsageBus::default();
        let alice = owner("alice");
        assert_eq!(
            bus.accept("org", &alice, item("s1", Some("r"))),
            Accepted::Attached
        );
        // Fill the bus's accounting to its bound (no need to allocate it).
        bus.lock().bytes = TOTAL_BYTES_MAX;
        assert_eq!(
            bus.accept("org2", &alice, item("s1", Some("r"))),
            Accepted::NoRoom
        );
        assert!(bus.owner_of("org", "s1").is_some());
    }
    fn stored_binding(session: &str, user: &str, last_item_at_ms: i64) -> ProxyUsageBinding {
        ProxyUsageBinding {
            org_id: "org".into(),
            ah_session_id: session.into(),
            user_id: Some(user.into()),
            device_id: format!("dev-{user}"),
            capture_session_id: "cs-stored".into(),
            last_item_at_ms,
        }
    }

    /// LRC-AREQ1, "A binding outlasts a hub restart": a reloaded binding is
    /// dated by its stored time. One 23 hours old is bound to its owner, and
    /// survives the expiry sweep of the next item although it predates the
    /// bus; one past its day is not bound.
    #[test]
    fn a_reloaded_binding_keeps_its_owner_and_its_age() {
        let bus = ProxyUsageBus::default();
        let now = wall_ms();
        let hour = 60 * 60 * 1000;
        assert!(bus.restore(stored_binding("s1", "alice", now - 23 * hour), now));
        assert!(!bus.restore(stored_binding("s2", "alice", now - 25 * hour), now));
        assert_eq!(bus.owner_of("org", "s1"), Some(owner("alice")));
        assert_eq!(bus.owner_of("org", "s2"), None);
        assert_eq!(
            bus.capture_session_of("org", "s1").as_deref(),
            Some("cs-stored")
        );
        // An item for another session runs the expiry sweep.
        assert_eq!(
            bus.accept("org", &owner("bob"), item("s3", None)),
            Accepted::Attached
        );
        assert_eq!(
            bus.owner_of("org", "s1"),
            Some(owner("alice")),
            "still within its day"
        );
        // Another owner's item is refused; the owner's own attaches.
        assert_eq!(
            bus.accept("org", &owner("bob"), item("s1", Some("r1"))),
            Accepted::OtherOwner
        );
        assert_eq!(
            bus.accept("org", &owner("alice"), item("s1", Some("r2"))),
            Accepted::Attached
        );
        // A reloaded binding's row is current, so it is not written again
        // until its owner posts; then its newer time is.
        assert!(bus.restore(stored_binding("s4", "alice", now - hour), now));
        assert!(matches!(bus.row_state("org", "s4"), RowState::Current));
        let RowState::Write(due) = bus.row_state("org", "s1") else {
            panic!("an hour-old stored time is due");
        };
        assert!(due.binding().last_item_at_ms >= now, "{:?}", due.binding());
        assert!(pending(&bus).contains(&"s1".to_string()), "and pending");
    }

    /// The sessions whose rows are pending, sorted (the organization is "org"
    /// throughout).
    fn pending(bus: &ProxyUsageBus) -> Vec<String> {
        let mut ids: Vec<String> = bus.lock().pending.iter().map(|(_, id)| id.clone()).collect();
        ids.sort();
        ids
    }

    /// The writer's view of one row, as `(user, capture session)` to write,
    /// "current", or "unbound".
    fn row(bus: &ProxyUsageBus, session: &str) -> String {
        match bus.row_state("org", session) {
            RowState::Write(due) => format!(
                "write {}/{}",
                due.binding().user_id.as_deref().unwrap_or("-"),
                due.binding().capture_session_id
            ),
            RowState::Current => "current".into(),
            RowState::Unbound => "unbound".into(),
        }
    }

    /// A binding's row is pending when it is made, and again when its capture
    /// session changes or another owner takes the session over, but not on
    /// each item. A write of the old owner's binding reported after a takeover
    /// does not count for the new one.
    #[test]
    fn a_bindings_row_is_due_when_made_or_changed_not_on_each_item() {
        let bus = ProxyUsageBus::default();
        assert_eq!(row(&bus, "s1"), "unbound", "no binding, no row");
        bus.accept("org", &owner("alice"), item("s1", None));
        assert_eq!(pending(&bus), ["s1"]);
        let RowState::Write(due) = bus.row_state("org", "s1") else {
            panic!("a new binding is due");
        };
        assert_eq!(row(&bus, "s1"), "write alice/cs-1");
        bus.take_pending();
        bus.binding_stored(&due);
        bus.accept("org", &owner("alice"), item("s1", Some("r1")));
        assert_eq!(row(&bus, "s1"), "current", "an item within the refresh");
        assert!(pending(&bus).is_empty(), "nothing pending for it");
        let mut moved = item("s1", Some("r2"));
        moved.capture_session_id = "cs-2".into();
        bus.accept("org", &owner("alice"), moved);
        assert_eq!(pending(&bus), ["s1"], "a new capture session");
        let RowState::Write(due) = bus.row_state("org", "s1") else {
            panic!("a new capture session is due");
        };
        // The launcher takes the session over before alice's write is reported.
        bus.accept_with("org", &owner("launcher"), item("s1", None), true);
        bus.binding_stored(&due);
        assert_eq!(
            row(&bus, "s1"),
            "write launcher/cs-1",
            "the new owner's row is due"
        );
    }

    /// The row of a binding that leaves the bus is pending, and the writer
    /// finds it unbound (to delete): one its owner's quota evicted, and one
    /// that expired, found by the writer's own sweep when no item arrives.
    #[test]
    fn a_binding_that_leaves_the_bus_has_its_row_deleted() {
        let bus = ProxyUsageBus::default();
        let now = wall_ms();
        let hour = 60 * 60 * 1000;
        // Expires in about three seconds.
        let almost_a_day = ttl_ms() - 3_000;
        assert!(bus.restore(stored_binding("old", "bob", now - almost_a_day), now));
        for index in 0..OWNER_SESSIONS_MAX {
            let at = now - hour + index as i64;
            assert!(bus.restore(stored_binding(&format!("s{index}"), "alice", at), now));
        }
        bus.take_pending();
        bus.accept("org", &owner("alice"), item("new", None));
        assert_eq!(row(&bus, "s0"), "unbound", "evicted by alice's quota");
        assert!(
            pending(&bus).contains(&"s0".to_string()),
            "{:?}",
            pending(&bus)
        );
        assert!(pending(&bus).contains(&"new".to_string()));
        bus.take_pending();
        std::thread::sleep(Duration::from_millis(3_100));
        bus.expire_now();
        assert_eq!(pending(&bus), ["old"], "expired with no item arriving");
        assert_eq!(row(&bus, "old"), "unbound");
    }

    /// Reloading counts each binding against its owner's quota like a new
    /// one, oldest first: an owner with more stored bindings than its quota
    /// keeps its newest.
    #[test]
    fn reloading_keeps_an_owners_newest_bindings_within_its_quota() {
        let bus = ProxyUsageBus::default();
        let now = wall_ms();
        for index in 0..=OWNER_SESSIONS_MAX {
            let at = now - 60_000 + index as i64;
            assert!(bus.restore(stored_binding(&format!("s{index}"), "alice", at), now));
        }
        assert_eq!(bus.owner_of("org", "s0"), None, "the oldest made room");
        assert_eq!(bus.owner_of("org", "s1"), Some(owner("alice")));
        assert_eq!(
            bus.owner_of("org", &format!("s{OWNER_SESSIONS_MAX}")),
            Some(owner("alice"))
        );
    }
}
