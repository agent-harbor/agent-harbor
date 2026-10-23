// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Last-writer-wins conflict resolution keyed to the **AH-Managed Agent Homes**
//! freshness fields.
//!
//! When the same credential object is edited on two devices, the platform's
//! optimistic-concurrency layer (`ah-vault-sync`, Pass A) orders the *writes* but
//! cannot decide which *credential* is authoritative — it never sees plaintext.
//! That decision is made here, on the client, after decrypting both candidates,
//! using the same freshness rules `ah-credentials` applies to AH-managed agent
//! homes (see
//! `specs/Credentials-Management.md#ah-managed-agent-homes-and-subscription-token-refresh`
//! and `specs/Platform-Login-and-Credential-Sync.md` §"Sync Protocol"):
//! a token refreshed on one executor must propagate as the authoritative copy.
//!
//! ## Freshness signal precedence
//!
//! For a credential, the *fresher* candidate is the one whose authoritative
//! moment is later. We read that moment from the decrypted registry payload
//! (the exact JSON `ah-credentials` writes to `keys/{account}/{agent}.json`),
//! preferring the strongest explicit signal and degrading gracefully:
//!
//! 1. **`last_refresh`** — the moment the token was last (re)minted. This is the
//!    most direct "which copy was refreshed last" signal, so it wins when
//!    present on either side.
//! 2. **`expiresAt` / `expires_at`** — the token's expiry. A freshly refreshed
//!    token has a later expiry, so a later `expiresAt` means the newer token.
//!    (`expiresAt` is the on-disk camelCase spelling; `expires_at` is the
//!    snake_case telemetry spelling — both are accepted.)
//! 3. **mtime fallback** — when neither side carries a usable timestamp, the
//!    object's local modification time (carried alongside the candidate) breaks
//!    the tie, mirroring `ah-credentials`' filesystem-mtime fallback.
//!
//! The two signals are compared independently and *symmetrically*: we never
//! mix a `last_refresh` on one side against an `expiresAt` on the other, because
//! they measure different moments. We compare like-with-like, in the precedence
//! order above, and only fall through to the next signal when the current one is
//! absent or equal on both sides.

use chrono::{DateTime, Utc};

/// Which side of a conflict a resolver chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Winner {
    /// The local candidate is authoritative.
    Local,
    /// The remote candidate is authoritative.
    Remote,
}

/// A credential candidate in a conflict: its decrypted registry payload bytes
/// plus the object's local modification time (Unix seconds) used as the
/// last-resort tie-breaker.
#[derive(Debug, Clone)]
pub struct Candidate {
    /// The decrypted registry payload (`keys/{account}/{agent}.json` bytes).
    pub plaintext: Vec<u8>,
    /// The object's modification time in Unix seconds, for the mtime fallback.
    /// `None` when unknown (e.g. a freshly fetched remote object whose mtime we
    /// do not track); treated as the epoch so an explicitly-timestamped or
    /// known-mtime side wins over an unknown one.
    pub mtime_unix: Option<i64>,
}

impl Candidate {
    /// Build a candidate from decrypted bytes with an explicit mtime.
    pub fn new(plaintext: Vec<u8>, mtime_unix: Option<i64>) -> Self {
        Self {
            plaintext,
            mtime_unix,
        }
    }

    /// Parse the `last_refresh` field (RFC3339), if present + parseable.
    fn last_refresh(&self) -> Option<DateTime<Utc>> {
        parse_field(&self.plaintext, &["last_refresh"])
    }

    /// Whether the payload is a holder tombstone: a top-level `"tombstone":
    /// true` (a registry-credential envelope with no credential).
    pub fn is_tombstone(&self) -> bool {
        serde_json::from_slice::<serde_json::Value>(&self.plaintext)
            .ok()
            .and_then(|value| value.get("tombstone").and_then(serde_json::Value::as_bool))
            .unwrap_or(false)
    }

    /// The removal time of a deletion tombstone (top-level `deleted_at`),
    /// if this payload is one.
    fn deleted_at(&self) -> Option<DateTime<Utc>> {
        parse_field(&self.plaintext, &["deleted_at"])
    }

