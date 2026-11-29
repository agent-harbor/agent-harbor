// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The ended-card cache (Hub Hot-Path Performance HHP-M3, (b2);
//! `specs/REST-Service/API.md` § Hot-path performance architecture).
//!
//! A watch card of a session the roster holds no topic for reads its card
//! row ([`crate::wait_state::card_row_of`]): one coalesced read on the read
//! pool for its first open, and one per tick of its stream. A dashboard
//! shows recently ended sessions, whose cards keep reading rows that rarely
//! change. This cache keeps the card row of an ENDED session (a terminal
//! status) once read, slim, so a card's later opens and its stream's ticks
//! read nothing; its cost comes from the cached row's stored usage fold, as
//! from a read one.
//!
//! **What an entry holds.** What the card and the by-id checks use: the
//! stored status, end time, organization and team, the wait row without
//! its fold (`fold` empty; readers of an ended row never parse it, see
//! below), and the stored usage fold, which is the totals alone
//! (`recording_summaries`' `StoredUsageFold`: a file identity, an offset and
//! the totals, about 200 bytes; the request window is the `usage_window`
//! column, which a card row never reads). Kept as is, the card's cost is
//! computed from the cached row exactly as from a read one, with no second
//! path that could disagree. Also the session's launcher on record, once a
//! read asked for it ([`launcher`]): written once with the session, it never
//! changes. About 0.5-2 KB each, the wait row's question text being the
//! largest field; [`ENDED_CARDS_MAX`] entries are at most a few MB. Only a
//! row whose wait row agrees with the session's status (no drift) is
//! cached: a drifted row is re-projected by parsing its fold
//! ([`crate::wait_state::awaits_from`]), and stays on the read path.
//!
//! **Nothing is assumed final.** An ended session's row can still change:
//! a resume (`session_delivery_operations` moves it to `resuming`), a late
//! fold or usage post, the wait row's drift catch-up or backfill, a team
//! move, a delete. So an entry is dropped (never updated: the next read
//! reads the row again) by:
//! - the in-process writers that announce a write, at once, when the write
//!   changes what the card shows: the store's session writes through the
//!   lifecycle journal's roster feed ([`crate::roster::session_written`]:
//!   a changed status, organization or team, [`session_row_written`]), the
//!   recording summaries' writer ([`crate::roster::recording_folded`]: a
//!   changed usage fold, [`summary_written`]), every wait-row write
//!   (`SessionWaitStateStore::upsert_in_tx`'s hook) and every install of a
//!   collected write ([`crate::wait_state::install_writes`]): a changed
//!   projection, [`wait_written`]), and a delete
//!   ([`crate::roster::session_removed`], always). A write that leaves the
//!   card as it was (a startup rewrite of the same fold, a backfill of the
//!   same wait row) keeps the entry, counted as unchanged by its writer;
//! - every other write, within one poll of the database's watcher
//!   ([`crate::wait_facts_watch`]): it reads `PRAGMA data_version`, which
//!   moves on every other connection's commit, this process's pool
//!   connections included, and compares the cached rows with the table
//!   ([`compare`]). That covers the writers that announce nothing: the raw
//!   `UPDATE sessions` statements (`session_delivery_operations`' resume
//!   transitions, the startup reconciler's interrupted marking in
//!   `ah-local-db`'s `models.rs`, `handlers::sessions`' team and parent
//!   moves), `SessionWaitStateStore::mark_partial_in_tx` and the wait row's
//!   deletes, the recording summaries' usage-fold reset, and other
//!   processes.
//!
//! A read races a drop: a write committed after the card row was read and
//! before it is cached would leave the cache behind. Each drop raises its
//! session's drop generation ([`drop_generation`]); a fill made with a
//! generation read before the row does nothing when it moved.
//!
//! **No watcher, no cache.** The cache answers and fills only for a
//! database whose watcher runs ([`set_watched`]): on PostgreSQL, on a
//! database with no file, or after the watcher failed, cards read as
//! before.
//!
//! Counters: `ah_hub_ended_cards_lookups_total{result="hit"|"miss"}`,
//! `ah_hub_ended_cards_dropped_total{reason}`, where the reason names the
//! writer (`write_wait_row`, `write_summary`, `write_session_row`, `delete`)
//! or `other_connection`, `evicted`, `watcher_failed`;
//! `ah_hub_ended_cards_unchanged_writes_total{writer="wait_row"|"summary"|"session_row"}`
//! (writes that kept the entry); and the gauge `ah_hub_ended_cards_entries`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use ah_local_db::SessionCardRow;
use ah_rest_api_contract::SessionStatus;

