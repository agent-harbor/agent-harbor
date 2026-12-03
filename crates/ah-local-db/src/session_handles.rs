// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session handles (`specs/Session-Handles.md`; migration
//! `20261107000300_session_handles`).
//!
//! A session's handle is its name in a scope, `<qualifier>:<name>`, unique
//! among the live sessions of that scope (SH-AREQ5). Each `session_handles`
//! row binds one name to one session. A binding is **current** until it is
//! released: when another session takes the name over with `--replace`, when
//! a new session claims the name of one that has ended, or when the session
//! is renamed. Released rows stay, so the rows are also the handle's history.
//!
//! A name is claimed when the session's row is written
//! ([`crate::SessionStore::insert_on`] calls [`SessionHandles::claim_for_row`]
//! in the same transaction), from what the session's `runtime_config` asks
//! for ([`HandleRequest::from_runtime_config`]). A session that asks for no
//! name is given a generated one (SH-AREQ3). A child session
//! (`<parent>.<suffix>` whose parent is a session) has no handle of its own
//! (SH-AREQ1).
//!
//! The row of one session is written many times (a detached launch registers
//! twice, status changes upsert it, components that know nothing of the
//! launch write a blank row first). So the claim is decided by the session's
//! binding history, not by the write:
//!
//! - no history: claim (the requested name, else a generated one);
//! - a current generated binding and a write that asks for a name: take the
//!   requested name if it is free, else keep the generated one — the launch
//!   checked the name before it started ([`SessionHandles::live_holder`]), so
//!   losing it here is a race, never a reason to fail the write;
//! - any other history (a current requested binding, or a handle that moved
//!   away): nothing. A superseded session never takes its name back.
//!
//! "Live" is decided when a name is claimed or resolved, not when a session
//! ends: a holder whose `sessions.status` is terminal no longer holds the
//! name, and a claim releases it then (`holder_ended`). So no status
//! transition anywhere has to remember to release a name.
//!
//! In this version only SQLite stores claim handles. The hosted plane's
//! posture for this table (Hosted-Tenant-Isolation.md) is milestone M7.

use ah_domain_types::session_handle::{
    HandleScopeKind, SessionHandle, SessionName, generated_name, qualifier_from_device_name,
    split_child_session_id, this_host_qualifier,
};
use sqlx::Row;

use crate::dialect::portable_conn;

/// The `sessions.runtime_config` key holding the name a launch asked for.
pub const RUNTIME_CONFIG_NAME_KEY: &str = "session_name";
/// The `sessions.runtime_config` key, `true` when the launch passed
/// `--replace`.
pub const RUNTIME_CONFIG_REPLACE_KEY: &str = "session_name_replace";
/// The `sessions.runtime_config` key holding the name conflict policy:
/// absent or `refuse` refuses a held name (a launch), `generate` gives the
/// session a generated name instead (a server registering another machine's
/// session, which never refuses a registration over a name, SH-AREQ5).
pub const RUNTIME_CONFIG_CONFLICT_KEY: &str = "session_name_conflict";

/// How many generated names a claim draws before giving up. With 368,640
/// names per scope, failing this many draws means the scope is all but full.
const GENERATED_NAME_ATTEMPTS: usize = 64;

/// The SQL that is 1 when the joined session `s` has not ended.
fn live_expression() -> String {
    format!(
        "CASE WHEN s.status IN ({}) THEN 0 ELSE 1 END",
        crate::task_operations::TERMINAL_SESSION_STATUSES
    )
}

/// What to do when the requested name is held by a live session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameConflict {
    /// Refuse the claim with [`crate::Error::SessionNameHeld`].
    Refuse,
    /// Give the session a generated name instead.
    Generate,
}