    /// When the account this envelope describes was created
    /// (`account.created`), the moment that tells a re-created account from
    /// a stale copy of a removed one.
    fn account_created(&self) -> Option<DateTime<Utc>> {
        let value: serde_json::Value = serde_json::from_slice(&self.plaintext).ok()?;
        let text = value.get("account")?.get("created")?.as_str()?;
        DateTime::parse_from_rfc3339(text).ok().map(|dt| dt.with_timezone(&Utc))
    }

    /// Parse the expiry field (`expiresAt` or `expires_at`), if present.
    fn expires_at(&self) -> Option<DateTime<Utc>> {
        parse_field(&self.plaintext, &["expiresAt", "expires_at"])
    }
}

/// Resolve a conflict between a `local` and `remote` candidate, returning which
/// side is authoritative under the freshness rules. Last-writer-wins: the
/// fresher token wins.
///
/// Precedence: `last_refresh` → `expiresAt`/`expires_at` → mtime. At each level
/// a strictly-later value wins; ties (equal or both-absent) fall through to the
/// next level. If everything ties, `remote` wins (the server-ordered copy is the
/// stable choice, so re-running the resolver is idempotent and a no-op pull does
/// not thrash the local copy).
pub fn resolve(local: &Candidate, remote: &Candidate) -> Winner {
    // 0. A holder tombstone (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § Sync of held
    //    logins) always beats a sealed copy: a single holder took custody,
    //    and reviving the copy it replaced would hand the rotating token to
    //    every device again. A deletion tombstone beats any copy of the account
    //    created before the removal (Self-Hosted-Fleet G9c). Two tombstones fall
    //    through to freshness.
    match (local.is_tombstone(), remote.is_tombstone()) {
        (true, false) => {
            return tombstone_vs_live(local.deleted_at(), remote, Winner::Local, Winner::Remote);
        }
        (false, true) => {
            return tombstone_vs_live(remote.deleted_at(), local, Winner::Remote, Winner::Local);
        }
        _ => {}
    }
    // 1. last_refresh — the most direct "refreshed last" signal.
    if let Some(w) = compare_opt(local.last_refresh(), remote.last_refresh()) {
        return w;
    }
    // 2. expiry — a later expiry implies a newer token.
    if let Some(w) = compare_opt(local.expires_at(), remote.expires_at()) {
        return w;
    }
    // 3. mtime fallback.
    let lm = local.mtime_unix.unwrap_or(i64::MIN);
    let rm = remote.mtime_unix.unwrap_or(i64::MIN);
    if lm > rm {
        return Winner::Local;
    }
    if rm > lm {
        return Winner::Remote;
    }
    // Total tie: prefer the server-ordered (remote) copy for idempotence.
    Winner::Remote
}

/// A tombstone against a live copy. A holder tombstone always wins. A deletion
/// tombstone wins unless the live copy's account was created AFTER the removal
/// (the operator re-added the name), which is the only way a removed account
/// comes back through sync; a refresh of an old copy never revives it.
fn tombstone_vs_live(
    deleted_at: Option<DateTime<Utc>>,
    live: &Candidate,
    tombstone_side: Winner,
    live_side: Winner,
) -> Winner {
    match (deleted_at, live.account_created()) {
        (Some(deleted), Some(created)) if created > deleted => live_side,
        _ => tombstone_side,
    }
}

/// Compare two optional timestamps. Returns the winner when one is strictly
/// later (a present value always beats an absent one); `None` when both are
/// absent or exactly equal, so the caller falls through to the next signal.
fn compare_opt(local: Option<DateTime<Utc>>, remote: Option<DateTime<Utc>>) -> Option<Winner> {
    match (local, remote) {
        (Some(l), Some(r)) => {
            if l > r {
                Some(Winner::Local)
            } else if r > l {
                Some(Winner::Remote)
            } else {
                None
            }
        }
        (Some(_), None) => Some(Winner::Local),
        (None, Some(_)) => Some(Winner::Remote),
        (None, None) => None,
    }
}