/// The most ended cards one database keeps; the least recently used is
/// evicted beyond it.
pub(crate) const ENDED_CARDS_MAX: usize = 4096;

/// How many drop generations there are: a session's is its id's hash modulo
/// this. Two sessions sharing one only refuse each other's fills.
const DROP_BUCKETS: usize = 4096;

struct Entry {
    /// The slim card row (the wait row without its fold).
    card: Arc<SessionCardRow>,
    /// The session's launcher on record in an organization, once a read
    /// asked for it: `(org_id, launcher)`.
    launcher: Option<(String, Option<String>)>,
    /// When the entry was last used (the scope's use counter).
    used: u64,
}

#[derive(Default)]
struct Scope {
    /// Whether the database's watcher runs: the cache answers only then.
    watched: bool,
    entries: HashMap<String, Entry>,
    /// The entries filled since the watcher last compared them: compared on
    /// its next tick whether or not `data_version` moved, since a write by
    /// another connection between their read and their fill may have moved
    /// it before they were there to compare.
    unverified: std::collections::HashSet<String>,
    uses: u64,
}

static SCOPES: std::sync::LazyLock<Mutex<HashMap<usize, Scope>>> =
    std::sync::LazyLock::new(Default::default);

static DROPS: [AtomicU64; DROP_BUCKETS] = [const { AtomicU64::new(0) }; DROP_BUCKETS];

fn scopes() -> MutexGuard<'static, HashMap<usize, Scope>> {
    SCOPES.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn bucket(session_id: &str) -> &'static AtomicU64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    session_id.hash(&mut hasher);
    &DROPS[(hasher.finish() as usize) % DROP_BUCKETS]
}

fn entries_gauge(scopes: &HashMap<usize, Scope>) {
    let entries = scopes.values().map(|scope| scope.entries.len()).sum::<usize>();
    ah_hub_metrics::hub().ended_cards_entries.with(&[]).set(entries as f64);
}

/// `session_id`'s drop generation: read it before reading the card row,
/// and pass it to [`fill`].
pub(crate) fn drop_generation(session_id: &str) -> u64 {
    bucket(session_id).load(Ordering::Acquire)
}

/// The database `scope`'s watcher runs (`true`) or stopped (`false`, every
/// entry dropped: without a watcher nothing is cached).
pub(crate) fn set_watched(scope: usize, watched: bool) {
    let mut scopes = scopes();
    let entry = scopes.entry(scope).or_default();
    entry.watched = watched;
    if !watched {
        let dropped = entry.entries.len() as u64;
        entry.entries.clear();
        entry.unverified.clear();
        if dropped > 0 {
            ah_hub_metrics::hub()
                .ended_cards_dropped_total
                .with(&["watcher_failed"])
                .add(dropped);
        }
    }
    entries_gauge(&scopes);
}

/// Whether the database `scope`'s watcher runs (the tests wait for it).
#[cfg(test)]
pub(crate) fn watched(scope: usize) -> bool {
    scopes().get(&scope).is_some_and(|scope| scope.watched)
}

/// `session_id`'s cached ended card in organization `org_id`, when the
/// cache holds it (counted as a hit or a miss).
pub(crate) fn lookup(scope: usize, org_id: &str, session_id: &str) -> Option<Arc<SessionCardRow>> {
    let mut scopes = scopes();
    let scope = scopes.get_mut(&scope).filter(|scope| scope.watched)?;
    scope.uses += 1;
    let uses = scope.uses;
    let hit = scope
        .entries
        .get_mut(session_id)
        .filter(|entry| entry.card.org_id.as_deref().is_none_or(|org| org == org_id))
        .map(|entry| {
            entry.used = uses;
            Arc::clone(&entry.card)
        });
    ah_hub_metrics::hub()
        .ended_cards_lookups_total
        .with(&[if hit.is_some() { "hit" } else { "miss" }])
        .inc();
    hit
}