/// The handle a session asks for when its row is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandleRequest {
    /// The kind of scope.
    pub scope: HandleScopeKind,
    /// Which instance of the scope.
    pub qualifier: String,
    /// The name asked for (`--name`), or `None` for a generated one.
    pub name: Option<SessionName>,
    /// Take the name over from the live session holding it (`--replace`).
    pub replace: bool,
    /// What to do when the name is held and `replace` is not set.
    pub on_conflict: NameConflict,
}

impl HandleRequest {
    /// Read the request from a session's `runtime_config` JSON. The scope is
    /// the host: the host the record names (`workspace.host`, which a
    /// server writes for another machine's session), else this machine's
    /// device name, folded as [`qualifier_from_device_name`] folds it. A
    /// stored name that is not a valid name (a hand-edited row) is ignored
    /// rather than failing the write, and a generated name is used.
    pub fn from_runtime_config(runtime_config: Option<&str>) -> Self {
        let config: serde_json::Value = runtime_config
            .and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or(serde_json::Value::Null);
        let qualifier = config
            .get("workspace")
            .and_then(|workspace| workspace.get("host"))
            .and_then(serde_json::Value::as_str)
            .map(qualifier_from_device_name)
            .unwrap_or_else(this_host_qualifier);
        let name = config
            .get(RUNTIME_CONFIG_NAME_KEY)
            .and_then(serde_json::Value::as_str)
            .and_then(|name| SessionName::parse(name).ok());
        let replace = config
            .get(RUNTIME_CONFIG_REPLACE_KEY)
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let on_conflict =
            match config.get(RUNTIME_CONFIG_CONFLICT_KEY).and_then(serde_json::Value::as_str) {
                Some("generate") => NameConflict::Generate,
                _ => NameConflict::Refuse,
            };
        Self {
            scope: HandleScopeKind::Host,
            qualifier,
            name,
            replace,
            on_conflict,
        }
    }
}

/// Why a binding was released.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseReason {
    /// Another session took the name over with `--replace`.
    Replaced,
    /// A new session claimed the name after this session ended.
    HolderEnded,
    /// The session took another name.
    Renamed,
}

impl ReleaseReason {
    /// The reason as the table stores it, and as the REST handle history
    /// shows it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Replaced => "replaced",
            Self::HolderEnded => "holder_ended",
            Self::Renamed => "renamed",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "replaced" => Some(Self::Replaced),
            "holder_ended" => Some(Self::HolderEnded),
            "renamed" => Some(Self::Renamed),
            _ => None,
        }
    }
}

/// One binding of a name to a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandleBinding {
    /// The session holding (or that held) the name.
    pub session_id: String,
    /// The handle.
    pub handle: SessionHandle,
    /// Whether the session asked for the name (`false`: it was generated).
    pub requested: bool,
    /// When the session took the name.
    pub bound_at: String,
    /// When it gave the name up, and why; `None` while current.
    pub released: Option<(String, ReleaseReason)>,
    /// Whether the session has not ended, as of the read.
    pub holder_live: bool,
}

impl HandleBinding {
    /// Whether the binding is current (not released).
    pub fn is_current(&self) -> bool {
        self.released.is_none()
    }

    /// Whether the handle no longer names a live session through this
    /// binding: it was released, or its holder has ended. A resolver
    /// returns such a binding flagged as superseded (SH-AREQ7).
    pub fn is_superseded(&self) -> bool {
        !self.is_current() || !self.holder_live
    }
}

/// The `session_handles` table. Every function runs on a caller-owned
/// connection, normally the session org's transaction.
pub struct SessionHandles;

/// The binding columns, read from `session_handles h` joined to its
/// session `s`.
fn select_bindings() -> String {
    format!(
        "SELECT h.session_id AS session_id, h.scope_kind AS scope_kind, \
                h.qualifier AS qualifier, h.name AS name, h.origin AS origin, \
                h.bound_at AS bound_at, h.released_at AS released_at, \
                h.release_reason AS release_reason, {live} AS holder_live \
           FROM session_handles h JOIN sessions s ON s.id = h.session_id",
        live = live_expression()
    )
}