/// Pull the first present, parseable RFC3339 timestamp from the payload JSON,
/// trying each candidate key in order. Non-JSON payloads or absent/garbage
/// fields simply yield `None` (the resolver then degrades to the next signal).
fn parse_field(plaintext: &[u8], keys: &[&str]) -> Option<DateTime<Utc>> {
    let value: serde_json::Value = serde_json::from_slice(plaintext).ok()?;
    for key in keys {
        if let Some(s) = value.get(*key).and_then(|v| v.as_str()) {
            if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
                return Some(dt.with_timezone(&Utc));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a registry-style payload with optional freshness fields.
    fn payload(last_refresh: Option<&str>, expires_at: Option<&str>) -> Vec<u8> {
        let mut obj = serde_json::Map::new();
        obj.insert("agent".into(), "codex".into());
        obj.insert("account".into(), "work".into());
        if let Some(lr) = last_refresh {
            obj.insert("last_refresh".into(), lr.into());
        }
        if let Some(ea) = expires_at {
            obj.insert("expiresAt".into(), ea.into());
        }
        serde_json::to_vec(&serde_json::Value::Object(obj)).expect("payload serializes")
    }

    /// A holder tombstone beats a sealed copy whatever the copy's freshness,
    /// in both directions; two tombstones resolve by freshness.
    #[test]
    fn holder_tombstone_always_wins_a_conflict() {
        let copy = Candidate::new(payload(Some("2099-01-01T00:00:00Z"), None), Some(i64::MAX));
        let tombstone = |refresh: &str| {
            Candidate::new(
                serde_json::to_vec(&serde_json::json!({
                    "format": "ah-registry-credential/v1",
                    "tombstone": true,
                    "credential": null,
                    "last_refresh": refresh,
                }))
                .expect("json"),
                None,
            )
        };
        let old = tombstone("2026-01-01T00:00:00Z");
        let new = tombstone("2026-02-01T00:00:00Z");
        assert!(old.is_tombstone() && !copy.is_tombstone());
        assert_eq!(resolve(&old, &copy), Winner::Local);
        assert_eq!(resolve(&copy, &old), Winner::Remote);
        assert_eq!(resolve(&new, &old), Winner::Local);
        assert_eq!(resolve(&old, &new), Winner::Remote);
    }

    /// test_sync_conflict_resolves_by_freshness — two versions of the SAME
    /// credential resolve to the fresher one under each freshness signal, in both
    /// directions:
    ///
    /// 1. explicit `last_refresh`: the later refresh wins (local- and remote-fresh);
    /// 2. `expiresAt`/`expires_at` (no `last_refresh`): the later expiry wins,
    ///    including the snake_case spelling;
    /// 3. mtime fallback (no timestamps at all): the later mtime wins;
    /// 4. precedence: `last_refresh` overrides a contradictory `expiresAt`.
    #[test]
    fn test_sync_conflict_resolves_by_freshness() {
        // --- 1. last_refresh decides, both directions ------------------------
        let older = Candidate::new(
            payload(Some("2026-06-15T08:00:00Z"), Some("2026-12-31T00:00:00Z")),
            Some(100),
        );
        let newer = Candidate::new(
            payload(Some("2026-06-16T09:30:00Z"), Some("2026-12-31T00:00:00Z")),
            Some(50),
        );
        // local newer -> Local wins (even though its mtime is older: explicit
        // last_refresh dominates the mtime fallback).
        assert_eq!(
            resolve(&newer, &older),
            Winner::Local,
            "local last_refresh newer"
        );
        // remote newer -> Remote wins (the symmetric direction).
        assert_eq!(
            resolve(&older, &newer),
            Winner::Remote,
            "remote last_refresh newer"
        );

        // --- 2. expiresAt decides when last_refresh is absent ----------------
        let exp_old = Candidate::new(payload(None, Some("2026-10-01T00:00:00Z")), Some(0));
        let exp_new = Candidate::new(payload(None, Some("2027-01-01T00:00:00Z")), Some(0));
        assert_eq!(
            resolve(&exp_new, &exp_old),
            Winner::Local,
            "local later expiresAt wins"
        );
        assert_eq!(
            resolve(&exp_old, &exp_new),
            Winner::Remote,
            "remote later expiresAt wins"
        );

        // snake_case `expires_at` spelling is also honoured.
        let snake_old: Vec<u8> = serde_json::to_vec(&serde_json::json!({
            "expires_at": "2026-01-01T00:00:00Z"
        }))
        .unwrap();
        let snake_new: Vec<u8> = serde_json::to_vec(&serde_json::json!({
            "expires_at": "2026-02-01T00:00:00Z"
        }))
        .unwrap();
        assert_eq!(
            resolve(
                &Candidate::new(snake_new, None),
                &Candidate::new(snake_old, None)
            ),
            Winner::Local,
            "snake_case expires_at parsed"
        );

        // --- 3. mtime fallback when no timestamps are present ----------------
        let no_ts_local = Candidate::new(payload(None, None), Some(200));
        let no_ts_remote = Candidate::new(payload(None, None), Some(100));
        assert_eq!(
            resolve(&no_ts_local, &no_ts_remote),
            Winner::Local,
            "local later mtime wins as fallback"
        );
        assert_eq!(
            resolve(&no_ts_remote, &no_ts_local),
            Winner::Remote,
            "remote later mtime wins as fallback"
        );

        // --- 4. precedence: last_refresh overrides a contradictory expiresAt --
        // Local has the EARLIER expiresAt but the LATER last_refresh; the
        // last_refresh signal (higher precedence) must decide -> Local.
        let local_fresh_refresh = Candidate::new(
            payload(Some("2026-06-20T00:00:00Z"), Some("2026-07-01T00:00:00Z")),
            None,
        );
        let remote_far_expiry = Candidate::new(
            payload(Some("2026-06-10T00:00:00Z"), Some("2030-01-01T00:00:00Z")),
            None,
        );
        assert_eq!(
            resolve(&local_fresh_refresh, &remote_far_expiry),
            Winner::Local,
            "last_refresh takes precedence over expiresAt"
        );

        // --- total tie is stable on the remote (server-ordered) copy ---------
        let tie_a = Candidate::new(payload(None, None), Some(7));
        let tie_b = Candidate::new(payload(None, None), Some(7));
        assert_eq!(
            resolve(&tie_a, &tie_b),
            Winner::Remote,
            "total tie -> remote (idempotent)"
        );
    }

    /// A deletion tombstone (Self-Hosted-Fleet G9c) beats a copy of the account
    /// that predates the removal, whatever that copy's refresh time, and loses
    /// to an account created after it.
    #[test]
    fn deletion_tombstone_beats_older_copies_but_not_a_re_created_account() {
        let tombstone = Candidate::new(
            serde_json::to_vec(&serde_json::json!({
                "format": "ah-registry-credential/v1",
                "tombstone": true,
                "deleted_at": "2026-10-20T10:00:00Z",
                "credential": null,
                "last_refresh": "2026-10-20T10:00:00Z",
            }))
            .unwrap(),
            None,
        );
        let live = |created: &str, refreshed: &str| {
            Candidate::new(
                serde_json::to_vec(&serde_json::json!({
                    "format": "ah-registry-credential/v1",
                    "account": { "name": "work", "created": created },
                    "credential": { "token": "invented" },
                    "last_refresh": refreshed,
                }))
                .unwrap(),
                Some(i64::MAX),
            )
        };
        // An old copy refreshed AFTER the removal does not revive the account.
        let stale = live("2026-10-01T00:00:00Z", "2026-10-21T00:00:00Z");
        assert_eq!(resolve(&stale, &tombstone), Winner::Remote);
        assert_eq!(resolve(&tombstone, &stale), Winner::Local);
        // An account created after the removal wins.
        let recreated = live("2026-10-20T11:00:00Z", "2026-10-20T11:00:00Z");
        assert_eq!(resolve(&recreated, &tombstone), Winner::Local);
        assert_eq!(resolve(&tombstone, &recreated), Winner::Remote);
        // A copy with no readable creation time cannot prove it is newer.
        let unknown = Candidate::new(payload(Some("2026-10-25T00:00:00Z"), None), None);
        assert_eq!(resolve(&unknown, &tombstone), Winner::Remote);
    }
}