/// Whether `row` may be cached: an ended session whose wait row agrees with
/// its status.
fn cacheable(row: &SessionCardRow) -> bool {
    let ended =
        SessionStatus::from_wire_str(&row.status).is_some_and(|status| status.is_terminal());
    let agrees = row
        .wait
        .as_ref()
        .is_none_or(|wait| wait.status.as_deref() == Some(row.status.as_str()));
    ended && agrees
}

/// Cache `row` (read with drop generation `generation`) when its session
/// ended, the database is watched, and no write dropped the session since
/// the generation was read.
pub(crate) fn fill(scope: usize, row: &SessionCardRow, generation: u64) {
    if !cacheable(row) {
        return;
    }
    let mut slim = row.clone();
    if let Some(wait) = slim.wait.as_mut() {
        wait.fold = String::new();
    }
    let mut scopes = scopes();
    let Some(entries) = scopes.get_mut(&scope).filter(|scope| scope.watched) else {
        return;
    };
    // Checked under the lock every drop takes, so a drop either ran before
    // (the generation moved) or runs after (and removes this entry).
    if drop_generation(&row.session_id) != generation {
        return;
    }
    entries.uses += 1;
    let used = entries.uses;
    entries.unverified.insert(row.session_id.clone());
    entries.entries.insert(
        row.session_id.clone(),
        Entry {
            card: Arc::new(slim),
            launcher: None,
            used,
        },
    );
    if entries.entries.len() > ENDED_CARDS_MAX {
        if let Some(oldest) = entries
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.used)
            .map(|(id, _)| id.clone())
        {
            entries.entries.remove(&oldest);
            entries.unverified.remove(&oldest);
            ah_hub_metrics::hub().ended_cards_dropped_total.with(&["evicted"]).inc();
        }
    }
    entries_gauge(&scopes);
}

/// An in-process write of `session_id` by `writer`: its drop generation is
/// raised (a fill whose read predates the write is refused), and its cached
/// card, in every database, is dropped unless `unchanged` says the write
/// left it as it was.
fn written(
    session_id: &str,
    writer: &'static str,
    reason: &'static str,
    unchanged: impl Fn(&SessionCardRow) -> bool,
) {
    let mut scopes = scopes();
    bucket(session_id).fetch_add(1, Ordering::AcqRel);
    let (mut kept, mut dropped) = (false, false);
    for scope in scopes.values_mut() {
        let Some(entry) = scope.entries.get(session_id) else {
            continue;
        };
        if unchanged(&entry.card) {
            kept = true;
        } else {
            scope.entries.remove(session_id);
            scope.unverified.remove(session_id);
            dropped = true;
        }
    }
    if kept {
        ah_hub_metrics::hub().ended_cards_unchanged_writes_total.with(&[writer]).inc();
    }
    if dropped {
        ah_hub_metrics::hub().ended_cards_dropped_total.with(&[reason]).inc();
        entries_gauge(&scopes);
    }
}

/// The store deleted `session_id`: its cached card is dropped.
pub(crate) fn dropped(session_id: &str) {
    written(session_id, "delete", "delete", |_| false);
}

/// `record` was written as `session_id`'s wait row (the upsert hook, or the
/// install of a collected write): the cached card is dropped unless its wait
/// row says the same (every column but the fold, `version` and
/// `updated_at`).
pub(crate) fn wait_written(record: &ah_local_db::SessionWaitStateRecord) {
    written(&record.session_id, "wait_row", "write_wait_row", |card| {
        card.wait.as_ref().is_some_and(|wait| wait.same_projection(record))
    });
}

/// The recording summary of `session_id` was written with `usage_fold`
/// (`None` for a removed summary): the cached card is dropped unless its
/// stored usage fold is the same.
pub(crate) fn summary_written(session_id: &str, removed: bool, usage_fold: Option<&str>) {
    written(session_id, "summary", "write_summary", |card| {
        !removed && card.usage_fold.as_deref() == usage_fold
    });
}