impl SessionHandles {
    fn map(row: &sqlx::any::AnyRow) -> crate::Result<HandleBinding> {
        let scope: String = row.try_get("scope_kind")?;
        let name: String = row.try_get("name")?;
        let origin: String = row.try_get("origin")?;
        let released_at: Option<String> = row.try_get("released_at")?;
        let reason: Option<String> = row.try_get("release_reason")?;
        let holder_live: i64 = row.try_get("holder_live")?;
        Ok(HandleBinding {
            session_id: row.try_get("session_id")?,
            handle: SessionHandle {
                scope: HandleScopeKind::parse(&scope).ok_or_else(|| {
                    crate::Error::generic(format!("unknown handle scope {scope:?}"))
                })?,
                qualifier: row.try_get("qualifier")?,
                name: SessionName::parse(&name)
                    .map_err(|error| crate::Error::generic(format!("stored name: {error}")))?,
            },
            requested: origin == "requested",
            bound_at: row.try_get("bound_at")?,
            released: match (
                released_at,
                reason.as_deref().and_then(ReleaseReason::parse),
            ) {
                (Some(at), Some(reason)) => Some((at, reason)),
                _ => None,
            },
            holder_live: holder_live != 0,
        })
    }

    /// The current binding of `session_id`, or `None` when it holds no name
    /// (a child session, a superseded one, or a session written before
    /// handles existed).
    pub async fn current_for(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> crate::Result<Option<HandleBinding>> {
        let sql = portable_conn(
            conn,
            &format!(
                "{} WHERE h.org_id = ? AND h.session_id = ? AND h.released_at IS NULL",
                select_bindings()
            ),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(session_id)
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map).transpose()
    }

    /// Every binding `session_id` has had, oldest first (SH-AREQ5: every
    /// move of a handle is recorded).
    pub async fn history(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> crate::Result<Vec<HandleBinding>> {
        let sql = portable_conn(
            conn,
            &format!(
                "{} WHERE h.org_id = ? AND h.session_id = ? ORDER BY h.id",
                select_bindings()
            ),
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(session_id).fetch_all(&mut *conn).await?;
        rows.iter().map(Self::map).collect()
    }

    /// The session a full handle names (SH-AREQ7): its current live holder;
    /// else the session that held it last, which
    /// [`HandleBinding::is_superseded`] flags; else none. The qualifier is
    /// matched as [`qualifier_from_device_name`] folds it.
    ///
    /// The scope kind is not part of a full handle. Until configured scopes
    /// (milestone M7) every stored handle is a `host` one.
    pub async fn resolve_full(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        qualifier: &str,
        name: &SessionName,
    ) -> crate::Result<Option<HandleBinding>> {
        let sql = portable_conn(
            conn,
            &format!(
                "{} WHERE h.org_id = ? AND h.qualifier = ? AND h.name = ? \
                 ORDER BY (h.released_at IS NULL) DESC, h.id DESC LIMIT 1",
                select_bindings()
            ),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(qualifier_from_device_name(qualifier))
            .bind(name.as_str())
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map).transpose()
    }

    /// The sessions a short handle names (SH-AREQ7): every live holder of
    /// the name, one per scope — more than one is an ambiguous reference,
    /// which the caller reports with every candidate. With no live holder,
    /// the one session that held the name last, flagged superseded. Empty
    /// when the name was never bound.
    pub async fn resolve_short(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        name: &SessionName,
    ) -> crate::Result<Vec<HandleBinding>> {
        let live_sql = portable_conn(
            conn,
            &format!(
                "{} WHERE h.org_id = ? AND h.name = ? AND h.released_at IS NULL \
                    AND {live} = 1 \
                 ORDER BY h.scope_kind, h.qualifier",
                select_bindings(),
                live = live_expression()
            ),
        );
        let rows = sqlx::query(&live_sql)
            .bind(org_id)
            .bind(name.as_str())
            .fetch_all(&mut *conn)
            .await?;
        if !rows.is_empty() {
            return rows.iter().map(Self::map).collect();
        }
        let last_sql = portable_conn(
            conn,
            &format!(
                "{} WHERE h.org_id = ? AND h.name = ? ORDER BY h.id DESC LIMIT 1",
                select_bindings()
            ),
        );
        let row = sqlx::query(&last_sql)
            .bind(org_id)
            .bind(name.as_str())
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map).transpose().map(|found| found.into_iter().collect())
    }

    /// The claim [`crate::SessionStore::insert_on`] makes for the row it
    /// writes: decided by the session's binding history (see the module
    /// documentation), and reading `runtime_config` only when a claim is
    /// possible, so a re-written row costs one indexed read.
    pub async fn claim_for_row(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
        runtime_config: Option<&str>,
    ) -> crate::Result<Option<HandleBinding>> {
        let state = Self::state_of(conn, org_id, session_id).await?;
        if state.settled() {
            return Ok(state.current);
        }
        let request = HandleRequest::from_runtime_config(runtime_config);
        Self::claim_with_state(
            conn,
            org_id,
            session_id,
            &request,
            state,
            &mut random_entropy,
        )
        .await
    }

    /// Give `session_id` the handle `request` asks for, under the rules of
    /// [`Self::claim_for_row`], drawing generated names from `entropy`.
    /// Returns the session's current binding, or `None` for a child session
    /// and a session whose handle moved away.
    ///
    /// Fails with [`crate::Error::SessionNameHeld`], writing nothing, when a
    /// session with no handle yet asks for a name a live session holds,
    /// `replace` is not set and the request's policy is
    /// [`NameConflict::Refuse`].
    pub async fn claim_on(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
        request: &HandleRequest,
        entropy: &mut (dyn FnMut() -> u64 + Send),
    ) -> crate::Result<Option<HandleBinding>> {
        let state = Self::state_of(conn, org_id, session_id).await?;
        Self::claim_with_state(conn, org_id, session_id, request, state, entropy).await
    }

    async fn claim_with_state(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
        request: &HandleRequest,
        state: ClaimState,
        entropy: &mut (dyn FnMut() -> u64 + Send),
    ) -> crate::Result<Option<HandleBinding>> {
        match state.current {
            // A generated name gives way to a name the session asks for
            // later, when the name is free (module documentation).
            Some(current) if !current.requested => {
                let Some(name) = request.name.as_ref().filter(|name| **name != current.handle.name)
                else {
                    return Ok(Some(current));
                };
                let mut scoped = request.clone();
                scoped.scope = current.handle.scope;
                scoped.qualifier = current.handle.qualifier.clone();
                if !request.replace
                    && Self::live_holder(conn, org_id, session_id, &scoped, name).await?.is_some()
                {
                    return Ok(Some(current));
                }
                Self::release(conn, org_id, session_id, ReleaseReason::Renamed).await?;
                match Self::take(conn, org_id, session_id, &scoped, name, request.replace).await? {
                    Taken::Bound(binding) => Ok(Some(binding)),
                    // Lost a race after the check: the generated name is
                    // gone, so draw another one below rather than fail.
                    Taken::HeldBy(_) => {
                        Self::generate(conn, org_id, session_id, &scoped, entropy).await.map(Some)
                    }
                }
            }
            Some(current) => Ok(Some(current)),
            None if state.has_history => Ok(None),
            None => {
                if Self::is_child(conn, org_id, session_id).await? {
                    return Ok(None);
                }
                if let Some(name) = &request.name {
                    match Self::take(conn, org_id, session_id, request, name, request.replace)
                        .await?
                    {
                        Taken::Bound(binding) => return Ok(Some(binding)),
                        Taken::HeldBy(holder) if request.on_conflict == NameConflict::Refuse => {
                            return Err(crate::Error::SessionNameHeld {
                                name: name.to_string(),
                                holder_session_id: holder,
                            });
                        }
                        Taken::HeldBy(_) => {}
                    }
                }
                Self::generate(conn, org_id, session_id, request, entropy).await.map(Some)
            }
        }
    }

    /// Bind a generated name, skipping every name that has ever been bound
    /// in the scope, so a generated handle someone already quoted keeps
    /// naming the session it named.
    async fn generate(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
        request: &HandleRequest,
        entropy: &mut (dyn FnMut() -> u64 + Send),
    ) -> crate::Result<HandleBinding> {
        let mut generated = request.clone();
        generated.name = None;
        for _ in 0..GENERATED_NAME_ATTEMPTS {
            let name = generated_name(entropy());
            if Self::name_has_history(conn, org_id, &generated, &name).await? {
                continue;
            }
            if let Taken::Bound(binding) =
                Self::take(conn, org_id, session_id, &generated, &name, false).await?
            {
                return Ok(binding);
            }
        }
        Err(crate::Error::generic(format!(
            "no free generated session name after {GENERATED_NAME_ATTEMPTS} attempts"
        )))
    }

    /// Change a live session's name (SH-AREQ8), under the same scope as its
    /// last binding. A held name is refused unless `replace`. A session
    /// whose handle moved away takes the new name; an ended session and a
    /// session with no handle history are refused with
    /// [`crate::Error::Conflict`].
    ///
    /// Its first statement takes SQLite's write lock (see
    /// [`Self::take_write_lock`]). The check and the writes are separate
    /// statements: call this inside a
    /// transaction (the REST handler's tenant transaction), so a concurrent
    /// claim cannot leave the session without a name. Outside one, a claim
    /// racing in between surfaces as [`crate::Error::SessionNameHeld`].
    pub async fn rename_on(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
        new_name: &SessionName,
        replace: bool,
    ) -> crate::Result<HandleBinding> {
        Self::take_write_lock(conn, org_id, session_id).await?;
        let history = Self::history(conn, org_id, session_id).await?;
        let last = history
            .last()
            .ok_or_else(|| crate::Error::Conflict("the session has no handle".to_string()))?;
        if !last.holder_live {
            return Err(crate::Error::Conflict(
                "an ended session cannot be renamed".to_string(),
            ));
        }
        if last.is_current() && last.handle.name == *new_name {
            return Ok(last.clone());
        }
        let request = HandleRequest {
            scope: last.handle.scope,
            qualifier: last.handle.qualifier.clone(),
            name: Some(new_name.clone()),
            replace,
            on_conflict: NameConflict::Refuse,
        };
        // Refuse a held name before anything is written.
        let holder = if replace {
            None
        } else {
            Self::live_holder(conn, org_id, session_id, &request, new_name).await?
        };
        if let Some(holder) = holder {
            return Err(crate::Error::SessionNameHeld {
                name: new_name.to_string(),
                holder_session_id: holder,
            });
        }
        // Then release: the session may hold at most one current binding.
        Self::release(conn, org_id, session_id, ReleaseReason::Renamed).await?;
        match Self::take(conn, org_id, session_id, &request, new_name, replace).await? {
            Taken::Bound(binding) => Ok(binding),
            Taken::HeldBy(holder) => Err(crate::Error::SessionNameHeld {
                name: new_name.to_string(),
                holder_session_id: holder,
            }),
        }
    }

    /// Take SQLite's write lock before [`Self::rename_on`] reads: in WAL mode
    /// a transaction that reads first and then writes fails at once with
    /// SQLITE_BUSY_SNAPSHOT (extended code 517) when another connection
    /// committed in between, whatever the busy timeout
    /// (<https://www.sqlite.org/wal.html#sometimes_queries_return_sqlite_busy_in_wal_mode>;
    /// `session_responsibilities.rs` `take_write_lock` does the same). A write
    /// statement takes the lock even when it matches no row; on PostgreSQL it
    /// only locks the session's own rows, which the rename writes anyway.
    async fn take_write_lock(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> crate::Result<()> {
        let sql = portable_conn(
            conn,
            "UPDATE session_handles SET session_id = session_id \
             WHERE org_id = ? AND session_id = ?",
        );
        sqlx::query(&sql).bind(org_id).bind(session_id).execute(&mut *conn).await?;
        Ok(())
    }

    /// The live session holding `name` in the request's scope, other than
    /// `session_id`: what a launch checks before it starts, so a held name is
    /// refused before the agent runs rather than when its row is written
    /// (SH-AREQ5). `None` when the name is free, held by an ended session, or
    /// held by `session_id` itself.
    pub async fn live_holder(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
        request: &HandleRequest,
        name: &SessionName,
    ) -> crate::Result<Option<String>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT h.session_id AS session_id FROM session_handles h \
                   JOIN sessions s ON s.id = h.session_id \
                  WHERE h.org_id = ? AND h.scope_kind = ? AND h.qualifier = ? AND h.name = ? \
                    AND h.released_at IS NULL AND h.session_id <> ? AND {live} = 1",
                live = live_expression()
            ),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(request.scope.as_str())
            .bind(&request.qualifier)
            .bind(name.as_str())
            .bind(session_id)
            .fetch_optional(&mut *conn)
            .await?;
        row.map(|row| row.try_get::<String, _>("session_id").map_err(Into::into))
            .transpose()
    }

    /// The session's current binding and whether it has any binding at all.
    async fn state_of(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> crate::Result<ClaimState> {
        let current = Self::current_for(conn, org_id, session_id).await?;
        let has_history = if current.is_some() {
            true
        } else {
            let sql = portable_conn(
                conn,
                "SELECT 1 FROM session_handles WHERE org_id = ? AND session_id = ? LIMIT 1",
            );
            sqlx::query(&sql)
                .bind(org_id)
                .bind(session_id)
                .fetch_optional(&mut *conn)
                .await?
                .is_some()
        };
        Ok(ClaimState {
            current,
            has_history,
        })
    }

    /// Whether `session_id` is a child: `<parent>.<suffix>` whose parent is
    /// a session of the organization. A dotted id with no such parent (an
    /// imported session named `foo.bar`) is a session of its own.
    async fn is_child(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> crate::Result<bool> {
        let Some((parent, _)) = split_child_session_id(session_id) else {
            return Ok(false);
        };
        let sql = portable_conn(conn, "SELECT 1 FROM sessions WHERE org_id = ? AND id = ?");
        Ok(sqlx::query(&sql)
            .bind(org_id)
            .bind(parent)
            .fetch_optional(&mut *conn)
            .await?
            .is_some())
    }

    /// Whether `name` has ever been bound in the request's scope.
    async fn name_has_history(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        request: &HandleRequest,
        name: &SessionName,
    ) -> crate::Result<bool> {
        let sql = portable_conn(
            conn,
            "SELECT 1 FROM session_handles \
              WHERE org_id = ? AND scope_kind = ? AND qualifier = ? AND name = ? LIMIT 1",
        );
        Ok(sqlx::query(&sql)
            .bind(org_id)
            .bind(request.scope.as_str())
            .bind(&request.qualifier)
            .bind(name.as_str())
            .fetch_optional(&mut *conn)
            .await?
            .is_some())
    }

    /// Bind `name` to `session_id` in the request's scope unless a live
    /// session holds it. A holder that has ended is released as
    /// `holder_ended`; a live one as `replaced` when `replace` is set. A
    /// concurrent claim that wins the partial unique index between the check
    /// and the insert is reported as held.
    async fn take(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
        request: &HandleRequest,
        name: &SessionName,
        replace: bool,
    ) -> crate::Result<Taken> {
        let holder_sql = portable_conn(
            conn,
            &format!(
                "SELECT h.session_id AS session_id, {live} AS live \
                   FROM session_handles h JOIN sessions s ON s.id = h.session_id \
                  WHERE h.org_id = ? AND h.scope_kind = ? AND h.qualifier = ? AND h.name = ? \
                    AND h.released_at IS NULL",
                live = live_expression()
            ),
        );
        let holder = sqlx::query(&holder_sql)
            .bind(org_id)
            .bind(request.scope.as_str())
            .bind(&request.qualifier)
            .bind(name.as_str())
            .fetch_optional(&mut *conn)
            .await?;
        if let Some(holder) = holder {
            let holder_id: String = holder.try_get("session_id")?;
            let live: i64 = holder.try_get("live")?;
            if holder_id != session_id {
                let reason = if live == 0 {
                    ReleaseReason::HolderEnded
                } else if replace {
                    ReleaseReason::Replaced
                } else {
                    return Ok(Taken::HeldBy(holder_id));
                };
                Self::release(conn, org_id, &holder_id, reason).await?;
            }
        }
        let now = crate::db_time::db_now_conn(conn).await?;
        let insert = portable_conn(
            conn,
            "INSERT INTO session_handles \
             (org_id, session_id, scope_kind, qualifier, name, origin, bound_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        );
        let inserted = sqlx::query(&insert)
            .bind(org_id)
            .bind(session_id)
            .bind(request.scope.as_str())
            .bind(&request.qualifier)
            .bind(name.as_str())
            .bind(if request.name.is_some() {
                "requested"
            } else {
                "generated"
            })
            .bind(&now)
            .execute(&mut *conn)
            .await;
        match inserted {
            Ok(_) => {}
            // Another claim bound the name after the check above. (SQLite
            // serializes writers, so inside a transaction this cannot
            // happen there; it is the Postgres READ COMMITTED case.)
            Err(sqlx::Error::Database(error)) if error.is_unique_violation() => {
                return Ok(Taken::HeldBy("a concurrent claim".to_string()));
            }
            Err(error) => return Err(error.into()),
        }
        Ok(Taken::Bound(HandleBinding {
            session_id: session_id.to_string(),
            handle: SessionHandle {
                scope: request.scope,
                qualifier: request.qualifier.clone(),
                name: name.clone(),
            },
            requested: request.name.is_some(),
            bound_at: now,
            released: None,
            holder_live: true,
        }))
    }

    async fn release(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
        reason: ReleaseReason,
    ) -> crate::Result<()> {
        let now = crate::db_time::db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "UPDATE session_handles SET released_at = ?, release_reason = ? \
             WHERE org_id = ? AND session_id = ? AND released_at IS NULL",
        );
        sqlx::query(&sql)
            .bind(&now)
            .bind(reason.as_str())
            .bind(org_id)
            .bind(session_id)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }
}

/// A session's binding state as a claim sees it.
struct ClaimState {
    current: Option<HandleBinding>,
    has_history: bool,
}

impl ClaimState {
    /// Whether no write can change the session's handle: it holds a
    /// requested name, or its handle moved away. Only a session with no
    /// history, or with a generated name, can still claim.
    fn settled(&self) -> bool {
        match &self.current {
            Some(current) => current.requested,
            None => self.has_history,
        }
    }
}

enum Taken {
    Bound(HandleBinding),
    HeldBy(String),
}

/// Random bits for [`generated_name`], from a fresh v4 UUID (the operating
/// system's generator), so claims need no generator state of their own.
///
/// The low half is used: [`generated_name`] reads the entropy's low bits
/// (it needs about 19), and of the low half only the two top bits are fixed
/// (the RFC 9562 variant). The high half holds the version nibble at bits
/// 12 to 15, which would fix part of the number every name ends in.
pub fn random_entropy() -> u64 {
    uuid::Uuid::new_v4().as_u64_pair().1
}