/// The store wrote `session_id`'s row with `status`, organization `org_id`
/// and owning `team` (`None`: the writer did not say): the cached card is
/// dropped unless those are what it shows. A resume, a team move or an end
/// of another kind changes one of them.
pub(crate) fn session_row_written(
    session_id: &str,
    status: &SessionStatus,
    org_id: Option<&str>,
    team: Option<Option<&str>>,
) {
    written(session_id, "session_row", "write_session_row", |card| {
        // The organization is compared only when both name one (a public
        // session of a single-user server may carry none); a move to another
        // organization is the watcher's to see within a poll.
        let same_org = match (card.org_id.as_deref(), org_id) {
            (Some(cached), Some(written)) => cached == written,
            _ => true,
        };
        SessionStatus::from_wire_str(&card.status).as_ref() == Some(status)
            && same_org
            && team.is_none_or(|team| card.team_id.as_deref() == team)
    });
}

/// `session_id`'s launcher on record in organization `org_id`, when its
/// ended card is cached with it (`Some(None)`: it records none).
pub(crate) fn launcher(scope: usize, org_id: &str, session_id: &str) -> Option<Option<String>> {
    let scopes = scopes();
    let scope = scopes.get(&scope).filter(|scope| scope.watched)?;
    let (org, launcher) = scope.entries.get(session_id)?.launcher.as_ref()?;
    (org == org_id).then(|| launcher.clone())
}

/// Keep `session_id`'s launcher on record in organization `org_id` with its
/// cached ended card, when there is one (a launcher never changes; it goes
/// with the entry).
pub(crate) fn remember_launcher(
    scope: usize,
    org_id: &str,
    session_id: &str,
    launcher: Option<String>,
) {
    let mut scopes = scopes();
    if let Some(entry) = scopes
        .get_mut(&scope)
        .filter(|scope| scope.watched)
        .and_then(|scope| scope.entries.get_mut(session_id))
    {
        entry.launcher = Some((org_id.to_string(), launcher));
    }
}

/// The sessions whose cached cards the database `scope`'s watcher compares
/// on this tick: all of them when `data_version` `moved`, else the ones
/// filled since it last compared them.
pub(crate) fn ids_due(scope: usize, moved: bool) -> Vec<String> {
    let scopes = scopes();
    let mut ids = scopes
        .get(&scope)
        .map(|scope| {
            if moved {
                scope.entries.keys().cloned().collect::<Vec<_>>()
            } else {
                scope.unverified.iter().cloned().collect::<Vec<_>>()
            }
        })
        .unwrap_or_default();
    ids.sort_unstable();
    ids
}

/// Compare the database `scope`'s cached cards with `stored` (the card
/// rows as the watcher read them, [`ah_local_db::SessionWaitStateStore::card_marks`],
/// of the ids [`ids_due`] gave), and drop every one the table contradicts: a
/// changed status, end time, organization or team, a changed wait row
/// (every column but the fold, `version` and `updated_at`), a changed
/// stored usage fold, or a row that is gone. Returns how many it dropped.
pub(crate) fn compare(scope: usize, ids: &[String], stored: &[SessionCardRow]) -> usize {
    let stored = stored
        .iter()
        .map(|row| (row.session_id.as_str(), row))
        .collect::<HashMap<_, _>>();
    let mut scopes = scopes();
    let Some(entries) = scopes.get_mut(&scope) else {
        return 0;
    };
    let mut dropped = 0;
    for id in ids {
        entries.unverified.remove(id);
        let Some(entry) = entries.entries.get(id) else {
            continue;
        };
        let same = stored.get(id.as_str()).is_some_and(|now| same_card(&entry.card, now));
        if !same {
            entries.entries.remove(id);
            bucket(id).fetch_add(1, Ordering::AcqRel);
            dropped += 1;
        }
    }
    if dropped > 0 {
        ah_hub_metrics::hub()
            .ended_cards_dropped_total
            .with(&["other_connection"])
            .add(dropped as u64);
        entries_gauge(&scopes);
    }
    dropped
}

fn same_card(cached: &SessionCardRow, now: &SessionCardRow) -> bool {
    cached.status == now.status
        && cached.ended_at == now.ended_at
        && cached.org_id == now.org_id
        && cached.team_id == now.team_id
        && cached.usage_fold == now.usage_fold
        && match (&cached.wait, &now.wait) {
            (None, None) => true,
            (Some(cached), Some(now)) => cached.same_projection(now),
            _ => false,
        }
}

#[cfg(test)]
#[path = "ended_cards_tests.rs"]
mod tests;
